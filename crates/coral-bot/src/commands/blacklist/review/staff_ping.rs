use anyhow::Result;
use blacklist::lookup as lookup_tag;
use serenity::all::*;

use database::{
    BlacklistRepository, ConfirmState, Evidence, EvidenceKind, EvidencePostRepository, PostReplay,
    ReplayRecordingRepository, Review, ReviewGuideRepository, ReviewRepository, ReviewStatus,
};
use uuid::Uuid;

use super::super::evidence_post::confirm::{Reply, Target, confirm_flow};
use super::super::evidence_post::convert::{Conversion, Credit};
use super::super::evidence_post::{self, menu::add_sources, ops, render};
use super::REVIEW_TAGS;
use super::publish::{rerender_post, set_forum_tags};
use crate::commands::blacklist::tag::get_rank;
use crate::framework::{AccessRank, Data};
use crate::interact;
use crate::utils::discord_media::message_media;
use crate::utils::resolve_username_or_fetch;

const PROMPT: &str = "Accepted with evidence. Confirm or dismiss it on the post above.";
const ALREADY_HANDLED: &str = "This tag was already confirmed or dismissed";
const CONFIRMED_TAG: &str = "confirmed_cheater";

enum PlayerState {
    Confirmed,
    Untagged,
    HasPost,
    Ready,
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
    let target = Target {
        username: resolve_username_or_fetch(&uuid, data)
            .await
            .unwrap_or_else(|| uuid.clone()),
        uuid,
    };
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
        PlayerState::Confirmed | PlayerState::HasPost => {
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
    let Some(post) = EvidencePostRepository::new(data.db.pool())
        .canonical(&target.uuid)
        .await?
    else {
        return reply_error(ctx, component, "The evidence post could not be found").await;
    };
    let evidence = live_evidence(data, review).await?;
    let mut lines = Vec::new();
    if evidence.iter().any(|e| e.kind == EvidenceKind::Media) {
        let summary = match media_sources(ctx, review, &evidence).await {
            Ok(sources) => {
                add_sources(
                    ctx,
                    data,
                    post.thread_id,
                    &sources,
                    staff,
                    Credit::OriginalTagger,
                )
                .await
            }
            Err(message) => message,
        };
        lines.push(summary.lines().collect::<Vec<_>>().join(" "));
    }
    let replays = recorded_replays(data, &evidence).await?;
    if !replays.is_empty() {
        let added = ops::add_replays(
            ctx,
            data,
            post.thread_id,
            &replays,
            staff,
            Credit::OriginalTagger,
        );
        lines.push(match added.await {
            Ok(Conversion::Failed(cause)) => format!("The tag could not be confirmed. {cause}"),
            Ok(_) => format!("Added {} recorded replay(s).", replays.len()),
            Err(e) => e.to_string(),
        });
    }
    if !is_confirmed(data, &target.uuid).await? {
        lines.push("The tag is not confirmed yet. Finish with Add Media on the post.".to_string());
    }
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    let view = render::notice(
        &format!("{} Evidence Post Created", confirmed_emote()),
        &target.username,
        Some(&evidence_post::thread_link(data, post.thread_id)),
        &lines,
    );
    let face = Some(evidence_post::face_attachment(data, &target.uuid).await);
    reply(ctx, component, view, face).await?;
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
    settle(ctx, data, &review, ConfirmState::Dismissed(staff as i64)).await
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
        || !needs_confirmation(data, &review).await?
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

async fn needs_confirmation(data: &Data, review: &Review) -> Result<bool> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review.id).await? else {
        return Ok(false);
    };
    if !REVIEW_TAGS.contains(&revision.tag_type.as_str()) {
        return Ok(false);
    }
    let evidence = repo.evidence(review.id, revision.revision).await?;
    let has_evidence = evidence.iter().any(|e| e.kind == EvidenceKind::Media)
        || !recorded_replays(data, &evidence).await?.is_empty();
    let uuid = evidence_post::normalize(&review.player_uuid);
    if !has_evidence
        || is_confirmed(data, &uuid).await?
        || EvidencePostRepository::new(data.db.pool())
            .canonical(&uuid)
            .await?
            .is_some()
    {
        return Ok(false);
    }
    Ok(true)
}

async fn open_confirmation(ctx: &Context, data: &Data, review: &Review) -> Result<bool> {
    let Some(thread_id) = review.thread_id else {
        return Ok(false);
    };
    if !needs_confirmation(data, review).await?
        || !ReviewRepository::new(data.db.pool())
            .open_confirm(review.id)
            .await?
    {
        return Ok(false);
    }
    // The buttons are on the review's post, so staff can confirm even if this message fails.
    if let Err(e) = post_ping(ctx, data, thread_id).await {
        tracing::warn!(
            "Failed to post the confirm ping in review {}: {e}",
            review.id
        );
    }
    Ok(true)
}

async fn post_ping(ctx: &Context, data: &Data, thread_id: i64) -> Result<()> {
    let mut lines: Vec<String> = confirm_role(data)
        .await
        .map(|id| format!("<@&{id}>"))
        .into_iter()
        .collect();
    lines.push(format!("-# {} {PROMPT}", confirmed_emote()));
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

async fn live_evidence(data: &Data, review: &Review) -> Result<Vec<Evidence>> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review.id).await? else {
        return Ok(Vec::new());
    };
    Ok(repo.evidence(review.id, revision.revision).await?)
}

async fn recorded_replays(data: &Data, evidence: &[Evidence]) -> Result<Vec<PostReplay>> {
    let cited: Vec<PostReplay> = evidence
        .iter()
        .filter(|e| e.kind == EvidenceKind::Replay)
        .filter_map(|e| {
            Some(PostReplay {
                replay_id: e.replay_id.as_deref()?.parse().ok()?,
                timestamps: super::render::marked_timestamps(e).map(str::to_owned),
            })
        })
        .collect();
    let ids: Vec<Uuid> = cited.iter().map(|replay| replay.replay_id).collect();
    let ready = ReplayRecordingRepository::new(data.db.pool())
        .ready_among(&ids)
        .await?;
    let recorded = |replay: &PostReplay| ready.contains(&replay.replay_id);
    Ok(cited.into_iter().filter(recorded).collect())
}

async fn media_sources(
    ctx: &Context,
    review: &Review,
    evidence: &[Evidence],
) -> Result<Vec<(String, String)>, String> {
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
            Some(media) => sources.push((name, media.url.clone())),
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
    if sources.is_empty() {
        return Err("The review has no media to copy.".to_string());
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
    if !tagged {
        return Ok(PlayerState::Untagged);
    }
    let has_post = EvidencePostRepository::new(data.db.pool())
        .canonical(uuid)
        .await?
        .is_some();
    Ok(if has_post {
        PlayerState::HasPost
    } else {
        PlayerState::Ready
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
