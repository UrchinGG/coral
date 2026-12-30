use crate::legacy_snapshots::convert_pending;
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, TryStreamExt};
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgExecutor, PgPool};
use std::sync::LazyLock;
use zstd_safe::{CCtx, CDict, DCtx, DDict};

pub(crate) const CHECKPOINT_EVERY: i64 = 500;

pub enum SnapshotResult {
    Stored { first: bool },
    NoChange,
}

/// History is stored backwards: `player_current` holds each player's latest
/// object, and every `player_history` row holds the undo for the change
/// observed at its timestamp, so applying the undos newest-first walks back in
/// time. A player's first row has an empty undo. Every `CHECKPOINT_EVERY`th
/// row also holds the whole player as of it, so a walk back starts from the
/// nearest checkpoint after its target and never applies more undos than that.
pub struct CacheRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> CacheRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn count_snapshots(&self) -> Result<i64, sqlx::Error> {
        let (count,): (i64,) = sqlx::query_as(
            "SELECT reltuples::bigint FROM pg_class WHERE relname = 'player_history'",
        )
        .fetch_one(self.pool)
        .await?;
        Ok(count)
    }

    pub async fn count_unique_players(&self) -> Result<i64, sqlx::Error> {
        let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM players")
            .fetch_one(self.pool)
            .await?;
        Ok(count)
    }

    pub async fn unregistered(&self, uuids: &[String]) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar::<_, String>(
            "SELECT u FROM UNNEST($1::text[]) AS u
             WHERE NOT EXISTS (SELECT 1 FROM players WHERE uuid = u)",
        )
        .bind(uuids)
        .fetch_all(self.pool)
        .await
    }

    pub async fn usernames(
        &self,
        uuids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, sqlx::Error> {
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT DISTINCT ON (uuid) uuid, username FROM player_history_with_legacy
             WHERE uuid = ANY($1) AND username IS NOT NULL ORDER BY uuid, timestamp DESC",
        )
        .bind(uuids)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(uuid, name)| name.map(|name| (uuid, name)))
            .collect())
    }

    pub async fn storage_bytes(&self) -> Result<i64, sqlx::Error> {
        let (size,): (i64,) = sqlx::query_as(
            "SELECT (pg_total_relation_size('player_history')
                     + pg_total_relation_size('player_current'))::bigint",
        )
        .fetch_one(self.pool)
        .await?;
        Ok(size)
    }

    pub async fn store_snapshot(
        &self,
        uuid: &str,
        data: &Value,
        source: Option<&str>,
        username: Option<&str>,
    ) -> Result<SnapshotResult, sqlx::Error> {
        convert_pending(self.pool, &[uuid.to_owned()]).await?;
        let mut tx = self.pool.begin().await?;
        // The upsert row-locks the player until commit, so concurrent writes for
        // one player apply in order and their clock_timestamp()s stay ascending.
        sqlx::query(
            "INSERT INTO players (uuid, checked_at) VALUES ($1, now())
             ON CONFLICT (uuid) DO UPDATE SET checked_at = EXCLUDED.checked_at",
        )
        .bind(uuid)
        .execute(&mut *tx)
        .await?;
        let current = read_current(&mut *tx, uuid).await?;

        let first = current.is_none();
        let undo = match current {
            None => Value::Object(Map::new()),
            Some(current) => match calculate_undo(data, &current) {
                Some(undo) => undo,
                None => {
                    tx.commit().await?;
                    if let Some(username) = username {
                        self.cache_username(uuid, username).await?;
                    }
                    return Ok(SnapshotResult::NoChange);
                }
            },
        };
        let since_checkpoint: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (
                 SELECT 1 FROM player_history
                 WHERE uuid = $1 AND timestamp > coalesce(
                     (SELECT max(timestamp) FROM player_history
                      WHERE uuid = $1 AND checkpoint IS NOT NULL),
                     '-infinity')
                 LIMIT $2
             ) recent",
        )
        .bind(uuid)
        .bind(CHECKPOINT_EVERY)
        .fetch_one(&mut *tx)
        .await?;
        let checkpoint = (since_checkpoint >= CHECKPOINT_EVERY).then(|| pack_whole(data));
        insert_change(&mut *tx, uuid, &undo, checkpoint, source, username).await?;
        write_current(&mut tx, uuid, None, data).await?;
        tx.commit().await?;
        Ok(SnapshotResult::Stored { first })
    }

    pub async fn get_latest_snapshot(&self, uuid: &str) -> Result<Option<Value>, sqlx::Error> {
        convert_pending(self.pool, &[uuid.to_owned()]).await?;
        read_current(self.pool, uuid).await
    }

    /// The player as last seen at `timestamp`, or as first seen when that is
    /// before any snapshot.
    pub async fn get_snapshot_at(
        &self,
        uuid: &str,
        timestamp: DateTime<Utc>,
    ) -> Result<Option<Value>, sqlx::Error> {
        let Some(latest) = self.get_latest_snapshot(uuid).await? else {
            return Ok(None);
        };
        self.walk_back(uuid, latest, with_millis_tolerance(timestamp))
            .await
            .map(Some)
    }

    /// `latest` walked back to the newest change at or before `target`, or to
    /// the first when `target` precedes them all.
    async fn walk_back(
        &self,
        uuid: &str,
        latest: Value,
        target: DateTime<Utc>,
    ) -> Result<Value, sqlx::Error> {
        let checkpoint: Option<(DateTime<Utc>, i64, Vec<u8>)> = sqlx::query_as(
            "SELECT timestamp, id, checkpoint FROM player_history
             WHERE uuid = $1 AND timestamp > $2 AND checkpoint IS NOT NULL
             ORDER BY timestamp, id LIMIT 1",
        )
        .bind(uuid)
        .bind(target)
        .fetch_optional(self.pool)
        .await?;
        let (mut state, from) = match checkpoint {
            Some((timestamp, id, packed)) => (unpack_whole(&packed)?, Some((timestamp, id))),
            None => (latest, None),
        };
        let (from_timestamp, from_id) = from.unzip();
        let mut undos = sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT data FROM player_history
             WHERE uuid = $1 AND timestamp > $2
               AND (timestamp, id) <= (coalesce($3, 'infinity'::timestamptz), $4)
             ORDER BY timestamp DESC, id DESC",
        )
        .bind(uuid)
        .bind(target)
        .bind(from_timestamp)
        .bind(from_id.unwrap_or(i64::MAX))
        .fetch(self.pool);
        while let Some(undo) = undos.try_next().await? {
            deep_merge_mut(&mut state, &unpack_undo(&undo)?)?;
        }
        Ok(state)
    }

    pub async fn list_snapshot_timestamps(
        &self,
        uuid: &str,
        before: Option<DateTime<Utc>>,
        after: Option<DateTime<Utc>>,
    ) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
        sqlx::query_as::<_, (DateTime<Utc>,)>(
            "SELECT timestamp FROM player_history_with_legacy
             WHERE uuid = $1
               AND ($2::timestamptz IS NULL OR timestamp < $2)
               AND ($3::timestamptz IS NULL OR timestamp > $3)
             ORDER BY timestamp ASC",
        )
        .bind(uuid)
        .bind(before)
        .bind(after)
        .fetch_all(self.pool)
        .await
        .map(|rows| rows.into_iter().map(|r| r.0).collect())
    }

    pub async fn last_checked(&self, uuid: &str) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
            "SELECT checked_at FROM players WHERE uuid = $1",
        )
        .bind(uuid)
        .fetch_optional(self.pool)
        .await
        .map(Option::flatten)
    }

    pub async fn check_state(
        &self,
        uuid: &str,
    ) -> Result<Option<(DateTime<Utc>, Option<DateTime<Utc>>)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT p.checked_at,
                    (SELECT s.timestamp FROM player_history_with_legacy s
                      WHERE s.uuid = p.uuid ORDER BY s.timestamp DESC LIMIT 1)
             FROM players p WHERE p.uuid = $1 AND p.checked_at IS NOT NULL",
        )
        .bind(uuid)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn get_latest_non_migration_timestamp(
        &self,
        uuid: &str,
    ) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
        sqlx::query_as::<_, (DateTime<Utc>,)>(
            "SELECT timestamp FROM player_history_with_legacy WHERE uuid = $1 AND source != 'migration'
             ORDER BY timestamp DESC LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(self.pool)
        .await
        .map(|r| r.map(|r| r.0))
    }

    pub async fn resolve_uuid(&self, username: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_as::<_, (String,)>(
            "SELECT uuid FROM player_history_with_legacy WHERE LOWER(username) = $1
             ORDER BY timestamp DESC LIMIT 1",
        )
        .bind(username.to_lowercase())
        .fetch_optional(self.pool)
        .await
        .map(|r| r.map(|r| r.0))
    }

    pub async fn find_by_discord_username(
        &self,
        discord_username: &str,
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        let legacy: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT uuid FROM player_snapshots
             WHERE is_baseline AND LOWER(data->'socialMedia'->'links'->>'DISCORD') = LOWER($1)",
        )
        .bind(discord_username)
        .fetch_all(self.pool)
        .await?;
        convert_pending(self.pool, &legacy).await?;
        let players: Vec<(String, Vec<u8>)> = sqlx::query_as(
            "SELECT uuid, data FROM player_current WHERE LOWER(discord) = LOWER($1)",
        )
        .bind(discord_username)
        .fetch_all(self.pool)
        .await?;
        let mut named = Vec::new();
        for (uuid, packed) in players {
            if let Some(name) = unpack_whole(&packed)?["displayname"].as_str() {
                named.push((uuid, name.to_string()));
            }
        }
        Ok(named)
    }

    pub async fn get_username(&self, uuid: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_as::<_, (Option<String>,)>(
            "SELECT username FROM player_history_with_legacy
             WHERE uuid = $1 AND username IS NOT NULL
             ORDER BY timestamp DESC LIMIT 1",
        )
        .bind(uuid)
        .fetch_optional(self.pool)
        .await
        .map(|r| r.and_then(|r| r.0))
    }

    pub async fn cache_username(&self, uuid: &str, username: &str) -> Result<(), sqlx::Error> {
        if self.get_username(uuid).await?.as_deref() == Some(username) {
            return Ok(());
        }
        insert_change(
            self.pool,
            uuid,
            &Value::Object(Map::new()),
            None,
            None,
            Some(username),
        )
        .await
    }

    /// `map` of the player at each snapshot, oldest first.
    pub async fn get_all_snapshots_mapped<T>(
        &self,
        uuid: &str,
        map: impl Fn(&Value) -> Option<T>,
    ) -> Result<Vec<(DateTime<Utc>, T)>, sqlx::Error> {
        let Some(mut current) = self.get_latest_snapshot(uuid).await? else {
            return Ok(Vec::new());
        };
        let mut changes = self.changes_newest_first(uuid);
        let mut results = Vec::new();
        while let Some((timestamp, undo)) = changes.try_next().await? {
            if let Some(mapped) = map(&current) {
                results.push((timestamp, mapped));
            }
            deep_merge_mut(&mut current, &undo)?;
        }
        results.reverse();
        Ok(results)
    }

    /// For each timestamp, the latest snapshot at or before it with its time,
    /// or the first snapshot when the timestamp precedes them all.
    pub async fn get_snapshots_at_times(
        &self,
        uuid: &str,
        timestamps: &[DateTime<Utc>],
    ) -> Result<Vec<Option<(DateTime<Utc>, Value)>>, sqlx::Error> {
        if timestamps.is_empty() {
            return Ok(Vec::new());
        }
        let Some(latest) = self.get_latest_snapshot(uuid).await? else {
            return Ok(vec![None; timestamps.len()]);
        };
        let mut results = Vec::with_capacity(timestamps.len());
        for &target in timestamps {
            let seen_at: Option<DateTime<Utc>> = sqlx::query_scalar(
                "SELECT coalesce(
                     (SELECT max(timestamp) FROM player_history
                      WHERE uuid = $1 AND timestamp <= $2),
                     (SELECT min(timestamp) FROM player_history WHERE uuid = $1))",
            )
            .bind(uuid)
            .bind(target)
            .fetch_one(self.pool)
            .await?;
            results.push(match seen_at {
                Some(seen_at) => {
                    Some((seen_at, self.walk_back(uuid, latest.clone(), target).await?))
                }
                None => None,
            });
        }
        Ok(results)
    }

    /// The undo stored for the change at `timestamp`, the newest when several
    /// share it.
    pub async fn undo_at(
        &self,
        uuid: &str,
        timestamp: DateTime<Utc>,
    ) -> Result<Option<Value>, sqlx::Error> {
        let undo: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT data FROM player_history
             WHERE uuid = $1 AND timestamp = $2
             ORDER BY id DESC LIMIT 1",
        )
        .bind(uuid)
        .bind(timestamp)
        .fetch_optional(self.pool)
        .await?;
        undo.map(|undo| unpack_undo(&undo)).transpose()
    }

    fn changes_newest_first(
        &self,
        uuid: &str,
    ) -> impl futures_util::Stream<Item = Result<(DateTime<Utc>, Value), sqlx::Error>> + '_ {
        sqlx::query_as::<_, (DateTime<Utc>, Vec<u8>)>(
            "SELECT timestamp, data FROM player_history
             WHERE uuid = $1 ORDER BY timestamp DESC, id DESC",
        )
        .bind(uuid.to_owned())
        .fetch(self.pool)
        .map(|row| row.and_then(|(timestamp, undo)| Ok((timestamp, unpack_undo(&undo)?))))
    }
}

async fn insert_change(
    conn: impl PgExecutor<'_>,
    uuid: &str,
    undo: &Value,
    checkpoint: Option<Vec<u8>>,
    source: Option<&str>,
    username: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO player_history (uuid, source, username, data, checkpoint)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(uuid)
    .bind(source)
    .bind(username)
    .bind(pack_undo(undo))
    .bind(checkpoint)
    .execute(conn)
    .await?;
    Ok(())
}

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
// Undos are a few hundred bytes, so even the slowest level takes well under a
// millisecond, and it saves about 5% over the default.
const UNDO_ZSTD_LEVEL: i32 = 19;

/// Undos repeat the same key names, so a dictionary of them halves what zstd
/// alone leaves. Trained on undos of 200 Hypixel leaderboard players. Frames
/// record its id: a retrained dictionary must be added beside this one, since
/// existing frames only decompress with the dictionary they were written with.
static UNDO_DICTIONARY: &[u8] = include_bytes!("undo_dictionary.zstd");
static COMPRESSION_DICTIONARY: LazyLock<CDict<'static>> =
    LazyLock::new(|| CDict::create(UNDO_DICTIONARY, UNDO_ZSTD_LEVEL));
static DECOMPRESSION_DICTIONARY: LazyLock<DDict<'static>> =
    LazyLock::new(|| DDict::create(UNDO_DICTIONARY));

/// An undo as stored: a zstd frame of its JSON, or the JSON itself when that
/// is shorter.
pub(crate) fn pack_undo(undo: &Value) -> Vec<u8> {
    zstd_or_json(undo, |packed, json| {
        CCtx::create().compress_using_cdict(packed, json, &COMPRESSION_DICTIONARY)
    })
}

pub(crate) fn unpack_undo(stored: &[u8]) -> Result<Value, sqlx::Error> {
    read_zstd_or_json(stored, |json, frame| {
        DCtx::create().decompress_using_ddict(json, frame, &DECOMPRESSION_DICTIONARY)
    })
}

const QUESTS: &str = "quests";
// The knee of size against time on 60 KB of quests: about 5 ms, where level 19
// takes 15 ms to save another 6% and level 3 leaves a third more.
const WHOLE_ZSTD_LEVEL: i32 = 15;

/// Latest stats, quests or a checkpoint as stored: a zstd frame of the JSON, or
/// the JSON itself when that is shorter.
pub(crate) fn pack_whole(value: &Value) -> Vec<u8> {
    zstd_or_json(value, |packed, json| {
        zstd_safe::compress(packed, json, WHOLE_ZSTD_LEVEL)
    })
}

pub(crate) fn unpack_whole(stored: &[u8]) -> Result<Value, sqlx::Error> {
    read_zstd_or_json(stored, zstd_safe::decompress)
}

/// `player` without its quests, and the quests packed for `player_current`.
/// Packed apart, the two come out about 5% smaller than as one frame.
pub(crate) fn split_quests(player: &Value) -> (Value, Option<Vec<u8>>) {
    let mut rest = player.clone();
    let quests = rest
        .as_object_mut()
        .and_then(|fields| fields.remove(QUESTS));
    (rest, quests.as_ref().map(pack_whole))
}

pub(crate) fn join_quests(mut data: Value, quests: Option<&[u8]>) -> Result<Value, sqlx::Error> {
    if let (Some(fields), Some(quests)) = (data.as_object_mut(), quests) {
        fields.insert(QUESTS.to_string(), unpack_whole(quests)?);
    }
    Ok(data)
}

/// Stores `player` as their latest object, seen now unless `updated_at` says
/// otherwise, and their searchable stats with it.
pub(crate) async fn write_current(
    conn: &mut PgConnection,
    uuid: &str,
    updated_at: Option<DateTime<Utc>>,
    player: &Value,
) -> Result<(), sqlx::Error> {
    let (rest, quests) = split_quests(player);
    sqlx::query(
        "INSERT INTO player_current (uuid, updated_at, discord, data, quests)
         VALUES ($1, coalesce($2, clock_timestamp()), $3, $4, $5)
         ON CONFLICT (uuid) DO UPDATE SET updated_at = EXCLUDED.updated_at,
             discord = EXCLUDED.discord, data = EXCLUDED.data, quests = EXCLUDED.quests",
    )
    .bind(uuid)
    .bind(updated_at)
    .bind(rest["socialMedia"]["links"]["DISCORD"].as_str())
    .bind(pack_whole(&rest))
    .bind(quests)
    .execute(&mut *conn)
    .await?;
    sqlx::query("INSERT INTO player_stats_input (uuid, data) VALUES ($1, $2)")
        .bind(uuid)
        .bind(rest)
        .execute(conn)
        .await?;
    Ok(())
}

/// A player's latest object, with their quests put back.
pub(crate) async fn read_current(
    conn: impl PgExecutor<'_>,
    uuid: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let row: Option<(Vec<u8>, Option<Vec<u8>>)> =
        sqlx::query_as("SELECT data, quests FROM player_current WHERE uuid = $1")
            .bind(uuid)
            .fetch_optional(conn)
            .await?;
    row.map(|(data, quests)| join_quests(unpack_whole(&data)?, quests.as_deref()))
        .transpose()
}

/// JSON text never starts with the zstd magic number, so a column can hold
/// either, and keeps the plain JSON when compressing would not shrink it.
fn zstd_or_json(
    value: &Value,
    compress: impl FnOnce(&mut Vec<u8>, &[u8]) -> zstd_safe::SafeResult,
) -> Vec<u8> {
    let json = value.to_string().into_bytes();
    let mut packed = Vec::with_capacity(zstd_safe::compress_bound(json.len()));
    match compress(&mut packed, &json) {
        Ok(_) if packed.len() < json.len() => packed,
        _ => json,
    }
}

fn read_zstd_or_json(
    stored: &[u8],
    decompress: impl FnOnce(&mut Vec<u8>, &[u8]) -> zstd_safe::SafeResult,
) -> Result<Value, sqlx::Error> {
    let decode_error = |message: String| sqlx::Error::Decode(message.into());
    if !stored.starts_with(&ZSTD_MAGIC) {
        return serde_json::from_slice(stored).map_err(|e| decode_error(e.to_string()));
    }
    let size = zstd_safe::get_frame_content_size(stored)
        .ok()
        .flatten()
        .ok_or_else(|| decode_error("a zstd frame has no content size".into()))?;
    let mut json = Vec::with_capacity(size as usize);
    decompress(&mut json, stored)
        .map_err(|code| decode_error(zstd_safe::get_error_name(code).to_string()))?;
    serde_json::from_slice(&json).map_err(|e| decode_error(e.to_string()))
}

pub(crate) fn with_millis_tolerance(at: DateTime<Utc>) -> DateTime<Utc> {
    at.checked_add_signed(chrono::Duration::milliseconds(1))
        .unwrap_or(at)
}

/// The delta that turns `old` into `new`, for showing what changed.
pub fn calculate_delta(old: &Value, new: &Value) -> Option<Value> {
    delta(old, new, false)
}

/// Like `calculate_delta`, but for storing: a changed array that keeps some of
/// its items is written as a splice when that is shorter than the whole array.
pub fn calculate_undo(newer: &Value, older: &Value) -> Option<Value> {
    delta(newer, older, true)
}

const DELTA_REMOVED: &str = "$removed";
const DELTA_SPLICE: &str = "$splice";

fn delta(old: &Value, new: &Value, splice_arrays: bool) -> Option<Value> {
    match (old, new) {
        (Value::Object(old_map), Value::Object(new_map)) => {
            let delta = object_delta(old_map, new_map, splice_arrays);
            if delta.is_empty() {
                None
            } else {
                Some(Value::Object(delta))
            }
        }
        _ if old == new => None,
        (Value::Array(old_items), Value::Array(new_items)) if splice_arrays => {
            Some(array_delta(old_items, new_items))
        }
        _ => Some(new.clone()),
    }
}

fn object_delta(
    old: &Map<String, Value>,
    new: &Map<String, Value>,
    splice_arrays: bool,
) -> Map<String, Value> {
    let mut delta_map = Map::new();
    for (key, new_value) in new {
        match old.get(key) {
            Some(old_value) => {
                if let Some(field_delta) = delta(old_value, new_value, splice_arrays) {
                    delta_map.insert(key.clone(), field_delta);
                }
            }
            None => {
                delta_map.insert(key.clone(), new_value.clone());
            }
        }
    }
    let removed: Vec<Value> = old
        .keys()
        .filter(|key| !new.contains_key(key.as_str()))
        .map(|key| Value::String(key.clone()))
        .collect();
    if !removed.is_empty() {
        delta_map.insert(DELTA_REMOVED.to_string(), Value::Array(removed));
    }
    delta_map
}

/// `{"$splice": [head, tail, middle]}` keeps the base's first `head` and last
/// `tail` items with `middle` between them. Arrays mostly grow at one end
/// (achievements, quest completions), so this is usually a few bytes instead
/// of the whole array.
fn array_delta(old: &[Value], new: &[Value]) -> Value {
    let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let whole = Value::Array(new.to_vec());
    let splice = serde_json::json!({ DELTA_SPLICE: [head, tail, &new[head..new.len() - tail]] });
    if splice.to_string().len() < whole.to_string().len() {
        splice
    } else {
        whole
    }
}

fn apply_splice(items: &mut Vec<Value>, splice: &Value) -> Result<(), sqlx::Error> {
    if let Some([head, tail, Value::Array(middle)]) = splice.as_array().map(Vec::as_slice)
        && let (Some(head), Some(tail)) = (head.as_u64(), tail.as_u64())
    {
        let end = (items.len() as u64)
            .checked_sub(tail)
            .filter(|end| head <= *end)
            .ok_or_else(|| sqlx::Error::Decode("a splice is longer than its array".into()))?;
        items.splice(head as usize..end as usize, middle.iter().cloned());
    }
    Ok(())
}

pub fn deep_merge_mut(base: &mut Value, delta: &Value) -> Result<(), sqlx::Error> {
    match (base, delta) {
        (Value::Object(base_map), Value::Object(delta_map)) => {
            for (key, delta_value) in delta_map {
                if key == DELTA_REMOVED {
                    if let Value::Array(removed) = delta_value {
                        for entry in removed {
                            if let Value::String(removed_key) = entry {
                                base_map.remove(removed_key);
                            }
                        }
                    }
                    continue;
                }
                match base_map.get_mut(key) {
                    Some(base_value) => deep_merge_mut(base_value, delta_value)?,
                    None => {
                        base_map.insert(key.clone(), delta_value.clone());
                    }
                }
            }
        }
        (Value::Array(items), Value::Object(delta_map)) if delta_map.contains_key(DELTA_SPLICE) => {
            apply_splice(items, &delta_map[DELTA_SPLICE])?;
        }
        (base, delta) => *base = delta.clone(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_SOURCE: &str = "test";

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    async fn forget_player(pool: &PgPool, uuid: &str) {
        for statement in [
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
    async fn a_rename_is_recorded_even_when_stats_are_unchanged() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let data = json!({"kills": 1});

        repo.store_snapshot(&uuid, &data, Some(TEST_SOURCE), Some("OldName"))
            .await
            .unwrap();
        let unchanged = repo
            .store_snapshot(&uuid, &data, Some(TEST_SOURCE), Some("NewName"))
            .await
            .unwrap();
        let name = repo.get_username(&uuid).await.unwrap();
        let changed = repo
            .store_snapshot(&uuid, &json!({"kills": 2}), Some(TEST_SOURCE), None)
            .await
            .unwrap();
        forget_player(&pool, &uuid).await;

        assert!(matches!(unchanged, SnapshotResult::NoChange));
        assert_eq!(name.as_deref(), Some("NewName"));
        assert!(matches!(
            changed,
            SnapshotResult::Stored { first: false, .. }
        ));
    }

    #[tokio::test]
    async fn an_unchanged_fetch_still_counts_as_a_check() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let data = json!({"kills": 1});

        repo.store_snapshot(&uuid, &data, Some(TEST_SOURCE), None)
            .await
            .unwrap();
        let first_check = repo.last_checked(&uuid).await.unwrap();
        let unchanged = repo
            .store_snapshot(&uuid, &data, Some(TEST_SOURCE), None)
            .await
            .unwrap();
        let second_check = repo.last_checked(&uuid).await.unwrap();
        forget_player(&pool, &uuid).await;

        assert!(matches!(unchanged, SnapshotResult::NoChange));
        assert!(first_check.is_some());
        assert!(second_check > first_check);
    }

    #[tokio::test]
    async fn every_read_sees_each_stored_snapshot_at_its_time() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let states = [
            json!({"stats": {"wins": 1, "kills": 5}, "karma": 10}),
            json!({"stats": {"wins": 2, "kills": 5}, "karma": 10}),
            json!({"stats": {"wins": 2, "kills": 9}}),
            json!({"stats": {"wins": 3, "kills": 9, "beds": 1}}),
        ];
        for state in &states[..2] {
            repo.store_snapshot(&uuid, state, Some(TEST_SOURCE), Some("Before"))
                .await
                .unwrap();
        }
        repo.cache_username(&uuid, "Renamed").await.unwrap();
        for state in &states[2..] {
            repo.store_snapshot(&uuid, state, Some(TEST_SOURCE), None)
                .await
                .unwrap();
        }
        let seen = [&states[0], &states[1], &states[1], &states[2], &states[3]];

        let times = repo
            .list_snapshot_timestamps(&uuid, None, None)
            .await
            .unwrap();
        let mut at = Vec::new();
        for time in &times {
            at.push(repo.get_snapshot_at(&uuid, *time).await.unwrap().unwrap());
        }
        let before_first = times[0] - chrono::Duration::seconds(1);
        let earliest = repo.get_snapshot_at(&uuid, before_first).await.unwrap();
        let mapped = repo
            .get_all_snapshots_mapped(&uuid, |v| Some(v.clone()))
            .await
            .unwrap();
        let picked = repo
            .get_snapshots_at_times(&uuid, &[times[3], before_first, times[1]])
            .await
            .unwrap();
        let latest = repo.get_latest_snapshot(&uuid).await.unwrap();
        let name = repo.get_username(&uuid).await.unwrap();
        forget_player(&pool, &uuid).await;

        assert_eq!(times.len(), seen.len());
        assert_eq!(at.iter().collect::<Vec<_>>(), seen);
        assert_eq!(earliest.as_ref(), Some(&states[0]));
        assert_eq!(
            mapped,
            times
                .iter()
                .copied()
                .zip(seen.map(Value::clone))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            picked,
            vec![
                Some((times[3], states[2].clone())),
                Some((times[0], states[0].clone())),
                Some((times[1], states[1].clone())),
            ]
        );
        assert_eq!(latest.as_ref(), Some(&states[3]));
        assert_eq!(name.as_deref(), Some("Renamed"));
    }

    #[tokio::test]
    async fn walks_back_through_checkpoints_to_the_same_states() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let changes = CHECKPOINT_EVERY * 2 + 3;
        for wins in 0..changes {
            repo.store_snapshot(&uuid, &json!({"wins": wins}), Some(TEST_SOURCE), None)
                .await
                .unwrap();
        }
        let checkpoints: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM player_history WHERE uuid = $1 AND checkpoint IS NOT NULL",
        )
        .bind(&uuid)
        .fetch_one(&pool)
        .await
        .unwrap();
        let times = repo
            .list_snapshot_timestamps(&uuid, None, None)
            .await
            .unwrap();
        let rows = [
            0,
            CHECKPOINT_EVERY - 1,
            CHECKPOINT_EVERY,
            CHECKPOINT_EVERY + 1,
            changes - 1,
        ];
        let targets = rows.map(|row| times[row as usize]);
        let picked = repo.get_snapshots_at_times(&uuid, &targets).await.unwrap();
        let before_first = times[0] - chrono::Duration::seconds(1);
        let earliest = repo.get_snapshot_at(&uuid, before_first).await.unwrap();
        forget_player(&pool, &uuid).await;

        assert_eq!(checkpoints, 2);
        assert_eq!(
            picked,
            rows.iter()
                .zip(targets)
                .map(|(row, at)| Some((at, json!({"wins": row}))))
                .collect::<Vec<_>>()
        );
        assert_eq!(earliest, Some(json!({"wins": 0})));
    }

    #[tokio::test]
    async fn a_packed_player_is_found_by_their_current_discord_name() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let discord = format!("Tag-{uuid}");
        let player = |discord: &str| {
            json!({
                "displayname": "Packed",
                "achievementsOneTime": vec!["bedwars_first_win"; 50],
                "socialMedia": {"links": {"DISCORD": discord}},
            })
        };
        repo.store_snapshot(&uuid, &player(&discord), Some(TEST_SOURCE), None)
            .await
            .unwrap();
        let found = repo
            .find_by_discord_username(&discord.to_lowercase())
            .await
            .unwrap();
        let latest = repo.get_latest_snapshot(&uuid).await.unwrap();
        let stored: Vec<u8> = sqlx::query_scalar("SELECT data FROM player_current WHERE uuid = $1")
            .bind(&uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
        repo.store_snapshot(&uuid, &player("someone-else"), Some(TEST_SOURCE), None)
            .await
            .unwrap();
        let after_relink = repo.find_by_discord_username(&discord).await.unwrap();
        forget_player(&pool, &uuid).await;

        assert_eq!(found, [(uuid, "Packed".to_string())]);
        assert_eq!(latest, Some(player(&discord)));
        assert!(stored.starts_with(&ZSTD_MAGIC));
        assert!(after_relink.is_empty());
    }

    #[tokio::test]
    async fn quests_stored_apart_come_back_in_every_read() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let quests = |done: u64| {
            let completions: Vec<Value> = (0..done).map(|time| json!({"time": time})).collect();
            json!({"bedwars_daily_win": {"completions": completions}})
        };
        let states = [
            json!({"stats": {"wins": 1}, "quests": quests(40)}),
            json!({"stats": {"wins": 2}, "quests": quests(41)}),
            json!({"stats": {"wins": 2}}),
        ];
        for state in &states {
            repo.store_snapshot(&uuid, state, Some(TEST_SOURCE), None)
                .await
                .unwrap();
        }
        let times = repo
            .list_snapshot_timestamps(&uuid, None, None)
            .await
            .unwrap();
        let mut seen = Vec::new();
        for time in &times {
            seen.push(repo.get_snapshot_at(&uuid, *time).await.unwrap().unwrap());
        }
        let stored_quests: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT quests FROM player_current WHERE uuid = $1")
                .bind(&uuid)
                .fetch_one(&pool)
                .await
                .unwrap();
        forget_player(&pool, &uuid).await;

        assert_eq!(seen, states);
        assert_eq!(stored_quests, None);
    }

    #[tokio::test]
    async fn only_a_players_first_snapshot_is_reported_as_first() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);
        let store = async |data: Value| {
            repo.store_snapshot(&uuid, &data, Some(TEST_SOURCE), None)
                .await
                .unwrap()
        };

        let first = store(json!({"kills": 1})).await;
        let changed = store(json!({"kills": 2})).await;
        let unchanged = store(json!({"kills": 2})).await;
        forget_player(&pool, &uuid).await;

        assert!(matches!(first, SnapshotResult::Stored { first: true, .. }));
        assert!(matches!(
            changed,
            SnapshotResult::Stored { first: false, .. }
        ));
        assert!(matches!(unchanged, SnapshotResult::NoChange));
    }

    #[test]
    fn test_calculate_delta_no_change() {
        let old = json!({"a": 1, "b": 2});
        let new = json!({"a": 1, "b": 2});
        assert_eq!(calculate_delta(&old, &new), None);
    }

    #[test]
    fn test_calculate_delta_simple_change() {
        let old = json!({"a": 1, "b": 2});
        let new = json!({"a": 1, "b": 3});
        assert_eq!(calculate_delta(&old, &new), Some(json!({"b": 3})));
    }

    #[test]
    fn test_calculate_delta_nested() {
        let old = json!({"stats": {"kills": 100, "deaths": 50}});
        let new = json!({"stats": {"kills": 105, "deaths": 50}});
        assert_eq!(
            calculate_delta(&old, &new),
            Some(json!({"stats": {"kills": 105}}))
        );
    }

    #[test]
    fn test_deep_merge_mut() {
        let mut base = json!({"a": 1, "b": {"c": 2, "d": 3}});
        let delta = json!({"b": {"c": 5}});
        deep_merge_mut(&mut base, &delta).unwrap();
        assert_eq!(base, json!({"a": 1, "b": {"c": 5, "d": 3}}));
    }

    #[test]
    fn test_delta_removal_roundtrip() {
        let old = json!({"a": 1, "b": 2, "c": 3});
        let new = json!({"a": 1, "c": 3});
        let delta = calculate_delta(&old, &new).unwrap();
        let mut reconstructed = old.clone();
        deep_merge_mut(&mut reconstructed, &delta).unwrap();
        assert_eq!(reconstructed, new);
    }

    #[test]
    fn a_packed_undo_reads_back_whether_or_not_it_was_compressed() {
        let small = json!({"kills": 1});
        let wins: Map<String, Value> = (0..50)
            .map(|mode| (format!("mode_{mode}_wins_bedwars"), json!(mode)))
            .collect();
        let large = json!({"stats": {"Bedwars": wins}});

        assert_eq!(pack_undo(&small), small.to_string().into_bytes());
        assert!(pack_undo(&large).starts_with(&ZSTD_MAGIC));
        assert!(pack_undo(&large).len() < large.to_string().len() / 2);
        for undo in [small, large] {
            assert_eq!(unpack_undo(&pack_undo(&undo)).unwrap(), undo);
        }
    }

    #[test]
    fn undos_stored_with_the_shipped_dictionary_still_read_back() {
        // Packed when the dictionary shipped. A retrained dictionary has a new
        // id, and every frame written with this one would stop decoding.
        let stored = [
            40, 181, 47, 253, 35, 92, 80, 222, 81, 83, 165, 0, 0, 56, 123, 51, 50, 53, 125, 125,
            125, 3, 124, 1, 47, 86, 97, 216, 91, 182, 84, 218, 96,
        ];
        assert_eq!(
            unpack_undo(&stored).unwrap(),
            json!({"stats": {"Bedwars": {"wins_bedwars": 5, "final_kills_bedwars": 12, "Experience": 4300}}})
        );
    }

    #[test]
    fn a_splice_longer_than_its_array_is_a_decode_error() {
        let mut items = json!([1, 2]);
        for splice in [json!([0, 3, []]), json!([2, 1, []])] {
            let merged = deep_merge_mut(&mut items, &json!({"$splice": splice}));
            assert!(matches!(merged, Err(sqlx::Error::Decode(_))));
        }
        assert_eq!(items, json!([1, 2]));
    }

    #[test]
    fn a_player_split_from_its_quests_joins_back_whole() {
        let completions: Vec<Value> = (0..200).map(|time| json!({"time": time})).collect();
        let player =
            json!({"stats": {"wins": 1}, "quests": {"daily": {"completions": completions}}});

        let (rest, quests) = split_quests(&player);

        assert_eq!(rest, json!({"stats": {"wins": 1}}));
        assert!(quests.as_deref().unwrap().starts_with(&ZSTD_MAGIC));
        assert_eq!(join_quests(rest, quests.as_deref()).unwrap(), player);
        assert_eq!(split_quests(&json!({"stats": {}})).1, None);
    }

    #[test]
    fn an_array_undo_stores_only_what_the_newer_array_changed() {
        let older =
            json!({"done": ["first_quest", "second_quest"], "recent": [3, 2, 1], "small": [1]});
        let newer = json!({
            "done": ["first_quest", "second_quest", "third_quest"],
            "recent": [5, 4, 3, 2],
            "small": [2],
        });
        let undo = calculate_undo(&newer, &older).unwrap();
        let mut restored = newer.clone();
        deep_merge_mut(&mut restored, &undo).unwrap();

        assert_eq!(restored, older);
        assert_eq!(undo["done"], json!({"$splice": [2, 0, []]}));
        assert_eq!(undo["recent"], json!([3, 2, 1]));
        assert_eq!(undo["small"], json!([1]));
        assert_eq!(
            calculate_delta(&older, &newer).unwrap()["done"],
            newer["done"]
        );
    }

    #[test]
    fn test_delta_nested_removal_roundtrip() {
        let old = json!({"members": {"u1": {"exp": {"d1": 5, "d2": 7}}, "u2": {"exp": {"d1": 3}}}});
        let new = json!({"members": {"u1": {"exp": {"d2": 7, "d3": 9}}}});
        let delta = calculate_delta(&old, &new).unwrap();
        let mut reconstructed = old.clone();
        deep_merge_mut(&mut reconstructed, &delta).unwrap();
        assert_eq!(reconstructed, new);
    }
}
