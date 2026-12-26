use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use blacklist::lookup as lookup_tag;
use serenity::all::*;
use uuid::Uuid;

use database::{
    BlacklistRepository, ConfirmState, Evidence, EvidenceKind, EvidencePostRepository, PostReplay,
    PostStatus, ReplayRecordingRepository, Review, ReviewGuideRepository, ReviewRepository,
    ReviewStatus,
};

use super::super::evidence_post::confirm::{Reply, Target, confirm_flow, create_post};
use super::super::evidence_post::convert::{Conversion, Credit};
use super::super::evidence_post::{self, menu::try_add_sources, ops, render};
use super::REVIEW_TAGS;
use super::post::Locks;
use super::publish::{rerender_post, set_forum_tags};
use crate::commands::blacklist::tag::get_rank;
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::discord_media::message_media;
use crate::utils::resolve_username_or_fetch;

const PROMPT: &str = "Accepted with evidence. Confirm or dismiss it on the post above.";
const POST_FAILED: &str = "The evidence post could not be filled in.";
const ALREADY_HANDLED: &str = "This tag was already confirmed or dismissed";
const CONFIRMED_TAG: &str = "confirmed_cheater";

enum PlayerState {
    Confirmed,
    Untagged,
    Ready,
}

/// Held per player while evidence is posted, so two actions on one player cannot both
/// make a post or copy the same media.
static PUBLISHING: LazyLock<Locks<String>> = LazyLock::new(Locks::default);

struct Published {
    thread_id: i64,
    problems: Vec<String>,
}

pub async fn ping_if_evidence(ctx: &Context, data: &Data, review: &Review) -> bool {
    open_confirmation(ctx, data, review)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                "Failed to offer the confirmation of review {}: {e:#}",
                review.id
            );
            false
        })
}

pub async fn handle_click(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    review_id: i64,
) -> Result<()> {
    let staff = component.user.id.get();
    if get_rank(data, staff).await? < AccessRank::Helper {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "Only helpers and above can use this",
        )
        .await;
    }
    component.defer_ephemeral(&ctx.http).await?;
    let Some(review) = ReviewRepository::new(data.db.pool()).get(review_id).await? else {
        return reply_error(ctx, component, "That review no longer exists").await;
    };
    if review.confirm != Some(ConfirmState::Pending) {
        return reply_error(ctx, component, ALREADY_HANDLED).await;
    }
    let uuid = evidence_post::normalize(&review.player_uuid);
    let target = target(data, uuid).await;
    let state = player_state(data, &target.uuid).await?;
    let view = match confirm_flow(ctx, data, &target, None).await? {
        Reply::Error(message) => {
            return reply_error(ctx, component, &message).await;
        }
        Reply::View(view) => view,
    };
    let face = Some(evidence_post::face_attachment(data, &target.uuid).await);
    match state {
        PlayerState::Untagged => reply(ctx, component, view, face).await,
        PlayerState::Confirmed => {
            reply(ctx, component, view, face).await?;
            settle(ctx, data, &review, ConfirmState::Closed(staff as i64)).await
        }
        PlayerState::Ready => finish(ctx, component, data, &review, &target, staff).await,
    }
}

async fn finish(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    review: &Review,
    target: &Target,
    staff: u64,
) -> Result<()> {
    let published = publish(ctx, data, review, target, staff).await?;
    let mut lines = published.problems;
    let added = ops::confirm(
        ctx,
        data,
        published.thread_id,
        staff,
        Credit::OriginalTagger,
    );
    match added.await {
        Ok(Conversion::Failed(cause)) => {
            lines.push(format!("The tag could not be confirmed. {cause}"))
        }
        Ok(_) => {}
        Err(e) => lines.push(e.to_string()),
    }
    let confirmed = is_confirmed(data, &target.uuid).await?;
    if !confirmed {
        lines.push("The tag is not confirmed yet. Finish with Add Media on the post.".to_string());
    }
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let view = render::notice(
        &format!(
            "{} {}",
            confirmed_emote(),
            if confirmed {
                "Tag Confirmed"
            } else {
                "Evidence Post"
            }
        ),
        &target.username,
        Some(&evidence_post::thread_link(data, published.thread_id)),
        &lines,
    );
    let face = Some(evidence_post::face_attachment(data, &target.uuid).await);
    reply(ctx, component, view, face).await?;
    if !confirmed {
        return Ok(());
    }
    settle(ctx, data, review, ConfirmState::Confirmed(staff as i64)).await
}

pub async fn handle_dismiss(
    ctx: &Context,
    component: &ComponentInteraction,
    data: &Data,
    review_id: i64,
) -> Result<()> {
    let staff = component.user.id.get();
    if get_rank(data, staff).await? < AccessRank::Helper {
        return interact::send_component_error(
            ctx,
            component,
            "Error",
            "Only helpers and above can use this",
        )
        .await;
    }
    component
        .create_response(&ctx.http, CreateInteractionResponse::Acknowledge)
        .await?;
    let Some(review) = ReviewRepository::new(data.db.pool()).get(review_id).await? else {
        return Ok(());
    };
    settle(ctx, data, &review, ConfirmState::Dismissed(staff as i64)).await?;
    // Accepting the review normally posted its evidence; this covers that having failed.
    let uuid = evidence_post::normalize(&review.player_uuid);
    if ReviewRepository::new(data.db.pool())
        .evidence_posted(review.id)
        .await?
        || !has_evidence(data, &live_evidence(ctx, data, &review).await?).await?
        || !matches!(player_state(data, &uuid).await?, PlayerState::Ready)
    {
        return Ok(());
    }
    let target = target(data, uuid).await;
    let published = publish(ctx, data, &review, &target, staff).await?;
    if !published.problems.is_empty() {
        tracing::warn!(
            "Evidence post for dismissed review {} is incomplete: {}",
            review.id,
            published.problems.join(" ")
        );
    }
    Ok(())
}

#[derive(Default)]
pub struct Backfill {
    pub created: usize,
    pub incomplete: usize,
    pub failed: usize,
}

/// Posts the evidence of each player's latest accepted review where that has not
/// happened yet, finishing posts an earlier attempt left incomplete. Players with a
/// confirmed or archived post, or no unconfirmed cheater tag, are skipped.
pub async fn backfill(ctx: &Context, data: &Data, actor: u64) -> Result<Backfill> {
    let mut totals = Backfill::default();
    let mut handled = HashSet::new();
    let waiting = ReviewRepository::new(data.db.pool())
        .awaiting_evidence_post()
        .await?;
    for id in waiting {
        match backfill_one(ctx, data, id, actor, &mut handled).await {
            Ok(Some(published)) => {
                totals.created += 1;
                if !published.problems.is_empty() {
                    totals.incomplete += 1;
                    tracing::warn!(
                        "Backfilled evidence of review {id} is incomplete: {}",
                        published.problems.join(" ")
                    );
                }
            }
            Ok(None) => {}
            Err(e) => {
                totals.failed += 1;
                tracing::warn!("Failed to backfill evidence of review {id}: {e}");
            }
        }
    }
    Ok(totals)
}

async fn backfill_one(
    ctx: &Context,
    data: &Data,
    review_id: i64,
    actor: u64,
    handled: &mut HashSet<String>,
) -> Result<Option<Published>> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(review) = repo.get(review_id).await? else {
        return Ok(None);
    };
    let Some(revision) = repo.live_revision(review_id).await? else {
        return Ok(None);
    };
    if !REVIEW_TAGS.contains(&revision.tag_type.as_str())
        || !has_evidence(data, &live_evidence(ctx, data, &review).await?).await?
    {
        return Ok(None);
    }
    let uuid = evidence_post::normalize(&review.player_uuid);
    if handled.contains(&uuid) {
        return Ok(None);
    }
    let post = EvidencePostRepository::new(data.db.pool())
        .canonical(&uuid)
        .await?;
    let settled = post.is_some_and(|post| post.status != Some(PostStatus::Pending));
    if settled || !matches!(player_state(data, &uuid).await?, PlayerState::Ready) {
        return Ok(None);
    }
    handled.insert(uuid.clone());
    let target = target(data, uuid).await;
    publish(ctx, data, &review, &target, actor).await.map(Some)
}

/// A file that failed to upload has no attachment, so it is not evidence.
fn is_posted_media(piece: &Evidence) -> bool {
    piece.kind == EvidenceKind::Media && piece.attachment_id.is_some()
}

async fn has_evidence(data: &Data, evidence: &[Evidence]) -> Result<bool> {
    Ok(evidence.iter().any(is_posted_media) || !valid_replays(data, evidence).await?.is_empty())
}

/// Offers the confirmation for a review that was accepted before any of its replays was recorded.
pub async fn ping_late_recording(ctx: &Context, data: &Data, review_id: i64) {
    if let Err(e) = try_ping_late_recording(ctx, data, review_id).await {
        tracing::warn!("Failed to offer the late confirmation of review {review_id}: {e:#}");
    }
}

async fn try_ping_late_recording(ctx: &Context, data: &Data, review_id: i64) -> Result<()> {
    let _closing = super::post::lock_closing(review_id).await;
    let Some(review) = ReviewRepository::new(data.db.pool()).get(review_id).await? else {
        return Ok(());
    };
    let (ReviewStatus::Accepted, None, Some(thread_id)) =
        (review.status, review.confirm, review.thread_id)
    else {
        return Ok(());
    };
    let uuid = evidence_post::normalize(&review.player_uuid);
    if !matches!(player_state(data, &uuid).await?, PlayerState::Ready)
        || !has_recorded_replay(data, review_id).await?
        || !needs_confirmation(ctx, data, &review).await?
    {
        return Ok(());
    }
    let thread = ThreadId::new(thread_id as u64);
    set_thread_closed(ctx, thread, false).await;
    if ping_if_evidence(ctx, data, &review).await {
        rerender_post(ctx, data, review.id).await;
    } else {
        set_thread_closed(ctx, thread, true).await;
    }
    Ok(())
}

/// Whether one of the review's replays can be watched.
pub async fn has_recorded_replay(data: &Data, review_id: i64) -> Result<bool> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review_id).await? else {
        return Ok(false);
    };
    let evidence = repo.evidence(review_id, revision.revision).await?;
    let cited: Vec<Uuid> = cited_replays(&evidence)
        .iter()
        .map(|replay| replay.replay_id)
        .collect();
    let ready = ReplayRecordingRepository::new(data.db.pool())
        .ready_among(&cited)
        .await?;
    Ok(!ready.is_empty())
}

async fn needs_confirmation(ctx: &Context, data: &Data, review: &Review) -> Result<bool> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review.id).await? else {
        return Ok(false);
    };
    if !REVIEW_TAGS.contains(&revision.tag_type.as_str()) {
        return Ok(false);
    }
    let evidence = live_evidence(ctx, data, review).await?;
    let has_evidence = has_evidence(data, &evidence).await?;
    let uuid = evidence_post::normalize(&review.player_uuid);
    if !has_evidence || is_confirmed(data, &uuid).await? {
        return Ok(false);
    }
    Ok(true)
}

async fn open_confirmation(ctx: &Context, data: &Data, review: &Review) -> Result<bool> {
    let Some(thread_id) = review.thread_id else {
        return Ok(false);
    };
    if !needs_confirmation(ctx, data, review).await?
        || !ReviewRepository::new(data.db.pool())
            .open_confirm(review.id)
            .await?
    {
        return Ok(false);
    }
    // The buttons are on the review's post, so staff can confirm even if one of these fails.
    let post_line = post_evidence(ctx, data, review).await;
    if let Err(e) = post_ping(ctx, data, thread_id, post_line).await {
        tracing::warn!(
            "Failed to post the confirm ping in review {}: {e}",
            review.id
        );
    }
    Ok(true)
}

/// Posts the review's evidence and describes the result for the confirm ping.
async fn post_evidence(ctx: &Context, data: &Data, review: &Review) -> String {
    let uuid = evidence_post::normalize(&review.player_uuid);
    let target = target(data, uuid).await;
    match publish(ctx, data, review, &target, review.submitter_id as u64).await {
        Ok(published) => {
            let link = evidence_post::thread_link(data, published.thread_id);
            let mut line = format!("-# Evidence post: {link}");
            for problem in published.problems {
                line.push_str(&format!("\n-# {problem}"));
            }
            line
        }
        Err(e) => {
            tracing::warn!("Failed to post the evidence of review {}: {e}", review.id);
            format!("-# {POST_FAILED}")
        }
    }
}

async fn post_ping(ctx: &Context, data: &Data, thread_id: i64, post_line: String) -> Result<()> {
    let mut lines: Vec<String> = confirm_role(data)
        .await
        .map(|id| format!("<@&{id}>"))
        .into_iter()
        .collect();
    lines.push(format!("-# {} {PROMPT}", confirmed_emote()));
    lines.push(post_line);
    let thread = GenericChannelId::new(thread_id as u64);
    let message = CreateMessage::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(vec![CreateComponent::TextDisplay(CreateTextDisplay::new(
            lines.join("\n"),
        ))])
        .allowed_mentions(
            CreateAllowedMentions::new()
                .all_roles(true)
                .replied_user(false),
        )
        .reference_message(
            MessageReference::new(MessageReferenceKind::Default, thread)
                .message_id(MessageId::new(thread_id as u64)),
        );
    ctx.http
        .send_message(thread, Vec::<CreateAttachment>::new(), &message)
        .await?;
    Ok(())
}

/// Puts the review's evidence on the player's evidence post, creating the post if
/// there is none to use. The tag is left unconfirmed. Once all of it is posted this
/// does nothing, so evidence that staff take off the post stays off.
async fn publish(
    ctx: &Context,
    data: &Data,
    review: &Review,
    target: &Target,
    actor: u64,
) -> Result<Published> {
    let _publishing = PUBLISHING.hold(target.uuid.clone()).await;
    let reviews = ReviewRepository::new(data.db.pool());
    let progress = reviews.evidence_progress(review.id).await?;
    if progress.posted {
        let post = EvidencePostRepository::new(data.db.pool())
            .canonical(&target.uuid)
            .await?;
        if let Some(post) = post
            && progress.thread_id == Some(post.thread_id)
            && post.status != Some(PostStatus::Archived)
        {
            return Ok(Published {
                thread_id: post.thread_id,
                problems: Vec::new(),
            });
        }
    }
    let evidence = live_evidence(ctx, data, review).await?;
    let thread_id = usable_post(ctx, data, target).await?;
    reviews.begin_evidence_post(review.id, thread_id).await?;
    let mut problems = Vec::new();
    let mut complete = true;
    let replays_copied = reviews.evidence_progress(review.id).await?.replays_copied;
    let replays = if replays_copied {
        Ok(None)
    } else {
        copy_replays(ctx, data, thread_id, &evidence, actor).await
    };
    match replays {
        Ok(left_out) => {
            problems.extend(left_out);
            reviews.mark_replays_copied(review.id).await?;
        }
        Err(e) => {
            problems.push(e.to_string());
            complete = false;
        }
    }
    match copy_media(ctx, data, review, thread_id, &evidence, actor).await {
        Ok(copy) => {
            if !copy.dropped.is_empty() {
                problems.push(format!("Evidence was lost: {}", copy.dropped.join(", ")));
            }
            if !copy.failed.is_empty() {
                problems.push(format!(
                    "These files did not upload: {}",
                    copy.failed.join(", ")
                ));
                complete = false;
            }
        }
        Err(message) => {
            problems.push(message);
            complete = false;
        }
    }
    if complete && let Err(e) = reviews.mark_evidence_posted(review.id).await {
        tracing::error!(
            "Failed to mark the evidence of review {} as posted: {e}",
            review.id
        );
    }
    Ok(Published {
        thread_id,
        problems,
    })
}

/// Adds the review's replays to the post, as many as fit. Returns a note about any left out.
async fn copy_replays(
    ctx: &Context,
    data: &Data,
    thread_id: i64,
    evidence: &[Evidence],
    actor: u64,
) -> Result<Option<String>> {
    let replays = valid_replays(data, evidence).await?;
    let recordings = ReplayRecordingRepository::new(data.db.pool());
    for replay in &replays {
        if let Err(e) = recordings
            .enqueue_cited(replay.replay_id, actor as i64)
            .await
        {
            tracing::warn!("Failed to queue replay {}: {e}", replay.replay_id);
        }
    }
    let on_post = EvidencePostRepository::new(data.db.pool())
        .replays(thread_id)
        .await?;
    let mut fresh: Vec<PostReplay> = replays
        .into_iter()
        .filter(|replay| !on_post.iter().any(|old| old.replay_id == replay.replay_id))
        .collect();
    let room = evidence_post::MAX_POST_REPLAYS.saturating_sub(on_post.len());
    let left_out = fresh.split_off(room.min(fresh.len()));
    if !fresh.is_empty() {
        ops::add_replays(ctx, data, thread_id, &fresh, actor, None).await?;
    }
    if left_out.is_empty() {
        return Ok(None);
    }
    let ids: Vec<String> = left_out.iter().map(|r| r.replay_id.to_string()).collect();
    Ok(Some(format!(
        "The post is full, so these replays were left out: {}",
        ids.join(", ")
    )))
}

#[derive(Default)]
struct MediaCopy {
    /// The review's files that did not arrive.
    failed: Vec<String>,
    /// Files the post held before and lost in the edit.
    dropped: Vec<String>,
}

/// Copies the review's media that is not on the post yet.
async fn copy_media(
    ctx: &Context,
    data: &Data,
    review: &Review,
    thread_id: i64,
    evidence: &[Evidence],
    actor: u64,
) -> Result<MediaCopy, String> {
    if !evidence.iter().any(|e| e.kind == EvidenceKind::Media) {
        return Ok(MediaCopy::default());
    }
    let unsaved = |e| format!("The evidence post's progress could not be read or saved ({e}).");
    let reviews = ReviewRepository::new(data.db.pool());
    let copied = reviews
        .evidence_progress(review.id)
        .await
        .map_err(unsaved)?
        .copied;
    let (ids, sources): (Vec<i64>, Vec<(String, String)>) = media_sources(ctx, review, evidence)
        .await?
        .into_iter()
        .filter(|(id, _)| !copied.contains(id))
        .unzip();
    if sources.is_empty() {
        return Ok(MediaCopy::default());
    }
    let report = try_add_sources(ctx, data, thread_id, &sources, actor, None)
        .await?
        .report;
    // The new files are the last ones listed, in the order they were given.
    let added = &report.files[report.files.len() - report.added..];
    let (mut arrived, mut failed) = (Vec::new(), Vec::new());
    for ((id, (name, _)), filename) in ids.into_iter().zip(sources).zip(added) {
        if report.lost.contains(filename) {
            failed.push(name);
        } else {
            arrived.push(id);
        }
    }
    reviews
        .mark_media_copied(review.id, &arrived)
        .await
        .map_err(unsaved)?;
    let dropped = report
        .lost
        .iter()
        .filter(|name| !added.contains(name))
        .cloned()
        .collect();
    Ok(MediaCopy { failed, dropped })
}

async fn usable_post(ctx: &Context, data: &Data, target: &Target) -> Result<i64> {
    let repo = EvidencePostRepository::new(data.db.pool());
    match repo.canonical(&target.uuid).await? {
        Some(post) if post.status == Some(PostStatus::Pending) => return Ok(post.thread_id),
        // The tag it confirmed is gone, so it is history now.
        Some(post) if post.status == Some(PostStatus::Confirmed) => {
            ops::archive(ctx, data, post.thread_id).await?
        }
        _ => {}
    }
    if let Reply::Error(message) = create_post(ctx, data, target, None).await? {
        anyhow::bail!(message);
    }
    let post = repo.canonical(&target.uuid).await?;
    Ok(post
        .context("the new evidence post was not indexed")?
        .thread_id)
}

async fn target(data: &Data, uuid: String) -> Target {
    Target {
        username: resolve_username_or_fetch(&uuid, data)
            .await
            .unwrap_or_else(|| uuid.clone()),
        uuid,
    }
}

/// Closes the player's open confirmations after the tag was confirmed by any route.
pub async fn settle_confirmed(ctx: &Context, data: &Data, uuid: &str, staff: i64) -> Result<()> {
    let waiting = ReviewRepository::new(data.db.pool())
        .awaiting_confirmation(&evidence_post::normalize(uuid))
        .await?;
    for review in waiting {
        // Accepting it may still be posting its evidence and deciding whether to close the thread.
        let _closing = super::post::lock_closing(review.id).await;
        settle(ctx, data, &review, ConfirmState::Confirmed(staff)).await?;
    }
    Ok(())
}

async fn settle(ctx: &Context, data: &Data, review: &Review, state: ConfirmState) -> Result<()> {
    if !ReviewRepository::new(data.db.pool())
        .settle_confirm(review.id, state)
        .await?
    {
        return Ok(());
    }
    let Some(thread_id) = review.thread_id else {
        return Ok(());
    };
    let thread = ThreadId::new(thread_id as u64);
    set_thread_closed(ctx, thread, false).await;
    rerender_post(ctx, data, review.id).await;
    if matches!(state, ConfirmState::Confirmed(_)) {
        set_forum_tags(ctx, data, thread_id, review.status, true).await;
    }
    set_thread_closed(ctx, thread, true).await;
    Ok(())
}

async fn set_thread_closed(ctx: &Context, thread: ThreadId, closed: bool) {
    if let Err(e) = thread
        .edit(&ctx.http, EditThread::new().archived(closed).locked(closed))
        .await
    {
        tracing::warn!("Failed to set review thread {thread} closed={closed}: {e}");
    }
}

/// The review's evidence as it is on the post, with the ids of files that were saved without one.
pub async fn live_evidence(ctx: &Context, data: &Data, review: &Review) -> Result<Vec<Evidence>> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review.id).await? else {
        return Ok(Vec::new());
    };
    let mut evidence = repo.evidence(review.id, revision.revision).await?;
    let unidentified = |e: &Evidence| e.kind == EvidenceKind::Media && e.attachment_id.is_none();
    let Some(thread_id) = review.thread_id else {
        return Ok(evidence);
    };
    if !evidence.iter().any(unidentified) {
        return Ok(evidence);
    }
    let (channel, message) = (
        GenericChannelId::new(thread_id as u64),
        MessageId::new(thread_id as u64),
    );
    let posted = message_media(&ctx.http, channel, message).await?;
    let matched = super::posted::match_media(&evidence, &posted, &[]);
    super::publish::save_found_ids(&repo, &evidence, &matched, thread_id).await;
    for piece in evidence.iter_mut().filter(|e| unidentified(e)) {
        piece.attachment_id = matched
            .files
            .get(&piece.id)
            .map(|file| file.attachment_id.get() as i64);
    }
    Ok(evidence)
}

/// Whether every piece of evidence is a replay that no longer or never existed.
pub async fn only_invalid_replays(data: &Data, evidence: &[Evidence]) -> Result<bool> {
    let cites_replay = evidence.iter().any(|e| e.kind == EvidenceKind::Replay);
    Ok(cites_replay && !has_evidence(data, evidence).await?)
}

/// The cited replays that are recorded or can still be.
async fn valid_replays(data: &Data, evidence: &[Evidence]) -> Result<Vec<PostReplay>> {
    let mut replays = cited_replays(evidence);
    let ids: Vec<Uuid> = replays.iter().map(|replay| replay.replay_id).collect();
    let missing = ReplayRecordingRepository::new(data.db.pool())
        .invalid_among(&ids)
        .await?;
    replays.retain(|replay| !missing.contains(&replay.replay_id));
    Ok(replays)
}

fn cited_replays(evidence: &[Evidence]) -> Vec<PostReplay> {
    evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Replay)
        .filter_map(|e| {
            Some(PostReplay {
                replay_id: e.replay_id.as_deref()?.parse().ok()?,
                timestamps: super::render::marked_timestamps(e).map(str::to_owned),
            })
        })
        .collect()
}

async fn media_sources(
    ctx: &Context,
    review: &Review,
    evidence: &[Evidence],
) -> Result<Vec<(i64, (String, String))>, String> {
    let unreadable = || "The review's media could not be read, so nothing was added.".to_string();
    let thread_id = review.thread_id.ok_or_else(unreadable)? as u64;
    let posted = message_media(
        &ctx.http,
        GenericChannelId::new(thread_id),
        MessageId::new(thread_id),
    )
    .await
    .map_err(|_| unreadable())?;

    let matched = super::posted::match_media(evidence, &posted, &[]);
    let mut sources = Vec::new();
    let mut missing = Vec::new();
    for item in evidence.iter().filter(|e| e.kind == EvidenceKind::Media) {
        let name = item.filename.clone().unwrap_or_default();
        match matched.files.get(&item.id) {
            Some(media) => sources.push((item.id, (name, media.url.clone()))),
            // It was never uploaded, so there is nothing to copy.
            None if item.attachment_id.is_none() && matched.absent.contains(&item.id) => {}
            None => missing.push(name),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "These files could not be found on the review, so nothing was added: {}",
            missing.join(", ")
        ));
    }
    Ok(sources)
}

async fn player_state(data: &Data, uuid: &str) -> Result<PlayerState> {
    if is_confirmed(data, uuid).await? {
        return Ok(PlayerState::Confirmed);
    }
    let tags = BlacklistRepository::new(data.db.pool())
        .get_active_tags(uuid)
        .await?;
    let tagged = tags.iter().any(|t| {
        t.tag_type
            .as_deref()
            .is_some_and(|ty| REVIEW_TAGS.contains(&ty))
    });
    Ok(if tagged {
        PlayerState::Ready
    } else {
        PlayerState::Untagged
    })
}

async fn is_confirmed(data: &Data, uuid: &str) -> Result<bool> {
    Ok(BlacklistRepository::new(data.db.pool())
        .get_active_tag(uuid, CONFIRMED_TAG)
        .await?
        .is_some())
}

async fn confirm_role(data: &Data) -> Option<i64> {
    ReviewGuideRepository::new(data.db.pool())
        .get_ping_roles()
        .await
        .ok()
        .and_then(|(_, _, confirm)| confirm)
}

async fn reply(
    ctx: &Context,
    component: &ComponentInteraction,
    view: Vec<CreateComponent<'static>>,
    face: Option<CreateAttachment<'static>>,
) -> Result<()> {
    let mut edit = EditInteractionResponse::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(view);
    if let Some(face) = face {
        edit = edit.new_attachment(face);
    }
    component.edit_response(&ctx.http, edit).await?;
    Ok(())
}

async fn reply_error(ctx: &Context, component: &ComponentInteraction, message: &str) -> Result<()> {
    reply(
        ctx,
        component,
        vec![interact::error_container("Error", message)],
        None,
    )
    .await
}

fn confirmed_emote() -> &'static str {
    lookup_tag(CONFIRMED_TAG).map_or("", |d| d.emote)
}
