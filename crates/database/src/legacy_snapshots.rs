//! Moves the old forward-delta `player_snapshots` into `player_current` and the
//! undo-delta `player_history`. Delete this and the `player_history_with_legacy`
//! view with the old table once it is empty.

use crate::cache::{
    CHECKPOINT_EVERY, calculate_undo, deep_merge_mut, pack_undo, pack_whole, read_current,
    split_quests, unpack_undo,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{FromRow, PgConnection, PgPool};

#[derive(FromRow)]
struct OldRow {
    timestamp: DateTime<Utc>,
    source: Option<String>,
    username: Option<String>,
    is_baseline: bool,
    data: Value,
}

#[derive(FromRow)]
struct StoredRow {
    id: i64,
    timestamp: DateTime<Utc>,
    data: Vec<u8>,
    cached_name: bool,
    checkpoint: bool,
}

/// A `player_history` row with the player as it was then. `state` is None
/// when the player has no `player_current`, which leaves only the usernames
/// recorded by linking an account.
struct NewRow {
    id: i64,
    timestamp: DateTime<Utc>,
    undo: Value,
    state: Option<Value>,
    /// Written by `cache_username`: a name, no stats.
    name_only: bool,
    checkpoint: bool,
}

enum Row {
    Legacy(OldRow),
    New(NewRow),
}

impl Row {
    fn timestamp(&self) -> DateTime<Utc> {
        match self {
            Row::Legacy(row) => row.timestamp,
            Row::New(row) => row.timestamp,
        }
    }
}

/// Moves every player out of `player_snapshots`, one transaction per player,
/// and returns how many it moved. Safe to stop and rerun. A player that fails
/// is logged and left for the next run.
pub async fn convert_legacy_snapshots(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut converted = 0;
    let mut after = String::new();
    loop {
        let uuids: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT uuid FROM player_snapshots WHERE uuid > $1 ORDER BY uuid LIMIT 500",
        )
        .bind(&after)
        .fetch_all(pool)
        .await?;
        let Some(last) = uuids.last() else {
            return Ok(converted);
        };
        after = last.clone();
        for uuid in &uuids {
            if convert_one(pool, uuid).await? {
                converted += 1;
            }
        }
        tracing::info!("converted {converted} players");
    }
}

/// Moves those of `uuids` the background run has not reached yet, so a read
/// of them never misses their old history or rows an old replica wrote since.
pub(crate) async fn convert_pending(pool: &PgPool, uuids: &[String]) -> Result<(), sqlx::Error> {
    let pending: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT uuid FROM player_snapshots WHERE uuid = ANY($1)")
            .bind(uuids)
            .fetch_all(pool)
            .await?;
    for uuid in &pending {
        convert_one(pool, uuid).await?;
    }
    Ok(())
}

/// Whether the player moved. One that fails is logged and left for the next run.
async fn convert_one(pool: &PgPool, uuid: &str) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    match convert_player(&mut tx, uuid).await {
        Ok(()) => {
            tx.commit().await?;
            Ok(true)
        }
        Err(e) => {
            tracing::warn!("could not convert the snapshots of {uuid}: {e}");
            Ok(false)
        }
    }
}

/// Merges the player's old rows into their new history by time, so rows an
/// old replica wrote after the switch keep their place, and rewrites the
/// undos and `player_current` to match.
async fn convert_player(conn: &mut PgConnection, uuid: &str) -> Result<(), sqlx::Error> {
    // Row-locks the player against concurrent store_snapshot calls, which upsert the same row.
    sqlx::query(
        "INSERT INTO players (uuid) VALUES ($1)
         ON CONFLICT (uuid) DO UPDATE SET uuid = EXCLUDED.uuid",
    )
    .bind(uuid)
    .execute(&mut *conn)
    .await?;
    // Deletes exactly the rows it converts: a row an old replica writes
    // meanwhile stays for the next run.
    let old_rows: Vec<OldRow> = sqlx::query_as(
        "WITH moved AS (DELETE FROM player_snapshots WHERE uuid = $1 RETURNING *)
         SELECT timestamp, source, username, is_baseline, data FROM moved
         ORDER BY timestamp ASC, id ASC",
    )
    .bind(uuid)
    .fetch_all(&mut *conn)
    .await?;
    if old_rows.is_empty() {
        return Ok(());
    }
    let mut rows: Vec<Row> = new_rows(conn, uuid)
        .await?
        .into_iter()
        .map(Row::New)
        .collect();
    rows.extend(old_rows.into_iter().map(Row::Legacy));
    // Stable, so each history keeps its order. On a tie the new row goes first,
    // since the old rows are inserted after it and so read back after it.
    rows.sort_by_key(|row| (row.timestamp(), matches!(row, Row::Legacy(_))));

    let mut previous: Option<Value> = None;
    let mut legacy_state: Option<Value> = None;
    let mut updated_at = None;
    // Rows the conversion leaves alone keep their checkpoints, which stay
    // true: it only changes the state of name-only rows, which have none.
    let mut since_checkpoint = 0;
    for row in rows {
        let timestamp = row.timestamp();
        let state = match row {
            // Promotions repeat a state already recorded.
            Row::Legacy(row) if row.is_baseline && row.source.as_deref() == Some("promotion") => {
                continue;
            }
            Row::Legacy(row) => {
                let state = if row.is_baseline {
                    Some(row.data)
                } else {
                    // A delta follows the old history's last row, or the
                    // history it was converted into when an earlier run moved it.
                    // Before the first baseline there is no player yet: the old
                    // reads skipped those rows, which only recorded names.
                    let mut state = legacy_state.take().or_else(|| previous.clone());
                    if let Some(state) = &mut state {
                        deep_merge_mut(state, &row.data)?;
                    }
                    state
                };
                since_checkpoint += 1;
                let checkpoint = state
                    .as_ref()
                    .filter(|_| since_checkpoint >= CHECKPOINT_EVERY)
                    .map(pack_whole);
                if checkpoint.is_some() {
                    since_checkpoint = 0;
                }
                sqlx::query(
                    "INSERT INTO player_history (uuid, timestamp, source, username, data, checkpoint)
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(uuid)
                .bind(timestamp)
                .bind(&row.source)
                .bind(&row.username)
                .bind(pack_undo(&undo_between(state.as_ref(), previous.as_ref())))
                .bind(checkpoint)
                .execute(&mut *conn)
                .await?;
                legacy_state = state.clone();
                state
            }
            Row::New(row) => {
                since_checkpoint = if row.checkpoint {
                    0
                } else {
                    since_checkpoint + 1
                };
                // A cached name keeps the player as they were. Walking back
                // would give one cached before the player's first fetch that
                // fetch's stats, since the fetch's undo is empty too.
                let state = if row.name_only {
                    previous.clone().or(row.state)
                } else {
                    row.state.or_else(|| previous.clone())
                };
                let undo = undo_between(state.as_ref(), previous.as_ref());
                if undo != row.undo {
                    sqlx::query("UPDATE player_history SET data = $3 WHERE uuid = $1 AND id = $2")
                        .bind(uuid)
                        .bind(row.id)
                        .bind(pack_undo(&undo))
                        .execute(&mut *conn)
                        .await?;
                }
                state
            }
        };
        previous = state;
        updated_at = Some(timestamp);
    }

    if let Some(latest) = &previous {
        let (rest, quests) = split_quests(latest);
        sqlx::query(
            "INSERT INTO player_current (uuid, updated_at, data, quests)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (uuid) DO UPDATE SET updated_at = EXCLUDED.updated_at,
                 data = EXCLUDED.data, quests = EXCLUDED.quests",
        )
        .bind(uuid)
        .bind(updated_at)
        .bind(rest)
        .bind(quests)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The player's `player_history` rows oldest first, each with the player as
/// of that row, walked back from `player_current`.
// ponytail: holds a full player per row, fine for the rows written between the
// deploy and the conversion; stream them if a player ever has thousands.
async fn new_rows(conn: &mut PgConnection, uuid: &str) -> Result<Vec<NewRow>, sqlx::Error> {
    let mut state = read_current(&mut *conn, uuid).await?;
    let stored: Vec<StoredRow> = sqlx::query_as(
        "SELECT id, timestamp, data, source IS NULL AND username IS NOT NULL AS cached_name,
                checkpoint IS NOT NULL AS checkpoint
         FROM player_history WHERE uuid = $1
         ORDER BY timestamp DESC, id DESC",
    )
    .bind(uuid)
    .fetch_all(&mut *conn)
    .await?;
    let mut rows = Vec::with_capacity(stored.len());
    for row in stored {
        let undo = unpack_undo(&row.data)?;
        let name_only = row.cached_name && undo.as_object().is_some_and(Map::is_empty);
        let row_state = state.clone();
        if let Some(state) = &mut state {
            deep_merge_mut(state, &undo)?;
        }
        rows.push(NewRow {
            id: row.id,
            timestamp: row.timestamp,
            undo,
            state: row_state,
            name_only,
            checkpoint: row.checkpoint,
        });
    }
    rows.reverse();
    Ok(rows)
}

/// What a row stores to step back from `state` to `previous`: nothing for a
/// player's first row, or for one that saw no stats.
fn undo_between(state: Option<&Value>, previous: Option<&Value>) -> Value {
    state
        .zip(previous)
        .and_then(|(state, previous)| calculate_undo(state, previous))
        .unwrap_or_else(|| Value::Object(Map::new()))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;
    use crate::{CacheRepository, SnapshotResult};

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        PgPool::connect(&url).await.ok()
    }

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2020, 1, day, 0, 0, 0).unwrap()
    }

    fn fresh_uuid() -> String {
        format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap())
    }

    async fn write_legacy(
        pool: &PgPool,
        uuid: &str,
        rows: Vec<(DateTime<Utc>, &str, &str, bool, Value)>,
    ) {
        for (at, source, username, is_baseline, data) in rows {
            sqlx::query(
                "INSERT INTO player_snapshots (uuid, timestamp, source, username, is_baseline, data)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(uuid)
            .bind(at)
            .bind(source)
            .bind(username)
            .bind(is_baseline)
            .bind(data)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    /// Converts only this player, so tests seeding other players at the same
    /// time cannot convert theirs halfway.
    async fn convert(pool: &PgPool, uuid: &str) {
        let mut tx = pool.begin().await.unwrap();
        convert_player(&mut tx, uuid).await.unwrap();
        tx.commit().await.unwrap();
    }

    /// Each history time with the player as of it.
    async fn history(pool: &PgPool, uuid: &str) -> (Vec<DateTime<Utc>>, Vec<Value>) {
        let cache = CacheRepository::new(pool);
        let times = cache
            .list_snapshot_timestamps(uuid, None, None)
            .await
            .unwrap();
        let mut states = Vec::new();
        for time in &times {
            states.push(cache.get_snapshot_at(uuid, *time).await.unwrap().unwrap());
        }
        (times, states)
    }

    async fn legacy_left(pool: &PgPool, uuid: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM player_snapshots WHERE uuid = $1")
            .bind(uuid)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn forget(pool: &PgPool, uuid: &str) {
        for statement in [
            "DELETE FROM player_snapshots WHERE uuid = $1",
            "DELETE FROM player_history WHERE uuid = $1",
            "DELETE FROM players WHERE uuid = $1",
        ] {
            sqlx::query(statement)
                .bind(uuid)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn old_history_joins_onto_snapshots_taken_since() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let first = json!({"stats": {"wins": 1}, "karma": 5});
        let second = json!({"stats": {"wins": 2}, "karma": 5});
        let third = json!({"stats": {"wins": 2}});
        write_legacy(
            &pool,
            &uuid,
            vec![
                (day(1), "api", "Old", true, first.clone()),
                (day(2), "api", "Old", false, json!({"stats": {"wins": 2}})),
                (
                    day(2) + chrono::Duration::seconds(1),
                    "promotion",
                    "Old",
                    true,
                    second.clone(),
                ),
                (day(3), "api", "Old", false, json!({"$removed": ["karma"]})),
                (day(4), "api", "Renamed", false, json!({})),
            ],
        )
        .await;
        let cache = CacheRepository::new(&pool);
        let since = json!({"stats": {"wins": 7}});
        cache
            .store_snapshot(&uuid, &since, None, None)
            .await
            .unwrap();

        convert(&pool, &uuid).await;
        convert(&pool, &uuid).await;
        let (times, states) = history(&pool, &uuid).await;
        let name = cache.get_username(&uuid).await.unwrap();
        let left = legacy_left(&pool, &uuid).await;
        forget(&pool, &uuid).await;

        assert_eq!(left, 0);
        assert_eq!(&times[..4], &[day(1), day(2), day(3), day(4)]);
        assert_eq!(states, vec![first, second, third.clone(), third, since]);
        assert_eq!(name.as_deref(), Some("Renamed"));
    }

    #[tokio::test]
    async fn a_player_linked_before_conversion_keeps_their_old_stats() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let stats = json!({"stats": {"wins": 1}});
        write_legacy(
            &pool,
            &uuid,
            vec![(day(1), "api", "Old", true, stats.clone())],
        )
        .await;
        let cache = CacheRepository::new(&pool);
        cache.cache_username(&uuid, "Linked").await.unwrap();

        convert(&pool, &uuid).await;
        let latest = cache.get_latest_snapshot(&uuid).await.unwrap();
        let (times, states) = history(&pool, &uuid).await;
        let name = cache.get_username(&uuid).await.unwrap();
        forget(&pool, &uuid).await;

        assert_eq!(latest.as_ref(), Some(&stats));
        assert_eq!(times[0], day(1));
        assert_eq!(states, vec![stats.clone(), stats]);
        assert_eq!(name.as_deref(), Some("Linked"));
    }

    #[tokio::test]
    async fn names_recorded_before_any_stats_add_no_stats() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let never_fetched = fresh_uuid();
        let named_first = fresh_uuid();
        let stats = json!({"stats": {"wins": 1}});
        write_legacy(
            &pool,
            &never_fetched,
            vec![(day(1), "", "Linked", false, json!({}))],
        )
        .await;
        write_legacy(
            &pool,
            &named_first,
            vec![
                (day(1), "", "Linked", false, json!({})),
                (day(2), "api", "Linked", true, stats.clone()),
            ],
        )
        .await;

        convert(&pool, &never_fetched).await;
        convert(&pool, &named_first).await;
        let cache = CacheRepository::new(&pool);
        let never_fetched_latest = cache.get_latest_snapshot(&never_fetched).await.unwrap();
        let name = cache.get_username(&never_fetched).await.unwrap();
        let (times, states) = history(&pool, &named_first).await;
        forget(&pool, &never_fetched).await;
        forget(&pool, &named_first).await;

        assert_eq!(never_fetched_latest, None);
        assert_eq!(name.as_deref(), Some("Linked"));
        assert_eq!(times, vec![day(1), day(2)]);
        assert_eq!(states, vec![stats.clone(), stats]);
    }

    #[tokio::test]
    async fn a_name_cached_before_conversion_keeps_the_stats_it_was_cached_with() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let old = json!({"stats": {"wins": 1}});
        write_legacy(
            &pool,
            &uuid,
            vec![(day(1), "api", "Old", true, old.clone())],
        )
        .await;
        let cache = CacheRepository::new(&pool);
        cache.cache_username(&uuid, "Linked").await.unwrap();
        let fetched = json!({"stats": {"wins": 5}});
        cache
            .store_snapshot(&uuid, &fetched, Some("api"), None)
            .await
            .unwrap();

        convert(&pool, &uuid).await;
        let (_, states) = history(&pool, &uuid).await;
        forget(&pool, &uuid).await;

        assert_eq!(states, vec![old.clone(), old, fetched]);
    }

    #[tokio::test]
    async fn old_rows_written_after_conversion_join_the_history_at_their_time() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let first = json!({"stats": {"wins": 1}, "karma": 5});
        write_legacy(
            &pool,
            &uuid,
            vec![(day(1), "api", "Old", true, first.clone())],
        )
        .await;
        convert(&pool, &uuid).await;
        let cache = CacheRepository::new(&pool);
        let stored = json!({"stats": {"wins": 5}, "karma": 5});
        cache
            .store_snapshot(&uuid, &stored, None, None)
            .await
            .unwrap();
        // An old replica still serving during the rollout writes on: a delta
        // onto the row the first run moved, then a baseline after the new row.
        let last = json!({"stats": {"wins": 9}});
        write_legacy(
            &pool,
            &uuid,
            vec![
                (day(2), "api", "Old", false, json!({"stats": {"wins": 3}})),
                (
                    Utc::now() + chrono::Duration::hours(1),
                    "api",
                    "Old",
                    true,
                    last.clone(),
                ),
            ],
        )
        .await;

        convert(&pool, &uuid).await;
        let latest = cache.get_latest_snapshot(&uuid).await.unwrap();
        let (times, states) = history(&pool, &uuid).await;
        let left = legacy_left(&pool, &uuid).await;
        forget(&pool, &uuid).await;

        assert_eq!(left, 0);
        assert_eq!(&times[..2], &[day(1), day(2)]);
        assert_eq!(
            states,
            vec![
                first,
                json!({"stats": {"wins": 3}, "karma": 5}),
                stored,
                last.clone()
            ]
        );
        assert_eq!(latest, Some(last));
    }

    #[tokio::test]
    async fn a_long_old_history_gets_checkpoints() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let rows = CHECKPOINT_EVERY + 1;
        sqlx::query(
            "INSERT INTO player_snapshots (uuid, timestamp, source, username, is_baseline, data)
             SELECT $1, $2 + make_interval(mins => n), 'api', 'Old', n = 0,
                    jsonb_build_object('wins', n)
             FROM generate_series(0, $3 - 1) AS n",
        )
        .bind(&uuid)
        .bind(day(1))
        .bind(rows as i32)
        .execute(&pool)
        .await
        .unwrap();

        convert(&pool, &uuid).await;
        let checkpoint: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT timestamp FROM player_history WHERE uuid = $1 AND checkpoint IS NOT NULL",
        )
        .bind(&uuid)
        .fetch_optional(&pool)
        .await
        .unwrap();
        let cache = CacheRepository::new(&pool);
        let first = cache.get_snapshot_at(&uuid, day(1)).await.unwrap();
        let latest = cache.get_latest_snapshot(&uuid).await.unwrap();
        forget(&pool, &uuid).await;

        assert_eq!(
            checkpoint,
            Some(day(1) + chrono::Duration::minutes(CHECKPOINT_EVERY - 1))
        );
        assert_eq!(first, Some(json!({"wins": 0})));
        assert_eq!(latest, Some(json!({"wins": rows - 1})));
    }

    #[tokio::test]
    async fn a_player_not_yet_moved_reads_as_if_moved() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuid();
        let name = format!("u{}", &uuid[uuid.len() - 12..]);
        let stats = json!({"stats": {"wins": 1}});
        write_legacy(
            &pool,
            &uuid,
            vec![(day(1), "api", &name, true, stats.clone())],
        )
        .await;
        let cache = CacheRepository::new(&pool);

        let resolved = cache.resolve_uuid(&name).await.unwrap();
        let username = cache.get_username(&uuid).await.unwrap();
        let latest = cache.get_latest_snapshot(&uuid).await.unwrap();
        let fetched = cache
            .store_snapshot(&uuid, &json!({"stats": {"wins": 2}}), Some("api"), None)
            .await
            .unwrap();
        let left = legacy_left(&pool, &uuid).await;
        forget(&pool, &uuid).await;

        assert_eq!(resolved.as_deref(), Some(uuid.as_str()));
        assert_eq!(username.as_deref(), Some(name.as_str()));
        assert_eq!(latest, Some(stats));
        assert!(matches!(fetched, SnapshotResult::Stored { first: false }));
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn a_player_that_fails_to_convert_does_not_stop_the_rest() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let broken = fresh_uuid();
        let fine = fresh_uuid();
        let stats = json!({"stats": {"wins": 1}});
        for uuid in [&broken, &fine] {
            write_legacy(
                &pool,
                uuid,
                vec![(day(1), "api", "Old", true, stats.clone())],
            )
            .await;
        }
        sqlx::query("INSERT INTO player_history (uuid, data) VALUES ($1, 'not json')")
            .bind(&broken)
            .execute(&pool)
            .await
            .unwrap();

        let converted = convert_legacy_snapshots(&pool).await;
        let broken_left = legacy_left(&pool, &broken).await;
        let fine_left = legacy_left(&pool, &fine).await;
        let latest = CacheRepository::new(&pool)
            .get_latest_snapshot(&fine)
            .await
            .unwrap();
        forget(&pool, &broken).await;
        forget(&pool, &fine).await;

        assert!(converted.is_ok());
        assert_eq!(broken_left, 1);
        assert_eq!(fine_left, 0);
        assert_eq!(latest, Some(stats));
    }
}
