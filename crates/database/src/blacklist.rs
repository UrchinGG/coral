use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

#[derive(Debug, Clone, FromRow)]
pub struct PlayerEvent {
    pub id: i64,
    pub uuid: String,
    pub kind: String,
    pub tag_type: Option<String>,
    pub reason: Option<String>,
    pub hide_username: Option<bool>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reviewed_by: Option<Vec<i64>>,
    pub author: Option<i64>,
    pub displaced_author: Option<i64>,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct LockState {
    pub locked: bool,
    pub reason: Option<String>,
    pub locked_by: Option<i64>,
    pub locked_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub enum AddOutcome {
    Inserted(i64),
    Conflict(PlayerEvent),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, FromRow, serde::Serialize)]
pub struct TagOutcomes {
    pub active: i64,
    pub expired: i64,
    pub removed: i64,
    pub replaced: i64,
}

impl TagOutcomes {
    pub fn total(&self) -> i64 {
        self.active + self.expired + self.removed + self.replaced
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagState {
    Active,
    Expired,
    Removed,
    Replaced,
}

impl TagState {
    fn from_column(state: &str) -> Self {
        match state {
            "expired" => Self::Expired,
            "removed" => Self::Removed,
            "replaced" => Self::Replaced,
            _ => Self::Active,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Expired => "Expired",
            Self::Removed => "Removed",
            Self::Replaced => "Replaced",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthoredTag {
    pub id: i64,
    pub uuid: String,
    pub tag_type: String,
    pub reason: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
    pub ts: DateTime<Utc>,
    pub state: TagState,
}

#[derive(FromRow)]
struct AuthoredTagRow {
    id: i64,
    uuid: String,
    tag_type: String,
    reason: Option<String>,
    expires_at: Option<DateTime<Utc>>,
    ts: DateTime<Utc>,
    state: String,
}

impl From<AuthoredTagRow> for AuthoredTag {
    fn from(row: AuthoredTagRow) -> Self {
        Self {
            id: row.id,
            uuid: row.uuid,
            tag_type: row.tag_type,
            reason: row.reason,
            expires_at: row.expires_at,
            ts: row.ts,
            state: TagState::from_column(&row.state),
        }
    }
}

const AUTHORED_TAGS: &str = "SELECT e.id, e.uuid, e.tag_type, e.reason, e.expires_at, e.ts,
        CASE
            WHEN e.expires_at <= COALESCE(later.ts, NOW()) THEN 'expired'
            WHEN later.id IS NULL THEN 'active'
            WHEN later.kind = 'tag_set' OR EXISTS (
                SELECT 1 FROM player_events paired
                WHERE paired.uuid = e.uuid AND paired.kind = 'tag_set'
                  AND paired.ts = later.ts AND paired.id > later.id) THEN 'replaced'
            ELSE 'removed'
        END AS state
    FROM player_events e
    LEFT JOIN LATERAL (
        SELECT l.id, l.kind, l.ts FROM player_events l
        WHERE l.uuid = e.uuid AND l.tag_type = e.tag_type
          AND l.kind IN ('tag_set', 'tag_clear') AND (l.ts, l.id) > (e.ts, e.id)
        ORDER BY l.ts, l.id LIMIT 1
    ) later ON true
    WHERE e.author = $1 AND e.kind = 'tag_set' AND e.tag_type IS NOT NULL
      AND NOT EXISTS (
          SELECT 1 FROM player_events edit
          WHERE later.kind = 'tag_clear' AND edit.uuid = e.uuid AND edit.kind = 'tag_set'
            AND edit.ts = later.ts AND edit.id > later.id
            AND edit.author = e.author AND edit.displaced_author IS NULL)";

#[derive(Debug)]
pub enum OverwriteOutcome {
    Inserted { old: PlayerEvent, new: PlayerEvent },
    OldNotActive,
    Conflict(PlayerEvent),
}

const COLS: &str = "id, uuid, kind, tag_type, reason, hide_username, expires_at, reviewed_by, author, displaced_author, ts";

pub(crate) const UNBOUNDED: &str = "'infinity'::timestamptz";

pub(crate) const COUNTS_AS_NEW_TAG: &str = "(e.displaced_author IS NOT NULL OR NOT EXISTS (
    SELECT 1 FROM player_events c
    WHERE c.uuid = e.uuid AND c.kind = 'tag_clear' AND c.ts = e.ts AND c.id < e.id))";

pub(crate) fn tag_ends_sql(authors: &str, since: &str, until: &str) -> String {
    format!(
        "WITH RECURSIVE sets AS (
             SELECT e.id, e.author, e.tag_type, e.ts, e.expires_at,
                    NOT {COUNTS_AS_NEW_TAG} AS reset,
                    later.kind AS later_kind, later.ts AS later_ts,
                    (SELECT y.id FROM player_events y
                     WHERE later.kind = 'tag_clear' AND y.uuid = e.uuid AND y.kind = 'tag_set'
                       AND y.ts = later.ts AND y.id > later.id
                       AND y.author = e.author AND y.displaced_author IS NULL
                     ORDER BY y.id LIMIT 1) AS next_id,
                    EXISTS (SELECT 1 FROM player_events p
                            WHERE later.kind = 'tag_clear' AND p.uuid = e.uuid AND p.kind = 'tag_set'
                              AND p.ts = later.ts AND p.id > later.id) AS paired
             FROM player_events e
             LEFT JOIN LATERAL (
                 SELECT l.id, l.kind, l.ts FROM player_events l
                 WHERE l.uuid = e.uuid AND l.tag_type = e.tag_type
                   AND l.kind IN ('tag_set', 'tag_clear') AND (l.ts, l.id) > (e.ts, e.id)
                 ORDER BY l.ts, l.id LIMIT 1
             ) later ON true
             WHERE {authors} AND e.kind = 'tag_set' AND e.ts >= {since}
         ),
         chains AS (
             SELECT ts AS start_ts, id AS cur_id FROM sets WHERE NOT reset AND ts < {until}
             UNION ALL
             SELECT c.start_ts, s.next_id FROM chains c JOIN sets s ON s.id = c.cur_id
             WHERE s.next_id IS NOT NULL
         ),
         ends AS (
             SELECT s.author, s.tag_type, CASE
                 WHEN s.expires_at <= COALESCE(s.later_ts, NOW()) THEN 'expired'
                 WHEN s.later_kind IS NULL THEN 'active'
                 WHEN s.later_kind = 'tag_set' OR s.paired THEN 'replaced'
                 ELSE 'removed'
             END AS state
             FROM chains c JOIN sets s ON s.id = c.cur_id
             WHERE s.next_id IS NULL
         )"
    )
}

pub struct BlacklistRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> BlacklistRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn add_event(
        &self,
        uuid: &str,
        tag_type: &str,
        reason: &str,
        hide_username: bool,
        expires_at: Option<DateTime<Utc>>,
        reviewed_by: Option<&[i64]>,
        author: Option<i64>,
        blocking_types: &[String],
    ) -> Result<AddOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        acquire_lock(&mut tx, uuid).await?;

        if !blocking_types.is_empty()
            && let Some(conflict) = active_conflict(&mut tx, uuid, blocking_types).await?
        {
            return Ok(AddOutcome::Conflict(conflict));
        }

        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO player_events
                (uuid, kind, tag_type, reason, hide_username, expires_at, reviewed_by, author)
             VALUES ($1, 'tag_set', $2, $3, $4, $5, $6, $7)
             RETURNING id",
        )
        .bind(uuid)
        .bind(tag_type)
        .bind(reason)
        .bind(hide_username)
        .bind(expires_at)
        .bind(reviewed_by)
        .bind(author)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(AddOutcome::Inserted(id))
    }

    pub async fn remove_event(
        &self,
        uuid: &str,
        tag_type: &str,
        author: Option<i64>,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        acquire_lock(&mut tx, uuid).await?;

        if latest_active(&mut tx, uuid, tag_type).await?.is_none() {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, tag_type, author)
             VALUES ($1, 'tag_clear', $2, $3)",
        )
        .bind(uuid)
        .bind(tag_type)
        .bind(author)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn overwrite_event(
        &self,
        uuid: &str,
        old_tag_type: &str,
        new_tag_type: &str,
        new_reason: &str,
        hide_username: bool,
        expires_at: Option<DateTime<Utc>>,
        reviewed_by: Option<&[i64]>,
        author: Option<i64>,
        tag_author: Option<i64>,
        ts_override: Option<DateTime<Utc>>,
        blocking_types: &[String],
        expected_old_id: Option<i64>,
    ) -> Result<OverwriteOutcome, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        acquire_lock(&mut tx, uuid).await?;

        let Some(old) = latest_active(&mut tx, uuid, old_tag_type).await? else {
            return Ok(OverwriteOutcome::OldNotActive);
        };
        if let Some(expected) = expected_old_id
            && old.id != expected
        {
            return Ok(OverwriteOutcome::OldNotActive);
        }
        if !blocking_types.is_empty()
            && let Some(conflict) = active_conflict(&mut tx, uuid, blocking_types).await?
        {
            return Ok(OverwriteOutcome::Conflict(conflict));
        }

        // both rows share this ts so the `ts DESC, id DESC` ordering used to find
        // the active tag resolves to the new tag_set, not the clear
        let (_remove_id, ts): (i64, DateTime<Utc>) = sqlx::query_as(
            "INSERT INTO player_events (uuid, kind, tag_type, author, ts)
             VALUES ($1, 'tag_clear', $2, $3, COALESCE($4::timestamptz, NOW()))
             RETURNING id, ts",
        )
        .bind(uuid)
        .bind(old_tag_type)
        .bind(author)
        .bind(ts_override)
        .fetch_one(&mut *tx)
        .await?;
        let new: PlayerEvent = sqlx::query_as(&format!(
            "INSERT INTO player_events
                (uuid, kind, tag_type, reason, hide_username, expires_at, reviewed_by, author, displaced_author, ts)
             VALUES ($1, 'tag_set', $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING {COLS}",
        ))
        .bind(uuid)
        .bind(new_tag_type)
        .bind(new_reason)
        .bind(hide_username)
        .bind(expires_at)
        .bind(reviewed_by)
        .bind(tag_author)
        .bind(old.author.filter(|displaced| Some(*displaced) != tag_author))
        .bind(ts)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(OverwriteOutcome::Inserted { old, new })
    }

    pub async fn set_hide_username(
        &self,
        event_id: i64,
        hide_username: bool,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "UPDATE player_events SET hide_username = $2
             WHERE id = $1 AND kind = 'tag_set'",
        )
        .bind(event_id)
        .bind(hide_username)
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn lock_event(
        &self,
        uuid: &str,
        reason: Option<&str>,
        author: i64,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        acquire_lock(&mut tx, uuid).await?;

        let was_locked = is_locked(&mut tx, uuid).await?;
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, reason, author, expires_at)
             VALUES ($1, 'lock', $2, $3, $4)",
        )
        .bind(uuid)
        .bind(reason)
        .bind(author)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(!was_locked)
    }

    pub async fn unlock_event(&self, uuid: &str, author: i64) -> Result<bool, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        acquire_lock(&mut tx, uuid).await?;

        if !is_locked(&mut tx, uuid).await? {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, author)
             VALUES ($1, 'unlock', $2)",
        )
        .bind(uuid)
        .bind(author)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    pub async fn get_lock_state(&self, uuid: &str) -> Result<LockState, sqlx::Error> {
        type LockRow = (
            String,
            Option<String>,
            Option<i64>,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
        );
        let latest: Option<LockRow> = sqlx::query_as(
            "SELECT kind, reason, author, ts, expires_at FROM player_events
             WHERE uuid = $1 AND kind IN ('lock', 'unlock')
             ORDER BY ts DESC, id DESC LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(self.pool)
        .await?;
        Ok(match latest {
            Some((kind, reason, author, ts, expires_at))
                if kind == "lock" && expires_at.is_none_or(|exp| exp > Utc::now()) =>
            {
                LockState {
                    locked: true,
                    reason,
                    locked_by: author,
                    locked_at: Some(ts),
                    expires_at,
                }
            }
            _ => LockState::default(),
        })
    }

    pub async fn get_active_tags(&self, uuid: &str) -> Result<Vec<PlayerEvent>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLS} FROM (
                 SELECT DISTINCT ON (tag_type) {COLS}
                 FROM player_events
                 WHERE uuid = $1 AND kind IN ('tag_set', 'tag_clear')
                 ORDER BY tag_type, ts DESC, id DESC
             ) latest
             WHERE kind = 'tag_set'
               AND (expires_at IS NULL OR expires_at > NOW())
             ORDER BY ts DESC, id DESC",
        ))
        .bind(uuid)
        .fetch_all(self.pool)
        .await
    }

    pub async fn get_active_tag(
        &self,
        uuid: &str,
        tag_type: &str,
    ) -> Result<Option<PlayerEvent>, sqlx::Error> {
        let latest = self.latest_tag_event(uuid, tag_type).await?;
        Ok(latest.filter(|e| {
            e.kind == "tag_set" && e.expires_at.map(|exp| exp > Utc::now()).unwrap_or(true)
        }))
    }

    /// The newest set or clear of this tag type, whether or not it has expired.
    pub async fn latest_tag_event(
        &self,
        uuid: &str,
        tag_type: &str,
    ) -> Result<Option<PlayerEvent>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLS} FROM player_events
             WHERE uuid = $1 AND tag_type = $2 AND kind IN ('tag_set', 'tag_clear')
             ORDER BY ts DESC, id DESC LIMIT 1",
        ))
        .bind(uuid)
        .bind(tag_type)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn get_tag_history(&self, uuid: &str) -> Result<Vec<PlayerEvent>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLS} FROM player_events
             WHERE uuid = $1
             ORDER BY ts ASC",
        ))
        .bind(uuid)
        .fetch_all(self.pool)
        .await
    }

    pub async fn get_event_by_id(&self, id: i64) -> Result<Option<PlayerEvent>, sqlx::Error> {
        sqlx::query_as(&format!("SELECT {COLS} FROM player_events WHERE id = $1",))
            .bind(id)
            .fetch_optional(self.pool)
            .await
    }

    pub async fn get_active_expiring_tags(&self) -> Result<Vec<PlayerEvent>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {COLS} FROM (
                 SELECT DISTINCT ON (uuid, tag_type) {COLS}
                 FROM player_events
                 WHERE kind IN ('tag_set', 'tag_clear')
                 ORDER BY uuid, tag_type, ts DESC, id DESC
             ) latest
             WHERE kind = 'tag_set'
               AND expires_at > NOW()",
        ))
        .fetch_all(self.pool)
        .await
    }

    pub async fn count_active_tags(&self) -> Result<i64, sqlx::Error> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM (
                 SELECT DISTINCT ON (uuid, tag_type) kind, expires_at
                 FROM player_events
                 WHERE kind IN ('tag_set', 'tag_clear')
                 ORDER BY uuid, tag_type, ts DESC, id DESC
             ) latest
             WHERE kind = 'tag_set'
               AND (expires_at IS NULL OR expires_at > NOW())",
        )
        .fetch_one(self.pool)
        .await?;
        Ok(count)
    }

    pub async fn count_active_tags_by_type(&self) -> Result<Vec<(String, i64)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT tag_type, COUNT(*) as count FROM (
                 SELECT DISTINCT ON (uuid, tag_type) tag_type, kind, expires_at
                 FROM player_events
                 WHERE kind IN ('tag_set', 'tag_clear')
                 ORDER BY uuid, tag_type, ts DESC, id DESC
             ) latest
             WHERE kind = 'tag_set'
               AND (expires_at IS NULL OR expires_at > NOW())
             GROUP BY tag_type ORDER BY count DESC",
        )
        .fetch_all(self.pool)
        .await
    }

    pub async fn count_players(&self) -> Result<i64, sqlx::Error> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(DISTINCT uuid) FROM player_events")
            .fetch_one(self.pool)
            .await?;
        Ok(count)
    }

    pub async fn tag_outcomes(
        &self,
        author: i64,
        since: Option<DateTime<Utc>>,
    ) -> Result<TagOutcomes, sqlx::Error> {
        sqlx::query_as(&format!(
            "{}
             SELECT COUNT(*) FILTER (WHERE state = 'active') AS active,
                    COUNT(*) FILTER (WHERE state = 'expired') AS expired,
                    COUNT(*) FILTER (WHERE state = 'removed') AS removed,
                    COUNT(*) FILTER (WHERE state = 'replaced') AS replaced
             FROM ends",
            tag_ends_sql("e.author = $1", "$2", UNBOUNDED),
        ))
        .bind(author)
        .bind(since.unwrap_or(DateTime::UNIX_EPOCH))
        .fetch_one(self.pool)
        .await
    }

    pub async fn authored_tags(
        &self,
        author: i64,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<AuthoredTag>, sqlx::Error> {
        let rows: Vec<AuthoredTagRow> = sqlx::query_as(&format!(
            "{AUTHORED_TAGS} ORDER BY e.ts DESC, e.id DESC LIMIT $2 OFFSET $3"
        ))
        .bind(author)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().map(AuthoredTag::from).collect())
    }

    pub async fn authored_tag_counts(&self, author: i64) -> Result<TagOutcomes, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT COUNT(*) FILTER (WHERE state = 'active') AS active,
                    COUNT(*) FILTER (WHERE state = 'expired') AS expired,
                    COUNT(*) FILTER (WHERE state = 'removed') AS removed,
                    COUNT(*) FILTER (WHERE state = 'replaced') AS replaced
             FROM ({AUTHORED_TAGS}) authored"
        ))
        .bind(author)
        .fetch_one(self.pool)
        .await
    }

    pub async fn get_players_batch(
        &self,
        uuids: &[String],
    ) -> Result<Vec<(String, Vec<PlayerEvent>)>, sqlx::Error> {
        let tags: Vec<PlayerEvent> = sqlx::query_as(&format!(
            "SELECT {COLS} FROM (
                 SELECT DISTINCT ON (uuid, tag_type) {COLS}
                 FROM player_events
                 WHERE uuid = ANY($1) AND kind IN ('tag_set', 'tag_clear')
                 ORDER BY uuid, tag_type, ts DESC, id DESC
             ) latest
             WHERE kind = 'tag_set'
               AND (expires_at IS NULL OR expires_at > NOW())
             ORDER BY uuid, ts DESC, id DESC",
        ))
        .bind(uuids)
        .fetch_all(self.pool)
        .await?;

        Ok(uuids
            .iter()
            .map(|uuid| {
                let player_tags = tags.iter().filter(|t| &t.uuid == uuid).cloned().collect();
                (uuid.clone(), player_tags)
            })
            .collect())
    }
}

async fn acquire_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    uuid: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(uuid)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn latest_active(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    uuid: &str,
    tag_type: &str,
) -> Result<Option<PlayerEvent>, sqlx::Error> {
    let latest: Option<PlayerEvent> = sqlx::query_as(&format!(
        "SELECT {COLS} FROM player_events
         WHERE uuid = $1 AND tag_type = $2 AND kind IN ('tag_set', 'tag_clear')
         ORDER BY ts DESC, id DESC LIMIT 1",
    ))
    .bind(uuid)
    .bind(tag_type)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(latest.filter(|e| {
        e.kind == "tag_set" && e.expires_at.map(|exp| exp > Utc::now()).unwrap_or(true)
    }))
}

async fn active_conflict(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    uuid: &str,
    types: &[String],
) -> Result<Option<PlayerEvent>, sqlx::Error> {
    sqlx::query_as(&format!(
        "SELECT {COLS} FROM (
             SELECT DISTINCT ON (tag_type) {COLS}
             FROM player_events
             WHERE uuid = $1 AND tag_type = ANY($2) AND kind IN ('tag_set', 'tag_clear')
             ORDER BY tag_type, ts DESC, id DESC
         ) latest
         WHERE kind = 'tag_set'
           AND (expires_at IS NULL OR expires_at > NOW())
         LIMIT 1",
    ))
    .bind(uuid)
    .bind(types)
    .fetch_optional(&mut **tx)
    .await
}

async fn is_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    uuid: &str,
) -> Result<bool, sqlx::Error> {
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT kind = 'lock' AND (expires_at IS NULL OR expires_at > NOW())
         FROM player_events
         WHERE uuid = $1 AND kind IN ('lock', 'unlock')
         ORDER BY ts DESC, id DESC LIMIT 1",
    )
    .bind(uuid)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some_and(|(locked,)| locked))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    async fn overwrite_authored_by(tag_author: i64, original: i64) -> Option<PlayerEvent> {
        let pool = test_pool().await?;
        let repo = BlacklistRepository::new(&pool);
        let uuid = format!("ow{:030x}", Utc::now().timestamp_nanos_opt().unwrap());
        repo.add_event(
            &uuid,
            "closet_cheater",
            "r",
            false,
            None,
            None,
            Some(original),
            &[],
        )
        .await
        .unwrap();
        let OverwriteOutcome::Inserted { new, .. } = repo
            .overwrite_event(
                &uuid,
                "closet_cheater",
                "confirmed_cheater",
                "r",
                false,
                None,
                None,
                Some(999),
                Some(tag_author),
                None,
                &[],
                None,
            )
            .await
            .unwrap()
        else {
            panic!("overwrite did not insert");
        };
        Some(new)
    }

    #[tokio::test]
    async fn expiring_tags_leave_out_tags_already_expired() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = BlacklistRepository::new(&pool);
        let stamp = Utc::now().timestamp_nanos_opt().unwrap();
        let (expired, pending) = (format!("ex{stamp:030x}"), format!("ep{stamp:030x}"));
        for (uuid, expires_at) in [
            (&expired, Utc::now() - chrono::Duration::days(1)),
            (&pending, Utc::now() + chrono::Duration::days(1)),
        ] {
            repo.add_event(
                uuid,
                "sniper",
                "r",
                false,
                Some(expires_at),
                None,
                None,
                &[],
            )
            .await
            .unwrap();
        }

        let tags = repo.get_active_expiring_tags().await.unwrap();
        assert!(!tags.iter().any(|tag| tag.uuid == expired));
        assert!(tags.iter().any(|tag| tag.uuid == pending));
    }

    #[tokio::test]
    async fn keeping_the_author_records_no_displacement() {
        let Some(new) = overwrite_authored_by(111, 111).await else {
            return;
        };
        assert_eq!((new.author, new.displaced_author), (Some(111), None));
    }

    fn fresh_author() -> i64 {
        -(Utc::now().timestamp_nanos_opt().unwrap() % 1_000_000_000_000)
    }

    async fn active_tags_after_overwrite(by_original: bool) -> Option<(i64, i64)> {
        let pool = test_pool().await?;
        let repo = BlacklistRepository::new(&pool);
        let original = fresh_author();
        let other = original - 1;
        let uuid = format!("tc{:030x}", Utc::now().timestamp_nanos_opt().unwrap());
        repo.add_event(&uuid, "sniper", "r", false, None, None, Some(original), &[])
            .await
            .unwrap();
        let tag_author = if by_original { original } else { other };
        repo.overwrite_event(
            &uuid,
            "sniper",
            "replays_needed",
            "r",
            false,
            None,
            None,
            None,
            Some(tag_author),
            None,
            &[],
            None,
        )
        .await
        .unwrap();
        Some((
            repo.tag_outcomes(original, None).await.unwrap().active,
            repo.tag_outcomes(other, None).await.unwrap().active,
        ))
    }

    #[tokio::test]
    async fn replacing_a_tag_under_its_author_keeps_it_theirs() {
        let Some(counts) = active_tags_after_overwrite(true).await else {
            return;
        };
        assert_eq!(counts, (1, 0));
    }

    #[tokio::test]
    async fn taking_over_a_tag_moves_it_to_the_new_author() {
        let Some(counts) = active_tags_after_overwrite(false).await else {
            return;
        };
        assert_eq!(counts, (0, 1));
    }

    #[tokio::test]
    async fn outcomes_follow_each_tag_to_its_final_state() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = BlacklistRepository::new(&pool);
        let author = fresh_author();
        let player = |n: u8| {
            format!(
                "to{n}{:029x}",
                Utc::now().timestamp_nanos_opt().unwrap() % (1 << 60)
            )
        };
        let (edited, taken, removed) = (player(1), player(2), player(3));
        for uuid in [&edited, &taken, &removed] {
            repo.add_event(uuid, "sniper", "r", false, None, None, Some(author), &[])
                .await
                .unwrap();
        }
        for (uuid, new_author) in [(&edited, author), (&taken, author - 1)] {
            repo.overwrite_event(
                uuid,
                "sniper",
                "replays_needed",
                "r",
                false,
                None,
                None,
                None,
                Some(new_author),
                None,
                &[],
                None,
            )
            .await
            .unwrap();
        }
        repo.remove_event(&removed, "sniper", Some(author))
            .await
            .unwrap();

        assert_eq!(
            repo.tag_outcomes(author, None).await.unwrap(),
            TagOutcomes {
                active: 1,
                expired: 0,
                removed: 1,
                replaced: 1,
            }
        );
        assert_eq!(
            repo.tag_outcomes(author, Some(Utc::now() + chrono::Duration::days(1)))
                .await
                .unwrap(),
            TagOutcomes::default()
        );
    }

    #[tokio::test]
    async fn authored_tags_fold_edits_into_one_tag_with_its_end_state() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = BlacklistRepository::new(&pool);
        let author = fresh_author();
        let player = |n: u8| {
            format!(
                "at{n}{:029x}",
                Utc::now().timestamp_nanos_opt().unwrap() % (1 << 60)
            )
        };
        let (kept, edited, taken, removed) = (player(1), player(2), player(3), player(4));
        for uuid in [&kept, &edited, &taken, &removed] {
            repo.add_event(uuid, "sniper", "r", false, None, None, Some(author), &[])
                .await
                .unwrap();
        }
        for (uuid, new_author) in [(&edited, author), (&taken, author - 1)] {
            repo.overwrite_event(
                uuid,
                "sniper",
                "replays_needed",
                "r",
                false,
                None,
                None,
                None,
                Some(new_author),
                None,
                &[],
                None,
            )
            .await
            .unwrap();
        }
        repo.remove_event(&removed, "sniper", Some(author))
            .await
            .unwrap();

        let tags = repo.authored_tags(author, 10, 0).await.unwrap();
        let state = |uuid: &str, tag_type: &str| {
            tags.iter()
                .find(|tag| tag.uuid == uuid && tag.tag_type == tag_type)
                .map(|tag| tag.state)
        };
        assert_eq!(tags.len(), 4);
        assert_eq!(state(&kept, "sniper"), Some(TagState::Active));
        assert_eq!(state(&edited, "sniper"), None);
        assert_eq!(state(&edited, "replays_needed"), Some(TagState::Active));
        assert_eq!(state(&taken, "sniper"), Some(TagState::Replaced));
        assert_eq!(state(&removed, "sniper"), Some(TagState::Removed));
        assert!(tags.windows(2).all(|pair| pair[0].ts >= pair[1].ts));
        let counts = repo.authored_tag_counts(author).await.unwrap();
        assert_eq!(
            counts,
            TagOutcomes {
                active: 2,
                expired: 0,
                removed: 1,
                replaced: 1,
            }
        );
        assert_eq!(counts, repo.tag_outcomes(author, None).await.unwrap());
        assert_eq!(repo.authored_tags(author, 10, 4).await.unwrap().len(), 0);
    }

    #[tokio::test]
    async fn taking_over_records_the_displaced_author() {
        let Some(new) = overwrite_authored_by(999, 111).await else {
            return;
        };
        assert_eq!((new.author, new.displaced_author), (Some(999), Some(111)));
    }
}
