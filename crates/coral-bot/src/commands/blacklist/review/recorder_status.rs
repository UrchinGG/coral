use std::time::Duration;

use anyhow::Result;
use blacklist::{EMOTE_EVIDENCE, REPLAYS_NEEDED};
use chrono::{DateTime, Utc};
use serenity::all::*;
use uuid::Uuid;

use database::{
    Evidence, EvidenceKind, ReplayRecording, ReplayRecordingRepository, Review, ReviewRepository,
};

use super::super::evidence_post::render::{replay_block, watch_row};
use super::render::marked_timestamps;
use crate::framework::Data;
use crate::utils::{separator, text};

const CHANGES_CHANNEL: &str = "replay_recording_changed";
const LISTEN_AGAIN: Duration = Duration::from_secs(5);
const TITLE: &str = "## Replay Recorder";

#[derive(Debug, PartialEq)]
struct Status {
    queued: Vec<Uuid>,
    recording: Vec<Recording>,
    ready: Vec<Ready>,
    failed: usize,
}

#[derive(Debug, PartialEq)]
struct Recording {
    replay_id: Uuid,
    ready_estimate: Option<DateTime<Utc>>,
}

#[derive(Debug, PartialEq)]
struct Ready {
    replay_id: Uuid,
    timestamps: Option<String>,
}

pub fn spawn_watcher(ctx: Context, data: Data) {
    tokio::spawn(async move {
        loop {
            if let Err(e) = watch(&ctx, &data).await {
                tracing::warn!("Stopped listening for replay recording changes: {e}");
            }
            tokio::time::sleep(LISTEN_AGAIN).await;
        }
    });
}

pub async fn sync(ctx: &Context, data: &Data, review_id: i64) {
    if let Err(e) = try_sync(ctx, data, review_id).await {
        tracing::warn!("Failed to update the recorder status of review {review_id}: {e}");
    }
}

async fn watch(ctx: &Context, data: &Data) -> Result<()> {
    let mut changes = data.db.listen(CHANGES_CHANNEL).await?;
    loop {
        let change = changes.recv().await?;
        let reviews = ReviewRepository::new(data.db.pool())
            .with_recorder_status_citing(change.payload())
            .await?;
        for review_id in reviews {
            // First, because it may reopen a closed thread, where this message can't be edited.
            super::staff_ping::ping_late_recording(ctx, data, review_id).await;
            sync(ctx, data, review_id).await;
            super::vote::accept_if_ready(ctx, data, review_id).await;
        }
    }
}

async fn try_sync(ctx: &Context, data: &Data, review_id: i64) -> Result<()> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(review) = repo.get(review_id).await? else {
        return Ok(());
    };
    let Some(thread_id) = review.thread_id else {
        return Ok(());
    };
    let thread = GenericChannelId::new(thread_id as u64);
    let status = load(data, &review).await?;
    if let Some(message_id) = repo.recorder_status_message(review_id).await? {
        return edit(ctx, message_id, &review, &status).await;
    }
    if status.is_empty() {
        return Ok(());
    }
    let message = CreateMessage::new()
        .flags(MessageFlags::IS_COMPONENTS_V2)
        .components(components(&status, &review.player_uuid));
    let posted = ctx
        .http
        .send_message(thread, Vec::<CreateAttachment>::new(), &message)
        .await?;
    let message_id = posted.id.get() as i64;
    repo.set_recorder_status_message(review_id, message_id)
        .await?;
    let since_posting = load(data, &review).await?;
    if since_posting != status {
        edit(ctx, message_id, &review, &since_posting).await?;
    }
    Ok(())
}

async fn edit(ctx: &Context, message_id: i64, review: &Review, status: &Status) -> Result<()> {
    super::post::edit_message(
        ctx,
        review,
        message_id,
        &EditMessage::new()
            .flags(MessageFlags::IS_COMPONENTS_V2)
            .components(components(status, &review.player_uuid)),
        Vec::new(),
    )
    .await?;
    Ok(())
}

async fn load(data: &Data, review: &Review) -> Result<Status> {
    let repo = ReviewRepository::new(data.db.pool());
    let Some(revision) = repo.live_revision(review.id).await? else {
        return Ok(Status::of(&[], &[]));
    };
    let evidence = repo.evidence(review.id, revision.revision).await?;
    let cited: Vec<Uuid> = evidence.iter().filter_map(cited_replay).collect();
    let recordings = ReplayRecordingRepository::new(data.db.pool())
        .among(&cited)
        .await?;
    Ok(Status::of(&evidence, &recordings))
}

fn components(status: &Status, suspect_uuid: &str) -> Vec<CreateComponent<'static>> {
    let mut parts = vec![
        text(format!("{TITLE}\n-# {}", status.summary())),
        separator(),
    ];
    if !status.queued.is_empty() {
        let commands: Vec<String> = status.queued.iter().map(quoted_command).collect();
        parts.push(text(format!(
            "**{} Queued**\n{}",
            REPLAYS_NEEDED.emote,
            commands.join("\n")
        )));
    }
    parts.extend(
        status
            .recording
            .iter()
            .map(|recording| text(recording.block())),
    );
    if !status.ready.is_empty() {
        parts.push(text(format!("**{EMOTE_EVIDENCE} Ready**")));
    }
    parts.extend(status.ready.iter().map(|ready| {
        let timestamps = ready.timestamps.as_deref();
        watch_row(
            replay_block(&command(&ready.replay_id), None, timestamps),
            &ready.replay_id.to_string(),
            suspect_uuid,
            timestamps,
        )
    }));
    vec![CreateComponent::Container(CreateContainer::new(parts))]
}

fn cited_replay(piece: &Evidence) -> Option<Uuid> {
    (piece.kind == EvidenceKind::Replay)
        .then(|| piece.replay_id.as_deref()?.parse().ok())
        .flatten()
}

fn command(replay_id: &Uuid) -> String {
    format!("/replay {replay_id}")
}

fn quoted_command(replay_id: &Uuid) -> String {
    format!("`{}`", command(replay_id))
}

impl Status {
    fn of(evidence: &[Evidence], recordings: &[ReplayRecording]) -> Self {
        let mut status = Status {
            queued: Vec::new(),
            recording: Vec::new(),
            ready: Vec::new(),
            failed: 0,
        };
        let mut seen = Vec::new();
        for piece in evidence {
            let Some(replay_id) = cited_replay(piece) else {
                continue;
            };
            if seen.contains(&replay_id) {
                continue;
            }
            seen.push(replay_id);
            let recording = recordings.iter().find(|r| r.replay_id == replay_id);
            match recording.map(|r| r.state.as_str()) {
                Some("recording") => status.recording.push(Recording {
                    replay_id,
                    ready_estimate: recording.and_then(|r| r.ready_estimate),
                }),
                Some("ready") => status.ready.push(Ready {
                    replay_id,
                    timestamps: marked_timestamps(piece).map(str::to_owned),
                }),
                Some("failed") => status.failed += 1,
                _ => status.queued.push(replay_id),
            }
        }
        status
    }

    fn is_empty(&self) -> bool {
        self.recordable() == 0 && self.failed == 0
    }

    fn recordable(&self) -> usize {
        self.queued.len() + self.recording.len() + self.ready.len()
    }

    fn summary(&self) -> String {
        let ready = format!("{} of {} ready", self.ready.len(), self.recordable());
        match self.failed {
            0 => ready,
            failed => format!("{ready}, {failed} failed"),
        }
    }
}

impl Recording {
    fn block(&self) -> String {
        let mut lines = vec!["## Recording".to_owned(), quoted_command(&self.replay_id)];
        if let Some(estimate) = self.ready_estimate {
            lines.push(format!("Ready <t:{}:R>", estimate.timestamp()));
        }
        let quoted: Vec<String> = lines.iter().map(|line| format!("> {line}")).collect();
        quoted.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay(replay_id: Uuid, timestamps: Option<&str>) -> Evidence {
        Evidence {
            id: 0,
            review_id: 0,
            revision: 1,
            kind: EvidenceKind::Replay,
            replay_id: Some(replay_id.to_string()),
            replay_ts: timestamps.map(str::to_owned),
            filename: None,
            content_type: None,
            attachment_message_id: None,
            attachment_id: None,
            note: None,
            added_by: 0,
            added_at: Utc::now(),
            position: 0,
        }
    }

    fn recording(replay_id: Uuid, state: &str) -> ReplayRecording {
        ReplayRecording {
            replay_id,
            requested_by: 0,
            state: state.to_owned(),
            state_detail: String::new(),
            account_id: None,
            attempts: 0,
            needs_rank_above: None,
            duration_ms: None,
            size_bytes: None,
            played_before: Utc::now(),
            recorded_ms: Vec::new(),
            ready_estimate: None,
            queued_at: Utc::now(),
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn failed_replays_are_counted_but_not_listed() {
        let ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
        let evidence = [
            replay(ids[0], Some("0:32, 2:26")),
            replay(ids[1], None),
            replay(ids[2], None),
            replay(ids[3], None),
            replay(ids[4], None),
            replay(ids[0], None),
        ];
        let recordings = [
            recording(ids[0], "ready"),
            recording(ids[1], "recording"),
            recording(ids[2], "queued"),
            recording(ids[3], "failed"),
        ];
        let status = Status::of(&evidence, &recordings);

        assert_eq!(status.summary(), "1 of 4 ready, 1 failed");
        assert_eq!(status.queued, [ids[2], ids[4]]);
        assert_eq!(status.ready[0].timestamps.as_deref(), Some("0:32, 2:26"));
        assert_eq!(
            status.recording[0].block(),
            format!("> ## Recording\n> `/replay {}`", ids[1])
        );
        assert_eq!(Status::of(&evidence[1..2], &[]).summary(), "0 of 1 ready");
    }
}
