use chrono::{DateTime, Duration, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub(crate) const COLUMNS: &str = "replay_id, requested_by, state, state_detail, account_id, attempts, \
     needs_rank_above, duration_ms, size_bytes, played_before, recorded_ms, ready_estimate, queued_at, started_at, finished_at";
const RANK_ORDER: &str = "ARRAY['none', 'vip', 'vip_plus', 'mvp', 'mvp_plus', 'mvp_plus_plus']";
const VIEWING_MINUTES: &str = "CASE $2 WHEN 'none' THEN 30 WHEN 'vip' THEN 1440 WHEN 'vip_plus' THEN 2880 WHEN 'mvp' THEN 4320 END";
const RANKS: [&str; 6] = [
    "none",
    "vip",
    "vip_plus",
    "mvp",
    "mvp_plus",
    "mvp_plus_plus",
];
const VIEWING_MINUTES_BY_RANK: [Option<i64>; 6] =
    [Some(30), Some(1440), Some(2880), Some(4320), None, None];
const WATCH_PAGE: &str = "https://urchin.gg/replays";
/// The failure detail of a replay that Hypixel does not have.
pub const REPLAY_NOT_FOUND_DETAIL: &str = "Replay was not found on Hypixel.";
/// Hypixel deletes replays after this long, so one not recorded by then is gone.
const REPLAY_KEPT_DAYS: i32 = 4;
const ESTIMATE_DRIFT_SECONDS: i32 = 5;
const DASHED_UUID: &str = "^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$";

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ReplayRecording {
    pub replay_id: Uuid,
    pub requested_by: i64,
    pub state: String,
    pub state_detail: String,
    pub account_id: Option<i64>,
    pub attempts: i16,
    pub needs_rank_above: Option<String>,
    pub duration_ms: Option<i32>,
    pub size_bytes: Option<i64>,
    pub played_before: DateTime<Utc>,
    pub recorded_ms: Vec<i32>,
    pub ready_estimate: Option<DateTime<Utc>>,
    pub queued_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub struct ReplayRecordingRepository<'a> {
    pool: &'a PgPool,
}

pub fn suspect_watch_url(replay_id: &str, suspect_uuid: &str, timestamps: Option<&str>) -> String {
    let seconds: Vec<String> = timestamps
        .and_then(blacklist::parse_timestamps)
        .unwrap_or_default()
        .iter()
        .map(u32::to_string)
        .collect();
    let marked = match seconds.is_empty() {
        true => String::new(),
        false => format!("&t={}", seconds.join(",")),
    };
    format!(
        "{WATCH_PAGE}?id={replay_id}&suspect={}{marked}",
        suspect_uuid.replace('-', "")
    )
}

impl ReplayRecording {
    pub fn may_be_opened_by(&self, rank: &str) -> bool {
        let place = |rank: &str| RANKS.iter().position(|known| *known == rank);
        let Some(held) = place(rank) else {
            return false;
        };
        let above_floor = self
            .needs_rank_above
            .as_deref()
            .and_then(place)
            .is_none_or(|floor| held > floor);
        let in_window = VIEWING_MINUTES_BY_RANK[held]
            .is_none_or(|minutes| self.played_before > Utc::now() - Duration::minutes(minutes));
        above_floor && in_window
    }

    pub fn watch_url(&self) -> String {
        format!("{WATCH_PAGE}?id={}", self.replay_id)
    }
}

impl<'a> ReplayRecordingRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn enqueue(&self, replay_id: Uuid, requested_by: i64) -> Result<bool, sqlx::Error> {
        let inserted = sqlx::query(
            "INSERT INTO replay_recordings (replay_id, requested_by) VALUES ($1, $2)
             ON CONFLICT (replay_id) DO NOTHING",
        )
        .bind(replay_id)
        .bind(requested_by)
        .execute(self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    /// Queues a replay that reviews cite. It is at least as old as its first citation, which decides
    /// how soon it is recorded.
    pub async fn enqueue_cited(
        &self,
        replay_id: Uuid,
        requested_by: i64,
    ) -> Result<bool, sqlx::Error> {
        let inserted = sqlx::query(
            "INSERT INTO replay_recordings (replay_id, requested_by, played_before)
             SELECT $1, $2, COALESCE(MIN(added_at), NOW()) FROM review_evidence
             WHERE LOWER(replay_id) = $1::text
             ON CONFLICT (replay_id) DO NOTHING",
        )
        .bind(replay_id)
        .bind(requested_by)
        .execute(self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    pub async fn enqueue_from_reviews(
        &self,
        added_within_days: i32,
        waiting_per_submitter: i64,
    ) -> Result<u64, sqlx::Error> {
        let inserted = sqlx::query(&format!(
            "WITH cited AS (
                 SELECT CASE WHEN e.replay_id ~* '{DASHED_UUID}' THEN e.replay_id::uuid END
                            AS replay_id,
                        e.added_by, e.added_at
                 FROM review_evidence e
                 JOIN review_revision v ON v.review_id = e.review_id AND v.revision = e.revision
                 WHERE e.kind = 'replay' AND v.published_at IS NOT NULL
                   AND e.added_at > NOW() - make_interval(days => $1)
             ),
             fresh AS (
                 SELECT DISTINCT ON (replay_id) replay_id, added_by, added_at
                 FROM cited
                 WHERE replay_id IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM replay_recordings r WHERE r.replay_id = cited.replay_id
                   )
                 ORDER BY replay_id, added_at
             ),
             placed AS (
                 SELECT replay_id, added_by, added_at,
                        ROW_NUMBER() OVER (PARTITION BY added_by ORDER BY added_at) AS place,
                        (SELECT COUNT(*) FROM replay_recordings r
                         WHERE r.requested_by = fresh.added_by
                           AND r.state IN ('queued', 'recording')) AS waiting
                 FROM fresh
             )
             INSERT INTO replay_recordings (replay_id, requested_by, played_before)
             SELECT replay_id, added_by, added_at FROM placed WHERE place + waiting <= $2
             ON CONFLICT (replay_id) DO NOTHING"
        ))
        .bind(added_within_days)
        .bind(waiting_per_submitter)
        .execute(self.pool)
        .await?;
        Ok(inserted.rows_affected())
    }

    pub async fn claim(
        &self,
        account_id: i64,
        account_rank: &str,
    ) -> Result<Option<ReplayRecording>, sqlx::Error> {
        sqlx::query_as(&format!(
            "UPDATE replay_recordings
             SET state = 'recording', state_detail = '', account_id = $1,
                 attempts = attempts + 1, started_at = NOW(), recorded_ms = '{{}}',
                 ready_estimate = NULL
             WHERE replay_id = (
                 SELECT replay_id FROM replay_recordings
                 WHERE state = 'queued' AND retry_at <= NOW()
                   AND (needs_rank_above IS NULL
                        OR array_position({RANK_ORDER}, $2)
                           > array_position({RANK_ORDER}, needs_rank_above))
                   AND COALESCE(
                       played_before > NOW() - make_interval(mins => {VIEWING_MINUTES}), TRUE
                   )
                 ORDER BY played_before LIMIT 1 FOR UPDATE SKIP LOCKED
             )
             RETURNING {COLUMNS}"
        ))
        .bind(account_id)
        .bind(account_rank)
        .fetch_optional(self.pool)
        .await
    }

    /// `claimed_at` is the claim's `started_at`. mark_ready, mark_failed and requeue ignore a
    /// write from an earlier claim, because every claim stamps a new `started_at`.
    /// (`attempts` can't tell claims apart: retry_failed resets it to 0.)
    pub async fn mark_ready(
        &self,
        replay_id: Uuid,
        claimed_at: Option<DateTime<Utc>>,
        duration_ms: i32,
        size_bytes: i64,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE replay_recordings
             SET state = 'ready', state_detail = '', duration_ms = $2, size_bytes = $3,
                 finished_at = NOW()
             WHERE replay_id = $1 AND started_at IS NOT DISTINCT FROM $4",
        )
        .bind(replay_id)
        .bind(duration_ms)
        .bind(size_bytes)
        .bind(claimed_at)
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    pub async fn mark_failed(
        &self,
        replay_id: Uuid,
        claimed_at: Option<DateTime<Utc>>,
        detail: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE replay_recordings
             SET state = 'failed', state_detail = $2, finished_at = NOW()
             WHERE replay_id = $1 AND started_at IS NOT DISTINCT FROM $3",
        )
        .bind(replay_id)
        .bind(detail)
        .bind(claimed_at)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn requeue(
        &self,
        replay_id: Uuid,
        claimed_at: Option<DateTime<Utc>>,
        detail: &str,
        retry_after_seconds: f64,
        needs_rank_above: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE replay_recordings
             SET state = 'queued', state_detail = $2, account_id = NULL,
                 retry_at = NOW() + make_interval(secs => $3),
                 needs_rank_above = COALESCE($4, needs_rank_above)
             WHERE replay_id = $1 AND started_at IS NOT DISTINCT FROM $5",
        )
        .bind(replay_id)
        .bind(detail)
        .bind(retry_after_seconds)
        .bind(needs_rank_above)
        .bind(claimed_at)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn retry_failed(&self, replay_id: Uuid) -> Result<bool, sqlx::Error> {
        let retried = sqlx::query(
            "UPDATE replay_recordings
             SET state = 'queued', state_detail = '', attempts = 0, retry_at = NOW(),
                 needs_rank_above = NULL, finished_at = NULL
             WHERE replay_id = $1 AND state = 'failed'",
        )
        .bind(replay_id)
        .execute(self.pool)
        .await?;
        Ok(retried.rows_affected() == 1)
    }

    pub async fn requeue_abandoned(&self, started_before_hours: i32) -> Result<u64, sqlx::Error> {
        let requeued = sqlx::query(
            "UPDATE replay_recordings r
             SET state = 'queued', account_id = NULL
             WHERE r.state = 'recording'
               AND (r.started_at < NOW() - make_interval(hours => $1)
                    OR NOT EXISTS (
                        SELECT 1 FROM recorder_accounts a
                        WHERE a.id = r.account_id AND a.enabled AND a.state <> 'stopped'
                    ))",
        )
        .bind(started_before_hours)
        .execute(self.pool)
        .await?;
        Ok(requeued.rows_affected())
    }

    pub async fn seconds_until_next_retry(&self) -> Result<Option<f64>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM MIN(retry_at) - NOW())::float8
             FROM replay_recordings WHERE state = 'queued' AND retry_at > NOW()",
        )
        .fetch_one(self.pool)
        .await
    }

    pub async fn requeue_all_recording(&self) -> Result<u64, sqlx::Error> {
        let requeued = sqlx::query(
            "UPDATE replay_recordings SET state = 'queued', account_id = NULL
             WHERE state = 'recording'",
        )
        .execute(self.pool)
        .await?;
        Ok(requeued.rows_affected())
    }

    pub async fn started_recently(
        &self,
        account_id: i64,
        within_hours: i32,
    ) -> Result<i64, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM replay_recordings
             WHERE account_id = $1 AND started_at > NOW() - make_interval(hours => $2)",
        )
        .bind(account_id)
        .bind(within_hours)
        .fetch_one(self.pool)
        .await
    }

    pub async fn get(&self, replay_id: Uuid) -> Result<Option<ReplayRecording>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM replay_recordings WHERE replay_id = $1"
        ))
        .bind(replay_id)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn among(&self, replays: &[Uuid]) -> Result<Vec<ReplayRecording>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLUMNS} FROM replay_recordings WHERE replay_id = ANY($1)"
        ))
        .bind(replays)
        .fetch_all(self.pool)
        .await
    }

    pub async fn ready_among(&self, replays: &[Uuid]) -> Result<Vec<Uuid>, sqlx::Error> {
        let ready: Vec<Uuid> = sqlx::query_scalar(
            "SELECT replay_id FROM replay_recordings WHERE replay_id = ANY($1) AND state = 'ready'",
        )
        .bind(replays)
        .fetch_all(self.pool)
        .await?;
        Ok(replays
            .iter()
            .copied()
            .filter(|replay| ready.contains(replay))
            .collect())
    }

    /// Those of `replays` that can't be watched: not recorded, and either missing
    /// from Hypixel or first seen here longer ago than Hypixel keeps replays.
    pub async fn invalid_among(&self, replays: &[Uuid]) -> Result<Vec<Uuid>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT id FROM UNNEST($1::uuid[]) AS id
             LEFT JOIN replay_recordings r ON r.replay_id = id
             WHERE COALESCE(r.state, '') NOT IN ('ready', 'recording')
               AND ((r.state = 'failed' AND r.state_detail = $2)
                    OR LEAST(r.played_before,
                             (SELECT MIN(e.added_at) FROM review_evidence e
                              WHERE LOWER(e.replay_id) = id::text),
                             (SELECT MIN(p.added_at) FROM evidence_post_replays p
                              WHERE p.replay_id = id))
                       < NOW() - make_interval(days => $3))",
        )
        .bind(replays)
        .bind(REPLAY_NOT_FOUND_DETAIL)
        .bind(REPLAY_KEPT_DAYS)
        .fetch_all(self.pool)
        .await
    }

    pub async fn players(&self, replay_id: Uuid) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT uuid FROM replay_recording_players WHERE replay_id = $1 AND NOT unidentified",
        )
        .bind(replay_id)
        .fetch_all(self.pool)
        .await
    }

    pub async fn set_progress(
        &self,
        replay_id: Uuid,
        duration_ms: i32,
        recorded_ms: &[i32],
        remaining_ms: i32,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "WITH estimate AS (SELECT NOW() + make_interval(secs => $4 / 1000.0) AS ready_at)
             UPDATE replay_recordings SET duration_ms = $2, recorded_ms = $3,
                 ready_estimate = CASE
                     WHEN ABS(EXTRACT(EPOCH FROM estimate.ready_at - ready_estimate)) <= $5
                     THEN ready_estimate ELSE estimate.ready_at END
             FROM estimate
             WHERE replay_id = $1 AND state = 'recording'",
        )
        .bind(replay_id)
        .bind(duration_ms)
        .bind(recorded_ms)
        .bind(remaining_ms)
        .bind(ESTIMATE_DRIFT_SECONDS)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn queue_and_latest(
        &self,
        at_least: i64,
    ) -> Result<Vec<ReplayRecording>, sqlx::Error> {
        sqlx::query_as(&format!(
            "WITH waiting AS (
                 SELECT {COLUMNS} FROM replay_recordings WHERE state IN ('queued', 'recording')
             ),
             settled AS (
                 SELECT {COLUMNS} FROM replay_recordings
                 WHERE state NOT IN ('queued', 'recording')
                 ORDER BY COALESCE(finished_at, queued_at) DESC
                 LIMIT GREATEST($1 - (SELECT COUNT(*) FROM waiting), 0)
             )
             SELECT * FROM (SELECT * FROM waiting UNION ALL SELECT * FROM settled) listed
             ORDER BY array_position(ARRAY['recording', 'queued'], state),
                      CASE WHEN state = 'queued' THEN played_before END,
                      COALESCE(finished_at, started_at, queued_at) DESC"
        ))
        .bind(at_least)
        .fetch_all(self.pool)
        .await
    }
}

/// Held by every test that adds recordings, as some of them expect the whole queue to be theirs.
#[cfg(test)]
pub(crate) static QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RecorderRepository, ReplayLibrary, ReplayPlayer, ReplaySummary};

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    async fn publish_review_citing(pool: &PgPool, submitter: i64, replays: &[String]) -> i64 {
        let player = Uuid::new_v4().simple().to_string();
        let review: i64 = sqlx::query_scalar(
            "INSERT INTO review (player_uuid, submitter_id, status) VALUES ($1, $2, 'open')
             RETURNING id",
        )
        .bind(player)
        .bind(submitter)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO review_revision (review_id, revision, reason, tag_type, published_at)
             VALUES ($1, 1, 'test', 'closet', NOW())",
        )
        .bind(review)
        .execute(pool)
        .await
        .unwrap();
        for (position, replay) in replays.iter().enumerate() {
            sqlx::query(
                "INSERT INTO review_evidence
                     (review_id, revision, kind, replay_id, added_by, position)
                 VALUES ($1, 1, 'replay', $2, $3, $4)",
            )
            .bind(review)
            .bind(replay)
            .bind(submitter)
            .bind(position as i32)
            .execute(pool)
            .await
            .unwrap();
        }
        review
    }

    #[tokio::test]
    async fn published_review_replays_are_queued_once_up_to_the_submitter_cap() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let submitter = Utc::now().timestamp_micros();
        let mut cited: Vec<String> = (0..3).map(|_| Uuid::new_v4().to_string()).collect();
        cited.push("not-a-replay-id".to_owned());
        let already_recorded = Uuid::parse_str(&cited[0]).unwrap();
        assert!(repo.enqueue(already_recorded, 0).await.unwrap());
        let review = publish_review_citing(&pool, submitter, &cited).await;

        repo.enqueue_from_reviews(3, 2).await.unwrap();
        repo.enqueue_from_reviews(3, 2).await.unwrap();
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM replay_recordings WHERE requested_by = $1")
                .bind(submitter)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 2);

        sqlx::query("DELETE FROM replay_recordings WHERE requested_by = $1 OR replay_id = $2")
            .bind(submitter)
            .bind(already_recorded)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM review WHERE id = $1")
            .bind(review)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_ready_recording_lists_its_players_once_they_are_stored() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let replay = Uuid::new_v4();
        repo.enqueue(replay, 46).await.unwrap();
        repo.mark_ready(replay, None, 1_000, 10).await.unwrap();
        let library = ReplayLibrary::new(&pool);
        assert!(library.unsummarized().await.unwrap().contains(&replay));

        let player = |unidentified| ReplayPlayer {
            uuid: Uuid::new_v4().simple().to_string(),
            unidentified,
            ..ReplayPlayer::default()
        };
        let (real, nick) = (player(false), player(true));
        let summary = ReplaySummary {
            players: vec![real.clone(), real.clone(), nick],
            ..ReplaySummary::default()
        };
        library.store_summary(replay, &summary).await.unwrap();
        assert_eq!(repo.players(replay).await.unwrap(), [real.uuid]);
        assert!(!library.unsummarized().await.unwrap().contains(&replay));
    }

    #[tokio::test]
    async fn missing_and_expired_replays_are_invalid_unless_recorded() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let [
            missing,
            kicked,
            waiting,
            expired,
            recorded,
            recording,
            unknown,
        ] = std::array::from_fn(|_| Uuid::new_v4());
        for replay in [missing, kicked, waiting, expired, recorded, recording] {
            repo.enqueue(replay, 47).await.unwrap();
        }
        sqlx::query(
            "UPDATE replay_recordings SET played_before = NOW() - INTERVAL '5 days'
             WHERE replay_id = ANY($1)",
        )
        .bind([expired, recorded, recording])
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE replay_recordings SET state = 'recording' WHERE replay_id = $1")
            .bind(recording)
            .execute(&pool)
            .await
            .unwrap();
        repo.mark_ready(recorded, None, 1_000, 10).await.unwrap();
        repo.mark_failed(missing, None, REPLAY_NOT_FOUND_DETAIL)
            .await
            .unwrap();
        repo.mark_failed(kicked, None, "Kicked.").await.unwrap();
        let mut invalid = repo
            .invalid_among(&[
                missing, kicked, waiting, expired, recorded, recording, unknown,
            ])
            .await
            .unwrap();
        invalid.sort();
        let mut expected = [missing, expired];
        expected.sort();
        assert_eq!(invalid, expected);
    }

    #[tokio::test]
    async fn a_cited_replay_is_queued_as_old_as_its_first_citation() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let (cited, uncited) = (Uuid::new_v4(), Uuid::new_v4());
        publish_review_citing(&pool, 48, &[cited.to_string()]).await;
        sqlx::query(
            "UPDATE review_evidence SET added_at = NOW() - INTERVAL '3 days'
             WHERE replay_id = $1",
        )
        .bind(cited.to_string())
        .execute(&pool)
        .await
        .unwrap();
        for replay in [cited, uncited] {
            assert!(repo.enqueue_cited(replay, 48).await.unwrap());
            assert!(!repo.enqueue_cited(replay, 48).await.unwrap());
        }
        let age =
            async |replay| Utc::now() - repo.get(replay).await.unwrap().unwrap().played_before;
        assert_eq!(age(cited).await.num_days(), 3);
        assert_eq!(age(uncited).await.num_hours(), 0);
    }

    #[tokio::test]
    async fn only_finished_recordings_count_as_ready() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let (finished, waiting, unknown) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for replay in [finished, waiting] {
            repo.enqueue(replay, 45).await.unwrap();
        }
        repo.mark_ready(finished, None, 1_000, 10).await.unwrap();
        assert_eq!(
            repo.ready_among(&[unknown, waiting, finished])
                .await
                .unwrap(),
            [finished]
        );
    }

    #[tokio::test]
    async fn a_rank_refusal_waits_for_a_higher_ranked_account() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let accounts = RecorderRepository::new(&pool);
        let account = accounts.request_account(42).await.unwrap();
        let replay = Uuid::new_v4();
        sqlx::query("UPDATE replay_recordings SET retry_at = NOW() + INTERVAL '1 day' WHERE state = 'queued'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(repo.enqueue(replay, 42).await.unwrap());
        assert!(!repo.enqueue(replay, 42).await.unwrap());

        let claimed = repo.claim(account.id, "vip").await.unwrap().unwrap();
        assert_eq!((claimed.replay_id, claimed.attempts), (replay, 1));
        assert_eq!(repo.started_recently(account.id, 24).await.unwrap(), 1);
        repo.requeue(replay, claimed.started_at, "rank too low", 0.0, Some("vip"))
            .await
            .unwrap();
        assert_eq!(repo.claim(account.id, "vip").await.unwrap(), None);
        let higher = repo.claim(account.id, "mvp_plus").await.unwrap().unwrap();
        assert_eq!(higher.attempts, 2);

        assert_eq!(repo.requeue_all_recording().await.unwrap(), 1);
        let last = repo.claim(account.id, "mvp_plus").await.unwrap().unwrap();
        repo.mark_ready(replay, last.started_at, 714_000, 1_726_423)
            .await
            .unwrap();
        repo.mark_failed(replay, higher.started_at, "an earlier run giving up")
            .await
            .unwrap();
        let ready = repo.get(replay).await.unwrap().unwrap();
        assert_eq!(
            (ready.state.as_str(), ready.duration_ms),
            ("ready", Some(714_000))
        );

        assert!(!repo.retry_failed(replay).await.unwrap());
        repo.mark_failed(replay, last.started_at, "kicked")
            .await
            .unwrap();
        assert!(repo.retry_failed(replay).await.unwrap());
        let retried = repo.get(replay).await.unwrap().unwrap();
        assert_eq!((retried.state.as_str(), retried.attempts), ("queued", 0));
        let after_retry = repo.claim(account.id, "mvp_plus").await.unwrap().unwrap();
        assert_eq!(after_retry.attempts, claimed.attempts);
        repo.mark_failed(replay, claimed.started_at, "the first run giving up")
            .await
            .unwrap();
        let still = repo.get(replay).await.unwrap().unwrap();
        assert_eq!(still.state, "recording");

        sqlx::query("DELETE FROM replay_recordings WHERE replay_id = $1")
            .bind(replay)
            .execute(&pool)
            .await
            .unwrap();
        accounts.remove_account(account.id).await.unwrap();
    }

    #[tokio::test]
    async fn the_listing_shows_the_whole_queue_and_fills_up_with_the_latest_settled() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let accounts = RecorderRepository::new(&pool);
        let account = accounts.request_account(44).await.unwrap();
        sqlx::query("DELETE FROM replay_recordings")
            .execute(&pool)
            .await
            .unwrap();
        let mut replays = Vec::new();
        for _ in 0..6 {
            let replay = Uuid::new_v4();
            repo.enqueue(replay, 44).await.unwrap();
            replays.push(replay);
        }
        for settled in &replays[..3] {
            repo.mark_ready(*settled, None, 60_000, 1).await.unwrap();
        }
        let recording = repo.claim(account.id, "vip").await.unwrap().unwrap();
        repo.set_progress(recording.replay_id, 60_000, &[0, 5_000], 55_000)
            .await
            .unwrap();

        let listed = repo.queue_and_latest(5).await.unwrap();
        let states: Vec<&str> = listed.iter().map(|listed| listed.state.as_str()).collect();
        assert_eq!(states, ["recording", "queued", "queued", "ready", "ready"]);
        assert_eq!(listed[0].recorded_ms, [0, 5_000]);
        assert_eq!(repo.queue_and_latest(1).await.unwrap().len(), 3);

        sqlx::query("DELETE FROM replay_recordings WHERE requested_by = 44")
            .execute(&pool)
            .await
            .unwrap();
        accounts.remove_account(account.id).await.unwrap();
    }

    #[tokio::test]
    async fn queueing_a_replay_notifies_the_recorder() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
            .await
            .unwrap();
        listener.listen("recorder_work").await.unwrap();
        let repo = ReplayRecordingRepository::new(&pool);
        let replay = Uuid::new_v4();
        repo.enqueue(replay, 44).await.unwrap();
        let heard = tokio::time::timeout(std::time::Duration::from_secs(5), listener.recv());
        assert!(heard.await.unwrap().is_ok());
        repo.requeue(replay, None, "", 30.0, None).await.unwrap();
        let wait = repo.seconds_until_next_retry().await.unwrap().unwrap();
        assert!((25.0..=30.0).contains(&wait));
        repo.mark_failed(replay, None, "").await.unwrap();
    }

    #[tokio::test]
    async fn an_estimate_is_announced_only_when_it_moves() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let replay = Uuid::new_v4();
        repo.enqueue(replay, 44).await.unwrap();
        sqlx::query("UPDATE replay_recordings SET state = 'recording' WHERE replay_id = $1")
            .bind(replay)
            .execute(&pool)
            .await
            .unwrap();
        let mut listener = sqlx::postgres::PgListener::connect_with(&pool)
            .await
            .unwrap();
        listener.listen("replay_recording_changed").await.unwrap();
        let repo = &repo;
        let estimate = |remaining_ms| async move {
            repo.set_progress(replay, 600_000, &[], remaining_ms)
                .await
                .unwrap();
            repo.get(replay).await.unwrap().unwrap().ready_estimate
        };
        let first = estimate(60_000).await;
        assert_eq!(estimate(58_000).await, first);
        assert!(estimate(20_000).await < first);
        repo.mark_failed(replay, None, "").await.unwrap();
        let mut heard = Vec::new();
        for _ in 0..3 {
            let change = tokio::time::timeout(std::time::Duration::from_secs(5), listener.recv());
            heard.push(change.await.unwrap().unwrap().payload().to_owned());
        }
        assert_eq!(heard, vec![replay.to_string(); 3]);
    }

    #[tokio::test]
    async fn a_bot_claims_the_oldest_replay_its_rank_can_still_open() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _whole_queue = QUEUE.lock().await;
        let repo = ReplayRecordingRepository::new(&pool);
        let accounts = RecorderRepository::new(&pool);
        let account = accounts.request_account(43).await.unwrap();
        sqlx::query("UPDATE replay_recordings SET retry_at = NOW() + INTERVAL '1 day' WHERE state = 'queued'")
            .execute(&pool)
            .await
            .unwrap();
        let mut replays = Vec::new();
        for hours_old in [1, 12, 30, 80] {
            let replay = Uuid::new_v4();
            repo.enqueue(replay, 43).await.unwrap();
            sqlx::query(
                "UPDATE replay_recordings SET played_before = NOW() - make_interval(hours => $2)
                 WHERE replay_id = $1",
            )
            .bind(replay)
            .bind(hours_old)
            .execute(&pool)
            .await
            .unwrap();
            replays.push(replay);
        }
        let [fresh, half_day, over_a_day, over_three_days] = replays[..] else {
            unreachable!()
        };

        let claim = async |rank| repo.claim(account.id, rank).await.unwrap();
        assert_eq!(claim("none").await, None);
        assert_eq!(claim("vip").await.unwrap().replay_id, half_day);
        assert_eq!(claim("vip_plus").await.unwrap().replay_id, over_a_day);
        assert_eq!(claim("mvp").await.unwrap().replay_id, fresh);
        assert_eq!(claim("mvp").await, None);
        assert_eq!(claim("mvp_plus").await.unwrap().replay_id, over_three_days);

        sqlx::query("DELETE FROM replay_recordings WHERE requested_by = 43")
            .execute(&pool)
            .await
            .unwrap();
        accounts.remove_account(account.id).await.unwrap();
    }
}
