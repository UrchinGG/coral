//! Moves the old forward-delta `player_snapshots` into `player_current` and the
//! undo-delta `player_history`. Delete this with the old table once it is empty.

use crate::cache::{
    calculate_undo, deep_merge_mut, pack_undo, read_current, split_quests, unpack_undo,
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

struct Observation {
    timestamp: DateTime<Utc>,
    source: Option<String>,
    username: Option<String>,
    undo: Value,
}

/// Moves every player out of `player_snapshots`, one transaction per player,
/// and returns how many it moved. Safe to stop and rerun.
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
            let mut tx = pool.begin().await?;
            convert_player(&mut tx, uuid).await?;
            tx.commit().await?;
            converted += 1;
        }
        tracing::info!("converted {converted} players");
    }
}

async fn convert_player(conn: &mut PgConnection, uuid: &str) -> Result<(), sqlx::Error> {
    // Row-locks the player against concurrent store_snapshot calls, which upsert the same row.
    sqlx::query(
        "INSERT INTO players (uuid) VALUES ($1)
         ON CONFLICT (uuid) DO UPDATE SET uuid = EXCLUDED.uuid",
    )
    .bind(uuid)
    .execute(&mut *conn)
    .await?;
    let first_new: Option<(DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT timestamp, id FROM player_history WHERE uuid = $1
         ORDER BY timestamp ASC, id ASC LIMIT 1",
    )
    .bind(uuid)
    .fetch_optional(&mut *conn)
    .await?;
    let rows: Vec<OldRow> = sqlx::query_as(
        "SELECT timestamp, source, username, is_baseline, data FROM player_snapshots
         WHERE uuid = $1 AND ($2::timestamptz IS NULL OR timestamp < $2)
         ORDER BY timestamp ASC, id ASC",
    )
    .bind(uuid)
    .bind(first_new.map(|(timestamp, _)| timestamp))
    .fetch_all(&mut *conn)
    .await?;

    if let Some((last_seen, observations)) = replay(rows) {
        match first_new {
            Some((first_new, id)) => {
                let first_state = state_at(conn, uuid, first_new, id).await?;
                let joined = calculate_undo(&first_state, &last_seen)
                    .unwrap_or_else(|| Value::Object(Map::new()));
                sqlx::query("UPDATE player_history SET data = $3 WHERE uuid = $1 AND id = $2")
                    .bind(uuid)
                    .bind(id)
                    .bind(pack_undo(&joined))
                    .execute(&mut *conn)
                    .await?;
            }
            None => {
                let (rest, quests) = split_quests(&last_seen);
                sqlx::query(
                    "INSERT INTO player_current (uuid, updated_at, data, quests)
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(uuid)
                .bind(observations.last().map(|o| o.timestamp))
                .bind(rest)
                .bind(quests)
                .execute(&mut *conn)
                .await?;
            }
        }
        for o in &observations {
            sqlx::query(
                "INSERT INTO player_history (uuid, timestamp, source, username, data)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(uuid)
            .bind(o.timestamp)
            .bind(&o.source)
            .bind(&o.username)
            .bind(pack_undo(&o.undo))
            .execute(&mut *conn)
            .await?;
        }
    }
    sqlx::query("DELETE FROM player_snapshots WHERE uuid = $1")
        .bind(uuid)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The player as of the new-format row (`timestamp`, `id`).
async fn state_at(
    conn: &mut PgConnection,
    uuid: &str,
    timestamp: DateTime<Utc>,
    id: i64,
) -> Result<Value, sqlx::Error> {
    let mut state = read_current(&mut *conn, uuid)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let undos: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT data FROM player_history WHERE uuid = $1 AND (timestamp, id) > ($2, $3)
         ORDER BY timestamp DESC, id DESC",
    )
    .bind(uuid)
    .bind(timestamp)
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    for undo in &undos {
        deep_merge_mut(&mut state, &unpack_undo(undo)?);
    }
    Ok(state)
}

/// Replays forward-delta rows oldest first into undo observations, returning
/// the last state seen. Promotions repeat a state already recorded, so they go.
fn replay(rows: Vec<OldRow>) -> Option<(Value, Vec<Observation>)> {
    let mut state: Option<Value> = None;
    let mut observations = Vec::new();
    for row in rows {
        if row.is_baseline && row.source.as_deref() == Some("promotion") {
            continue;
        }
        let next = if row.is_baseline {
            row.data
        } else {
            let mut next = state.clone().unwrap_or_else(|| Value::Object(Map::new()));
            deep_merge_mut(&mut next, &row.data);
            next
        };
        let undo = state
            .as_ref()
            .and_then(|previous| calculate_undo(&next, previous))
            .unwrap_or_else(|| Value::Object(Map::new()));
        observations.push(Observation {
            timestamp: row.timestamp,
            source: row.source,
            username: row.username,
            undo,
        });
        state = Some(next);
    }
    state.map(|state| (state, observations))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::json;

    use super::*;
    use crate::CacheRepository;

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        PgPool::connect(&url).await.ok()
    }

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2020, 1, day, 0, 0, 0).unwrap()
    }

    #[tokio::test]
    async fn old_history_joins_onto_snapshots_taken_since() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let first = json!({"stats": {"wins": 1}, "karma": 5});
        let second = json!({"stats": {"wins": 2}, "karma": 5});
        let third = json!({"stats": {"wins": 2}});
        for (at, source, username, is_baseline, data) in [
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
        ] {
            sqlx::query(
                "INSERT INTO player_snapshots (uuid, timestamp, source, username, is_baseline, data)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&uuid)
            .bind(at)
            .bind(source)
            .bind(username)
            .bind(is_baseline)
            .bind(data)
            .execute(&pool)
            .await
            .unwrap();
        }
        let cache = CacheRepository::new(&pool);
        let since = json!({"stats": {"wins": 7}});
        cache
            .store_snapshot(&uuid, &since, None, None)
            .await
            .unwrap();

        convert_legacy_snapshots(&pool).await.unwrap();
        let again = convert_legacy_snapshots(&pool).await.unwrap();
        let times = cache
            .list_snapshot_timestamps(&uuid, None, None)
            .await
            .unwrap();
        let mut states = Vec::new();
        for time in &times {
            states.push(cache.get_snapshot_at(&uuid, *time).await.unwrap().unwrap());
        }
        let name = cache.get_username(&uuid).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM player_snapshots WHERE uuid = $1")
            .bind(&uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM player_history WHERE uuid = $1")
            .bind(&uuid)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM players WHERE uuid = $1")
            .bind(&uuid)
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(again, 0);
        assert_eq!(left, 0);
        assert_eq!(&times[..4], &[day(1), day(2), day(3), day(4)]);
        assert_eq!(states, vec![first, second, third.clone(), third, since]);
        assert_eq!(name.as_deref(), Some("Renamed"));
    }
}
