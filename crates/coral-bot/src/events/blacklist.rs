use chrono::Utc;
use serenity::all::*;

use coral_redis::{BlacklistEvent, EventSubscriber};
use database::{BlacklistRepository, PlayerEvent, StrikeRepository};

use crate::commands::blacklist::channel;
use crate::framework::Data;
use crate::utils::resolve_username_or_fetch;

pub fn spawn_subscriber(ctx: Context, data: Data) {
    let redis_url = data.redis_url.clone();

    tokio::spawn(async move {
        loop {
            let ctx = ctx.clone();
            let data = data.clone();

            let result = EventSubscriber::run(&redis_url, move |event| {
                let ctx = ctx.clone();
                let data = data.clone();
                async move {
                    if let Err(e) = handle_event(&ctx, &data, event).await {
                        tracing::error!("Failed to handle blacklist event: {e}");
                    }
                }
            })
            .await;

            if let Err(e) = result {
                tracing::error!("Blacklist event subscriber disconnected: {e}");
            }

            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

async fn handle_event(ctx: &Context, data: &Data, event: BlacklistEvent) -> anyhow::Result<()> {
    let repo = BlacklistRepository::new(data.db.pool());

    match event {
        BlacklistEvent::TagAdded {
            uuid,
            tag_id,
            added_by,
            silent,
            review_url,
        } => {
            let tag = fetch_event(&repo, tag_id, "TagAdded").await?;
            if let (Some(tag_type), Some(expires_at)) = (tag.tag_type.clone(), tag.expires_at) {
                schedule_expiry(data.clone(), uuid.clone(), tag_type, tag_id, expires_at);
            }
            if is_confirmed(&tag) {
                settle_confirmed(ctx, data, &uuid, added_by).await;
            }
            let all_tags = repo.get_active_tags(&uuid).await.unwrap_or_default();
            let name = resolve_name(data, &uuid).await;
            channel::post_new_tag(
                ctx,
                data,
                &uuid,
                &name,
                &tag,
                &all_tags,
                silent,
                review_url.as_deref(),
            )
            .await;
        }

        BlacklistEvent::TagOverwritten {
            uuid,
            old_tag_id,
            new_tag_id,
            overwritten_by,
            silent,
            skip_notice,
            ..
        } => {
            let new_tag = fetch_event(&repo, new_tag_id, "TagOverwritten").await?;
            let old_tag = fetch_event(&repo, old_tag_id, "TagOverwritten").await?;
            if let (Some(tag_type), Some(expires_at)) =
                (new_tag.tag_type.clone(), new_tag.expires_at)
            {
                schedule_expiry(data.clone(), uuid.clone(), tag_type, new_tag_id, expires_at);
            }
            if is_confirmed(&old_tag) && !is_confirmed(&new_tag) {
                archive_evidence(ctx, data, &uuid).await;
            }
            sync_unconfirmed_evidence(ctx, data, &uuid).await;
            if is_confirmed(&new_tag) {
                settle_confirmed(ctx, data, &uuid, overwritten_by).await;
            }
            let all_tags = repo.get_active_tags(&uuid).await.unwrap_or_default();
            let name = resolve_name(data, &uuid).await;
            channel::post_tag_changed(
                ctx,
                data,
                &uuid,
                &name,
                &old_tag,
                &new_tag,
                "Tag Overwritten",
                overwritten_by as u64,
            )
            .await;
            channel::post_overwritten_tag(
                ctx,
                data,
                &uuid,
                &name,
                &old_tag,
                &new_tag,
                &all_tags,
                silent,
                !skip_notice,
                None,
            )
            .await;
        }

        BlacklistEvent::TagRemoved {
            uuid,
            tag_id,
            removed_by,
            silent,
        } => {
            let Some(tag) = repo.get_event_by_id(tag_id).await? else {
                tracing::warn!("event {tag_id} not found for TagRemoved");
                return Ok(());
            };
            if is_confirmed(&tag) {
                archive_evidence(ctx, data, &uuid).await;
            }
            sync_unconfirmed_evidence(ctx, data, &uuid).await;
            let name = resolve_name(data, &uuid).await;
            channel::post_tag_removed(
                ctx,
                data,
                &uuid,
                &name,
                &tag,
                Some(removed_by as u64),
                silent,
            )
            .await;
        }

        BlacklistEvent::TagExpired { uuid, tag_id } => {
            let tag = fetch_event(&repo, tag_id, "TagExpired").await?;
            let name = resolve_name(data, &uuid).await;
            // Mod log only: whether the tag was added silently isn't stored, so a public
            // notice could reveal a tag that was never announced.
            channel::post_tag_removed(ctx, data, &uuid, &name, &tag, None, true).await;
        }

        BlacklistEvent::PlayerLocked {
            uuid,
            locked_by,
            reason,
        } => {
            let name = resolve_name(data, &uuid).await;
            let expires_at = repo
                .get_lock_state(&uuid)
                .await
                .ok()
                .and_then(|state| state.expires_at);
            channel::post_lock_change(
                ctx,
                data,
                &uuid,
                &name,
                true,
                Some(&reason),
                expires_at,
                locked_by as u64,
            )
            .await;
        }

        BlacklistEvent::PlayerUnlocked { uuid, unlocked_by } => {
            let name = resolve_name(data, &uuid).await;
            channel::post_lock_change(
                ctx,
                data,
                &uuid,
                &name,
                false,
                None,
                None,
                unlocked_by as u64,
            )
            .await;
        }

        BlacklistEvent::TagEdited { .. } => {}

        BlacklistEvent::StrikeIssued { strike_id } => {
            if let Some(strike) = StrikeRepository::new(data.db.pool()).get(strike_id).await? {
                crate::strikes::after_issue(ctx, data, &strike).await;
            }
        }

        BlacklistEvent::StrikeRevoked { strike_id } => {
            if let Some(strike) = StrikeRepository::new(data.db.pool()).get(strike_id).await? {
                crate::strikes::after_revoke(ctx, data, &strike).await;
            }
        }
    }

    Ok(())
}

/// The tag may have been confirmed somewhere else than on the review.
async fn settle_confirmed(ctx: &Context, data: &Data, uuid: &str, staff: i64) {
    if let Err(e) =
        crate::commands::blacklist::review::staff_ping::settle_confirmed(ctx, data, uuid, staff)
            .await
    {
        tracing::error!("Closing the confirmation of {uuid} failed: {e}");
    }
}

fn is_confirmed(tag: &PlayerEvent) -> bool {
    tag.tag_type.as_deref() == Some("confirmed_cheater")
}

async fn archive_evidence(ctx: &Context, data: &Data, uuid: &str) {
    if let Err(e) =
        crate::commands::blacklist::evidence_post::ops::archive_for_player(ctx, data, uuid).await
    {
        tracing::error!("Archiving the evidence post for {uuid} failed: {e}");
    }
}

async fn sync_unconfirmed_evidence(ctx: &Context, data: &Data, uuid: &str) {
    if let Err(e) =
        crate::commands::blacklist::evidence_post::ops::sync_unconfirmed(ctx, data, uuid).await
    {
        tracing::error!("Updating the evidence post for {uuid} failed: {e}");
    }
}

async fn fetch_event(
    repo: &BlacklistRepository<'_>,
    event_id: i64,
    event_name: &str,
) -> anyhow::Result<PlayerEvent> {
    repo.get_event_by_id(event_id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("event {event_id} not found for {event_name}"))
}

async fn resolve_name(data: &Data, uuid: &str) -> String {
    resolve_username_or_fetch(uuid, data)
        .await
        .unwrap_or_else(|| uuid.to_string())
}

fn schedule_expiry(
    data: Data,
    uuid: String,
    tag_type: String,
    tag_id: i64,
    expires_at: chrono::DateTime<Utc>,
) {
    tokio::spawn(async move {
        let delay = (expires_at - Utc::now()).to_std().unwrap_or_default();
        tokio::time::sleep(delay).await;
        let latest = BlacklistRepository::new(data.db.pool())
            .latest_tag_event(&uuid, &tag_type)
            .await;
        // a removal or overwrite since scheduling means this tag never reached its expiry
        match latest {
            Ok(Some(event)) if event.id == tag_id => {
                data.event_publisher
                    .publish(&BlacklistEvent::TagExpired { uuid, tag_id })
                    .await;
            }
            Ok(_) => {}
            Err(e) => tracing::error!("failed to check expiry of tag {tag_id}: {e}"),
        }
    });
}

pub async fn hydrate_expiring_tags(data: Data) {
    let repo = BlacklistRepository::new(data.db.pool());
    match repo.get_active_expiring_tags().await {
        Ok(tags) => {
            let count = tags.len();
            for tag in tags {
                if let (Some(tag_type), Some(expires_at)) = (tag.tag_type, tag.expires_at) {
                    schedule_expiry(data.clone(), tag.uuid, tag_type, tag.id, expires_at);
                }
            }
            tracing::info!("scheduled expiry for {count} active tags");
        }
        Err(e) => tracing::error!("failed to hydrate expiring tags: {e}"),
    }
}
