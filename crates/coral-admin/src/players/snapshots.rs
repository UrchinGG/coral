use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Months, NaiveDate, NaiveTime, Utc};
use database::{CacheRepository, Database, calculate_delta, deep_merge_mut};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;

use crate::error::{AdminError, Context};
use crate::serde_ts;

pub const SNAPSHOT_PAGE_ROWS: i64 = 200;

const CURSOR_BYTES: usize = 16;
const MICROS_BYTES: usize = 8;
const MONTH_FORMAT: &str = "%Y-%m-%d";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotCursor {
    ts: DateTime<Utc>,
    id: i64,
}

/// A UTC calendar month, written `YYYY-MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotMonth(NaiveDate);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotQuery {
    month: Option<SnapshotMonth>,
    cursor: Option<SnapshotCursor>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotAtQuery {
    ts: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotPage {
    pub rows: Vec<SnapshotRow>,
    pub next_cursor: Option<SnapshotCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
pub struct SnapshotRow {
    #[serde(skip)]
    pub id: i64,
    #[serde(serialize_with = "serde_ts::micros")]
    pub ts: DateTime<Utc>,
    pub source: Option<String>,
    pub baseline: bool,
    pub username: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SnapshotAt {
    #[serde(serialize_with = "serde_ts::micros")]
    pub ts: DateTime<Utc>,
    pub data: Value,
    pub delta: Option<Value>,
}

impl SnapshotCursor {
    fn encode(&self) -> String {
        let mut bytes = [0u8; CURSOR_BYTES];
        bytes[..MICROS_BYTES].copy_from_slice(&self.ts.timestamp_micros().to_be_bytes());
        bytes[MICROS_BYTES..].copy_from_slice(&self.id.to_be_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    fn decode(raw: &str) -> Result<Self, AdminError> {
        let invalid = || AdminError::BadRequest(format!("cursor {raw:?} is not a snapshot cursor"));
        let bytes: [u8; CURSOR_BYTES] = URL_SAFE_NO_PAD
            .decode(raw)
            .map_err(|_| invalid())?
            .try_into()
            .map_err(|_| invalid())?;
        let (micros, id) = bytes.split_at(MICROS_BYTES);
        let micros = i64::from_be_bytes(micros.try_into().map_err(|_| invalid())?);
        let id = i64::from_be_bytes(id.try_into().map_err(|_| invalid())?);
        let ts = DateTime::from_timestamp_micros(micros).ok_or_else(invalid)?;
        Ok(Self { ts, id })
    }
}

impl SnapshotMonth {
    fn parse(raw: &str) -> Result<Self, AdminError> {
        NaiveDate::parse_from_str(&format!("{raw}-01"), MONTH_FORMAT)
            .map(Self)
            .map_err(|_| AdminError::BadRequest(format!("{raw:?} is not a month like 2026-10")))
    }

    fn bounds(self) -> (DateTime<Utc>, DateTime<Utc>) {
        let start = self.0.and_time(NaiveTime::MIN).and_utc();
        (start, start + Months::new(1))
    }
}

impl<'de> Deserialize<'de> for SnapshotMonth {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl Serialize for SnapshotCursor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for SnapshotCursor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::decode(&raw).map_err(serde::de::Error::custom)
    }
}

pub async fn read_snapshots(
    db: &Database,
    player: Uuid,
    query: SnapshotQuery,
) -> Result<SnapshotPage, AdminError> {
    let uuid = player.simple().to_string();
    let mut rows = snapshot_rows(db, &uuid, query.month, query.cursor).await?;
    let full = rows.len() as i64 > SNAPSHOT_PAGE_ROWS;
    rows.truncate(SNAPSHOT_PAGE_ROWS as usize);
    let next_cursor = full
        .then(|| rows.last())
        .flatten()
        .map(|row| SnapshotCursor {
            ts: row.ts,
            id: row.id,
        });
    Ok(SnapshotPage { rows, next_cursor })
}

pub async fn read_snapshot_at(
    db: &Database,
    player: Uuid,
    query: SnapshotAtQuery,
) -> Result<SnapshotAt, AdminError> {
    let uuid = player.simple().to_string();
    let data = CacheRepository::new(db.pool())
        .get_snapshot_at(&uuid, query.ts)
        .await
        .context("rebuild the snapshot")?
        .ok_or_else(|| {
            AdminError::NotFound(format!("the player has no snapshot at {}", query.ts))
        })?;
    let delta = changes_at(db, &uuid, query.ts, &data).await?;
    Ok(SnapshotAt {
        ts: query.ts,
        data,
        delta,
    })
}

/// What changed at `ts`, worked out from the undo stored for it.
async fn changes_at(
    db: &Database,
    uuid: &str,
    ts: DateTime<Utc>,
    data: &Value,
) -> Result<Option<Value>, AdminError> {
    let undo: Option<Value> = sqlx::query_scalar(
        "SELECT data FROM player_history
         WHERE uuid = $1 AND timestamp = $2
         ORDER BY id DESC LIMIT 1",
    )
    .bind(uuid)
    .bind(ts)
    .fetch_optional(db.pool())
    .await
    .context("read the snapshot's stored changes")?;
    Ok(undo.and_then(|undo| {
        let mut before = data.clone();
        deep_merge_mut(&mut before, &undo);
        calculate_delta(&before, data)
    }))
}

async fn snapshot_rows(
    db: &Database,
    uuid: &str,
    month: Option<SnapshotMonth>,
    cursor: Option<SnapshotCursor>,
) -> Result<Vec<SnapshotRow>, AdminError> {
    let (from, until) = month.map(SnapshotMonth::bounds).unzip();
    sqlx::query_as(
        "SELECT id, timestamp AS ts, source, false AS baseline, username
         FROM player_history
         WHERE uuid = $1
           AND ($2::timestamptz IS NULL OR timestamp >= $2)
           AND ($3::timestamptz IS NULL OR timestamp < $3)
           AND ($4::timestamptz IS NULL OR (timestamp, id) < ($4, $5))
         ORDER BY timestamp DESC, id DESC
         LIMIT $6",
    )
    .bind(uuid)
    .bind(from)
    .bind(until)
    .bind(cursor.map(|cursor| cursor.ts))
    .bind(cursor.map(|cursor| cursor.id))
    .bind(SNAPSHOT_PAGE_ROWS + 1)
    .fetch_all(db.pool())
    .await
    .context("list the player's snapshots")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};

    use super::*;

    #[test]
    fn cursors_round_trip_and_reject_garbage() {
        let cursor = SnapshotCursor {
            ts: Utc.with_ymd_and_hms(2026, 10, 14, 3, 14, 32).unwrap()
                + TimeDelta::microseconds(17),
            id: 93_342,
        };
        assert_eq!(SnapshotCursor::decode(&cursor.encode()).unwrap(), cursor);
        assert_eq!(
            SnapshotCursor::decode("abc").unwrap_err().code(),
            "bad_request"
        );
    }

    #[test]
    fn a_month_spans_its_first_midnight_to_the_next_months_utc() {
        assert_eq!(
            SnapshotMonth::parse("2026-12").unwrap().bounds(),
            (
                Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
            )
        );
        for raw in ["2026-13", "2026-10-01", "oct", ""] {
            assert_eq!(
                SnapshotMonth::parse(raw).unwrap_err().code(),
                "bad_request",
                "{raw}"
            );
        }
    }

    async fn snapshotted(db: &Database, player: Uuid) -> String {
        let uuid = player.simple().to_string();
        for statement in [
            "DELETE FROM player_history WHERE uuid = $1",
            "DELETE FROM players WHERE uuid = $1",
        ] {
            sqlx::query(statement)
                .bind(&uuid)
                .execute(db.pool())
                .await
                .unwrap();
        }
        uuid
    }

    #[tokio::test]
    async fn snapshots_page_by_month_and_rebuild_from_the_latest() {
        let Some(db) = crate::players::fixtures::database().await else {
            return;
        };
        let player = Uuid::parse_str("73000010000040008000000000000001").unwrap();
        let uuid = snapshotted(&db, player).await;
        let first_day = Utc.with_ymd_and_hms(2020, 2, 1, 0, 0, 0).unwrap();
        let next_month = Utc.with_ymd_and_hms(2020, 3, 1, 0, 0, 0).unwrap();
        let february_snapshots = SNAPSHOT_PAGE_ROWS as i32 + 5;
        sqlx::query(
            "WITH player AS (INSERT INTO players (uuid) VALUES ($1))
             INSERT INTO player_current (uuid, updated_at, data)
             VALUES ($1, $2, '{\"stats\":{\"wins\":999},\"name\":\"Snap\"}')",
        )
        .bind(&uuid)
        .bind(next_month)
        .execute(db.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO player_history (uuid, timestamp, source, username, data)
             SELECT $1, $2 + make_interval(mins => n), 'test', 'Snap',
                    CASE WHEN n = 0 THEN '{}'::jsonb
                         ELSE jsonb_build_object('stats', jsonb_build_object('wins', n - 1)) END
             FROM generate_series(0, $4 - 1) AS n
             UNION ALL
             SELECT $1, $3, 'test', 'Snap', jsonb_build_object('stats', jsonb_build_object('wins', $4 - 1))",
        )
        .bind(&uuid)
        .bind(first_day)
        .bind(next_month)
        .bind(february_snapshots)
        .execute(db.pool())
        .await
        .unwrap();

        let newest = read_snapshots(
            &db,
            player,
            SnapshotQuery {
                month: None,
                cursor: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(newest.rows.len() as i64, SNAPSHOT_PAGE_ROWS);
        assert_eq!(newest.rows[0].ts, next_month);

        let february = SnapshotMonth::parse("2020-02").unwrap();
        let page = read_snapshots(
            &db,
            player,
            SnapshotQuery {
                month: Some(february),
                cursor: None,
            },
        )
        .await
        .unwrap();
        let rest = read_snapshots(
            &db,
            player,
            SnapshotQuery {
                month: Some(february),
                cursor: page.next_cursor,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            page.rows.len() + rest.rows.len(),
            SNAPSHOT_PAGE_ROWS as usize + 5
        );
        assert_eq!(rest.next_cursor, None);

        let at = first_day + TimeDelta::minutes(3);
        let rebuilt = read_snapshot_at(&db, player, SnapshotAtQuery { ts: at })
            .await
            .unwrap();
        assert_eq!(
            rebuilt.data,
            serde_json::json!({ "stats": { "wins": 3 }, "name": "Snap" })
        );
        assert_eq!(
            rebuilt.delta,
            Some(serde_json::json!({ "stats": { "wins": 3 } }))
        );
        let first = read_snapshot_at(&db, player, SnapshotAtQuery { ts: first_day })
            .await
            .unwrap();
        assert_eq!(
            first.data,
            serde_json::json!({ "stats": { "wins": 0 }, "name": "Snap" })
        );
        assert_eq!(first.delta, None);
        let missing = Uuid::parse_str("73000011000040008000000000000001").unwrap();
        assert_eq!(
            read_snapshot_at(&db, missing, SnapshotAtQuery { ts: at })
                .await
                .unwrap_err()
                .code(),
            "not_found"
        );
        snapshotted(&db, player).await;
    }
}
