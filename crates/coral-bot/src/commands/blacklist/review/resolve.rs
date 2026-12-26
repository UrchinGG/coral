use anyhow::{Context as _, Result};
use blacklist::lookup as lookup_tag;
use coral_redis::BlacklistEvent;
use serenity::all::*;

use database::{
    AddOutcome, BlacklistRepository, MemberRepository, Review, ReviewError, ReviewRepository,
    ReviewRules, ReviewStatus, Tally, Vote, VoteKind,
};

use super::super::evidence_post::reopen_if_idle;
use super::publish::{rerender_post, set_forum_tags, thread_link};
use crate::framework::Data;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Accept,
    Reject,
}

impl Outcome {
    fn status(self) -> ReviewStatus {
        match self {
            Outcome::Accept => ReviewStatus::Accepted,
            Outcome::Reject => ReviewStatus::Rejected,
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Outcome::Accept => "accepted",
            Outcome::Reject => "rejected",
        }
    }

    fn winning_kind(self) -> VoteKind {
        match self {
            Outcome::Accept => VoteKind::Accept,
            Outcome::Reject => VoteKind::Reject,
        }
    }

    fn losing_kind(self) -> VoteKind {
        match self {
            Outcome::Accept => VoteKind::Reject,
            Outcome::Reject => VoteKind::Accept,
        }
    }
}

pub const NEEDS_VALID_REPLAY: &str = "This review can't be accepted: its replay doesn't exist or \
     expired before it was recorded. Edit the review to add a valid replay or a clip.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Resolved,
    AlreadyResolved,
    NeedsValidReplay,
}

pub fn community_outcome(tally: Tally, rules: &ReviewRules) -> Option<Outcome> {
    if tally.accept >= rules.accept_threshold && tally.reject == 0 {
        Some(Outcome::Accept)
    } else if tally.reject >= rules.reject_threshold && tally.accept == 0 {
        Some(Outcome::Reject)
    } else {
        None
    }
}

pub fn is_contested(tally: Tally) -> bool {
    tally.accept > 0 && tally.reject > 0
}

pub async fn resolve(
    ctx: &Context,
    data: &Data,
    review_id: i64,
    outcome: Outcome,
    staff: Option<u64>,
) -> Result<Resolution> {
    let repo = ReviewRepository::new(data.db.pool());
    let _closing = super::post::lock_closing(review_id).await;
    if outcome == Outcome::Accept && lacks_valid_replay(data, review_id).await? {
        return Ok(Resolution::NeedsValidReplay);
    }
    let (review, votes) = match repo
        .resolve(
            review_id,
            outcome.status(),
            staff.is_some(),
            staff.map(|id| id as i64),
        )
        .await
    {
        Ok(resolved) => resolved,
        Err(ReviewError::WrongStatus(_)) => return Ok(Resolution::AlreadyResolved),
        Err(e) => return Err(anyhow::anyhow!("{e:?}")),
    };
    score(data, &review, &votes, outcome).await;
    announce(ctx, data, &review, outcome.verb(), staff).await;
    let mut awaiting_confirmation = false;
    let mut applied = Ok(());
    if outcome == Outcome::Accept {
        applied = apply_tag(data, &review, &votes, staff).await;
        if applied.is_ok() {
            awaiting_confirmation = super::staff_ping::ping_if_evidence(ctx, data, &review).await;
        }
    }
    finish(ctx, data, &review, !awaiting_confirmation).await;
    applied
        .with_context(|| format!("review {review_id} was accepted but its tag was not added"))?;
    Ok(Resolution::Resolved)
}

async fn lacks_valid_replay(data: &Data, review_id: i64) -> Result<bool> {
    let repo = ReviewRepository::new(data.db.pool());
    let open = repo
        .get(review_id)
        .await?
        .is_some_and(|review| review.status == ReviewStatus::Open);
    if !open {
        return Ok(false);
    }
    let Some(revision) = repo.live_revision(review_id).await? else {
        return Ok(false);
    };
    let evidence = repo.evidence(review_id, revision.revision).await?;
    super::staff_ping::only_invalid_replays(data, &evidence).await
}

pub async fn announce(ctx: &Context, data: &Data, review: &Review, verb: &str, staff: Option<u64>) {
    let Some(thread_id) = review.thread_id else {
        return;
    };
    let (label, player) = match tokio::try_join!(
        super::vote::tag_label(data, review.id),
        super::vote::player_name(ctx, data, review.id)
    ) {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(
                "Failed to describe review {} for its outcome: {e}",
                review.id
            );
            return;
        }
    };
    let body = match staff {
        Some(id) => format!("<@{id}> **{verb}** the {label} tag on `{player}`."),
        None => format!("The {label} tag on `{player}` was **{verb}** by review."),
    };
    let mut components = Vec::new();
    if !review.hide_username {
        components.push(CreateComponent::TextDisplay(CreateTextDisplay::new(
            format!("<@{}>", review.submitter_id),
        )));
    }
    components.push(CreateComponent::Container(CreateContainer::new(vec![
        crate::utils::text(body),
    ])));
    let message = CreateMessage::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(components);
    if let Err(e) = ctx
        .http
        .send_message(
            GenericChannelId::new(thread_id as u64),
            Vec::<CreateAttachment>::new(),
            &message,
        )
        .await
    {
        tracing::warn!(
            "Failed to announce the outcome of review {}: {e}",
            review.id
        );
    }
}

pub async fn close_out(ctx: &Context, data: &Data, review: &Review) {
    finish(ctx, data, review, true).await;
}

async fn finish(ctx: &Context, data: &Data, review: &Review, close_thread: bool) {
    if let Some(thread_id) = review.thread_id {
        reopen_if_idle(ctx, thread_id).await;
    }
    rerender_post(ctx, data, review.id).await;
    super::revision::close_requests(ctx, data, review).await;
    super::community::close_prompts(ctx, data, review).await;
    let Some(thread_id) = review.thread_id else {
        return;
    };
    set_forum_tags(ctx, data, thread_id, review.status, false).await;
    if !close_thread {
        return;
    }
    if let Err(e) = ThreadId::new(thread_id as u64)
        .edit(&ctx.http, EditThread::new().archived(true).locked(true))
        .await
    {
        tracing::warn!("Failed to close review thread {thread_id}: {e}");
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Credits {
    accurate: Vec<i64>,
    incorrect: Vec<i64>,
    bonus: Vec<i64>,
}

/// Who a resolved review scores. Switching to the winning side counts towards the outcome but earns
/// nothing, and the staff-settled dispute bonus is only for votes cast before the dispute began.
fn credits(votes: &[Vote], outcome: Outcome, staff_resolved: bool) -> Credits {
    let on = |kind: VoteKind| votes.iter().filter(move |v| v.kind == kind);
    let winners = || on(outcome.winning_kind());
    let earned = || winners().filter(|v| v.first_kind == v.kind);
    let incorrect: Vec<i64> = on(outcome.losing_kind()).map(|v| v.voter_id).collect();
    let settled_dispute = staff_resolved && !incorrect.is_empty();
    Credits {
        accurate: earned().map(|v| v.voter_id).collect(),
        bonus: earned()
            .filter(|v| settled_dispute && !v.after_dispute)
            .map(|v| v.voter_id)
            .collect(),
        incorrect,
    }
}

async fn score(data: &Data, review: &Review, votes: &[Vote], outcome: Outcome) {
    let repo = MemberRepository::new(data.db.pool());
    let submitter = review.submitter_id;
    let submitter_result = match outcome {
        Outcome::Accept => repo.increment_accepted_tags(submitter).await,
        Outcome::Reject => repo.increment_rejected_tags(submitter).await,
    };
    if let Err(e) = submitter_result {
        tracing::error!(
            "Failed to score submitter {submitter} on review {}: {e}",
            review.id
        );
    }

    let Credits {
        accurate,
        incorrect,
        bonus,
    } = credits(votes, outcome, review.staff_resolved);
    if let Err(e) = repo.increment_accurate_verdicts(&accurate).await {
        tracing::error!(
            "Failed to score accurate verdicts on review {}: {e}",
            review.id
        );
    }
    if let Err(e) = repo.increment_incorrect_verdicts(&incorrect).await {
        tracing::error!(
            "Failed to score incorrect verdicts on review {}: {e}",
            review.id
        );
    }
    if !bonus.is_empty()
        && let Err(e) = repo.increment_bonus_verdicts(&bonus).await
    {
        tracing::error!(
            "Failed to score bonus verdicts on review {}: {e}",
            review.id
        );
    }

    for id in std::iter::once(submitter).chain(accurate).chain(incorrect) {
        crate::utils::standing::refresh_and_sync(data, id as u64).await;
    }
}

async fn apply_tag(data: &Data, review: &Review, votes: &[Vote], staff: Option<u64>) -> Result<()> {
    let review_repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = review_repo.live_revision(review.id).await? else {
        return Ok(());
    };
    let tag_type = revision.tag_type.as_str();
    let repo = BlacklistRepository::new(data.db.pool());
    let priority = lookup_tag(tag_type).map_or(0, |d| d.priority);
    let actor = staff.map(|id| id as i64).unwrap_or(review.submitter_id);
    for existing in repo.get_active_tags(&review.player_uuid).await? {
        let existing_type = existing.tag_type.as_deref().unwrap_or_default();
        let same_group = lookup_tag(existing_type).map_or(0, |d| d.priority) == priority;
        if existing_type != tag_type && same_group {
            repo.remove_event(&review.player_uuid, existing_type, Some(actor))
                .await?;
        }
    }

    let reviewed_by: Vec<i64> = match staff {
        Some(staff) => vec![staff as i64],
        None => votes
            .iter()
            .filter(|v| v.kind == VoteKind::Accept)
            .map(|v| v.voter_id)
            .collect(),
    };
    let reviewed_by = (!reviewed_by.is_empty()).then_some(reviewed_by.as_slice());
    let blocking = vec![tag_type.to_string()];
    match repo
        .add_event(
            &review.player_uuid,
            tag_type,
            &revision.reason,
            review.hide_username,
            None,
            reviewed_by,
            Some(review.submitter_id),
            &blocking,
        )
        .await?
    {
        AddOutcome::Inserted(tag_id) => {
            data.event_publisher
                .publish(&BlacklistEvent::TagAdded {
                    uuid: review.player_uuid.clone(),
                    tag_id,
                    added_by: review.submitter_id,
                    silent: false,
                    review_url: thread_link(data, review.thread_id),
                })
                .await;
        }
        AddOutcome::Conflict(_) => {
            tracing::warn!(
                "Accepted review {} found {tag_type} already present on {}",
                review.id,
                review.player_uuid
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(accept: i64, reject: i64) -> Option<Outcome> {
        community_outcome(Tally { accept, reject }, &ReviewRules::DEFAULT)
    }

    #[test]
    fn eight_clean_accepts_resolve() {
        assert_eq!(outcome(7, 0), None);
        assert_eq!(outcome(8, 0), Some(Outcome::Accept));
    }

    #[test]
    fn edited_thresholds_apply() {
        let rules = ReviewRules {
            accept_threshold: 4,
            reject_threshold: 5,
            ..ReviewRules::DEFAULT
        };
        assert_eq!(
            community_outcome(
                Tally {
                    accept: 4,
                    reject: 0
                },
                &rules
            ),
            Some(Outcome::Accept)
        );
        assert_eq!(
            community_outcome(
                Tally {
                    accept: 0,
                    reject: 4
                },
                &rules
            ),
            None
        );
    }

    #[test]
    fn any_reject_blocks_acceptance() {
        assert_eq!(outcome(9, 1), None);
    }

    #[test]
    fn three_rejects_with_no_accepts_reject() {
        assert_eq!(outcome(0, 2), None);
        assert_eq!(outcome(0, 3), Some(Outcome::Reject));
        assert_eq!(outcome(1, 3), None);
    }

    fn vote(voter_id: i64, first_kind: VoteKind, kind: VoteKind, after_dispute: bool) -> Vote {
        Vote {
            id: voter_id,
            review_id: 1,
            voter_id,
            revision: 1,
            kind,
            reason: None,
            disposition: "active".into(),
            cast_at: Default::default(),
            first_kind,
            after_dispute,
        }
    }

    #[test]
    fn switchers_and_late_voters_miss_the_dispute_bonus() {
        use VoteKind::{Accept, Reject};
        let votes = [
            vote(1, Accept, Accept, false),
            vote(2, Reject, Reject, false),
            vote(3, Accept, Accept, true),
            vote(4, Reject, Accept, false),
        ];
        assert_eq!(
            credits(&votes, Outcome::Accept, true),
            Credits {
                accurate: vec![1, 3],
                incorrect: vec![2],
                bonus: vec![1],
            }
        );
    }

    #[test]
    fn switching_to_the_losing_side_is_incorrect() {
        use VoteKind::{Accept, Reject};
        let votes = [
            vote(1, Accept, Accept, false),
            vote(2, Accept, Reject, false),
        ];
        assert_eq!(credits(&votes, Outcome::Accept, true).incorrect, vec![2]);
    }

    #[test]
    fn agreement_earns_no_bonus() {
        let votes = [vote(1, VoteKind::Accept, VoteKind::Accept, false)];
        let scored = credits(&votes, Outcome::Accept, true);
        assert_eq!(scored.accurate, vec![1]);
        assert!(scored.bonus.is_empty());
    }
}
