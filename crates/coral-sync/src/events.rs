use serenity::all::*;

use coral_redis::{SyncEvent, SyncEventPublisher, SyncEventSubscriber};

use crate::framework::Data;

pub async fn publish(data: &Data, event: SyncEvent) {
    match &data.redis {
        Some(redis) => SyncEventPublisher::new(redis.clone()).publish(&event).await,
        None => tracing::warn!("Redis is unavailable; a sync event was not published"),
    }
}

pub fn spawn_sync_subscriber(ctx: Context, data: Data) {
    let redis_url = data.redis_url.clone();

    tokio::spawn(async move {
        loop {
            let ctx = ctx.clone();
            let data = data.clone();

            let result = SyncEventSubscriber::run(&redis_url, move |event| {
                let handled = tokio::spawn(handle_event(ctx.clone(), data.clone(), event));
                async move {
                    if let Err(e) = handled.await {
                        tracing::error!("Sync event handler failed: {e}");
                    }
                }
            })
            .await;

            if let Err(e) = result {
                tracing::error!("Sync event subscriber disconnected: {e}");
            }

            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

async fn handle_event(ctx: Context, data: Data, event: SyncEvent) {
    match event {
        SyncEvent::SyncUser { discord_id } => {
            crate::service::sync_user(ctx, data, UserId::new(discord_id)).await;
        }
        SyncEvent::GuildJobQueued { job_id } => {
            crate::jobs::spawn_job(ctx, data, job_id);
        }
        SyncEvent::GuildJobCancelRequested { job_id } => {
            crate::jobs::request_cancel(&data, job_id);
        }
        SyncEvent::GuildJobProgress { .. }
        | SyncEvent::GuildJobFinished { .. }
        | SyncEvent::ReviewThreadMedia { .. } => {}
    }
}
