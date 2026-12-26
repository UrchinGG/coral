//! Editing the messages of a review: one update at a time, and also after Discord archived the
//! thread for being idle.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{Result, anyhow};
use serenity::all::*;
use serenity::http::{HttpError, JsonErrorCode};
use tokio::sync::OwnedMutexGuard;

use database::{Review, ReviewStatus};

use super::super::evidence_post::reopen_if_idle;

static POSTS: LazyLock<Locks<i64>> = LazyLock::new(Locks::default);
static CLOSINGS: LazyLock<Locks<i64>> = LazyLock::new(Locks::default);

/// One lock per key, kept only while somebody holds or waits for it.
#[derive(Default)]
pub(super) struct Locks<K>(Mutex<HashMap<K, Arc<tokio::sync::Mutex<()>>>>);

impl<K: Eq + Hash> Locks<K> {
    pub(super) async fn hold(&self, key: K) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.lock().unwrap();
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            locks.entry(key).or_default().clone()
        };
        lock.lock_owned().await
    }
}

/// Held from reading a review's state until its post shows that state. Without it a slow update
/// overwrites a newer one, leaving old votes or no Confirm button on the post.
pub async fn lock(review_id: i64) -> OwnedMutexGuard<()> {
    POSTS.hold(review_id).await
}

/// Held while a review is resolved and its thread closed, and while a late confirmation reopens the
/// thread, so the thread is never locked with a confirmation still waiting. Take it before [`lock`].
pub async fn lock_closing(review_id: i64) -> OwnedMutexGuard<()> {
    CLOSINGS.hold(review_id).await
}

/// Edits a message in the review's thread. Discord refuses edits in an archived thread, so an open
/// review's thread is reopened first. A closed review was archived on purpose, so its message stays
/// as it is and this returns false.
pub async fn edit_message(
    ctx: &Context,
    review: &Review,
    message_id: i64,
    edit: &EditMessage<'_>,
    uploads: Vec<CreateAttachment<'static>>,
) -> Result<bool> {
    let thread_id = review
        .thread_id
        .ok_or_else(|| anyhow!("review {} has no thread", review.id))?;
    let channel = GenericChannelId::new(thread_id as u64);
    let message = MessageId::new(message_id as u64);
    match ctx
        .http
        .edit_message(channel, message, edit, uploads.clone())
        .await
    {
        Ok(_) => Ok(true),
        Err(e) if is_archived(&e) && review.status == ReviewStatus::Open => {
            reopen_if_idle(ctx, thread_id).await;
            ctx.http
                .edit_message(channel, message, edit, uploads)
                .await?;
            Ok(true)
        }
        Err(e) if is_archived(&e) => {
            tracing::debug!("Left closed review {} as it was: {e}", review.id);
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

fn is_archived(error: &serenity::Error) -> bool {
    matches!(
        error,
        serenity::Error::Http(HttpError::UnsuccessfulRequest(response))
            if response.error.code == JsonErrorCode::OperationOnArchivedThread
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn updates_of_one_review_wait_for_each_other() {
        let held = lock(-1).await;
        let wait = Duration::from_millis(20);
        assert!(tokio::time::timeout(wait, lock(-1)).await.is_err());
        assert!(tokio::time::timeout(wait, lock(-2)).await.is_ok());
        drop(held);
        assert!(tokio::time::timeout(wait, lock(-1)).await.is_ok());
    }
}
