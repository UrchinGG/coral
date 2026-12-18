use chrono::{DateTime, Duration, Utc};
use clients::{ClientError, HypixelClient};
use coral_redis::hypixel_calls::Caller;
use coral_redis::minute_history::{CHANGED_SNAPSHOTS, FIRST_SNAPSHOTS, SNAPSHOT_HISTORY};
use coral_redis::waste::Reason;
use database::{CacheRepository, GuildCacheRepository, GuildCurrentRepository, SnapshotResult};
use redis::aio::ConnectionManager;
use reqlog::current_caller;
use serde_json::Value;

use crate::error::ApiError;
use crate::state::AppState;
use crate::waste::{calling_personal_key, charge_wasted_call};

const SNAPSHOT_SOURCE: &str = "api";

const GUILD_REFRESH_AGE_MINUTES: i64 = 5;
const MIN_FRESH: Duration = Duration::minutes(10);
const MAX_FRESH: Duration = Duration::hours(6);
const QUIET_SHARE: i32 = 4;
const REFRESH_CLAIM: Duration = Duration::seconds(30);
const NOT_ON_HYPIXEL_FRESH: Duration = Duration::hours(1);
const REFRESH_CLAIM_PREFIX: &str = "refresh:claim:";

const MAX_CACHE_AGE: Duration = Duration::days(365 * 100);

pub fn parse_cache_age(raw: &str) -> Result<Duration, ApiError> {
    let invalid = || {
        ApiError::BadRequest(
            "max_cache_age must be like 30s, 5m, 1h, 2d, or a number of seconds".into(),
        )
    };
    let raw = raw.trim();
    let (n, unit) = match raw.parse::<i64>() {
        Ok(secs) => (secs, 's'),
        Err(_) => {
            let unit = raw.chars().next_back().ok_or_else(invalid)?;
            let n = raw[..raw.len() - unit.len_utf8()]
                .parse::<i64>()
                .map_err(|_| invalid())?;
            (n, unit)
        }
    };
    if n < 0 {
        return Err(invalid());
    }
    let age = match unit {
        's' => Duration::try_seconds(n),
        'm' => Duration::try_minutes(n),
        'h' => Duration::try_hours(n),
        'd' => Duration::try_days(n),
        _ => return Err(invalid()),
    };
    Ok(age.map_or(MAX_CACHE_AGE, |age| age.min(MAX_CACHE_AGE)))
}

pub fn spawn_guild_refresh(state: &AppState, uuid: &str) {
    let Some(hypixel) = background_hypixel(state) else {
        return;
    };
    let state = state.clone();
    let uuid = uuid.to_string();
    tokio::spawn(async move {
        let cutoff = Utc::now() - Duration::minutes(GUILD_REFRESH_AGE_MINUTES);
        let Ok(guild_ids) = GuildCurrentRepository::new(state.db.pool())
            .stale_guilds_with_member(&uuid, cutoff)
            .await
        else {
            return;
        };
        for guild_id in guild_ids {
            match hypixel.get_guild_by_id(&guild_id).await {
                Ok(Some(raw)) => cache_guild(&state, &raw).await,
                Err(ClientError::RateLimited) => return,
                _ => {}
            }
        }
    });
}

pub async fn cache_guild(state: &AppState, raw: &Value) {
    let Some(guild_id) = raw["_id"].as_str() else {
        return;
    };
    let pool = state.db.pool();
    let _ = GuildCacheRepository::new(pool)
        .store_snapshot(guild_id, raw)
        .await;
    let _ = GuildCurrentRepository::new(pool).upsert(raw).await;
    discover_members(state, raw).await;
}

async fn discover_members(state: &AppState, raw: &Value) {
    let Some(hypixel) = background_hypixel(state) else {
        return;
    };
    let uuids: Vec<String> = raw["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["uuid"].as_str().map(String::from))
        .collect();
    let cache = CacheRepository::new(state.db.pool());
    let Ok(undiscovered) = cache.unregistered(&uuids).await else {
        return;
    };
    for uuid in undiscovered {
        match hypixel.get_player(&uuid).await {
            Ok(Some(player)) => {
                store_player_snapshot(state, &uuid, &player, None).await;
            }
            Err(ClientError::RateLimited) => return,
            _ => {}
        }
    }
}

pub fn spawn_background_refresh(state: &AppState, uuid: &str) {
    let Some(hypixel) = background_hypixel(state) else {
        return;
    };
    let personal_key = calling_personal_key();
    let (state, uuid) = (state.clone(), uuid.to_string());
    tokio::spawn(async move {
        if !claim_refresh(&state, &uuid).await || is_fresh(&state, &uuid).await {
            return;
        }
        let Ok(fetched) = hypixel.fetch_player(&uuid).await else {
            return;
        };
        if fetched.cached {
            return;
        }
        let wasted = match fetched.value {
            Some(data) => {
                let stored = store_player_snapshot(&state, &uuid, &data, None).await;
                wasted_on_offline_player(&data, stored).then_some(Reason::Refresh)
            }
            None => {
                hold_refresh(&state, &uuid, NOT_ON_HYPIXEL_FRESH).await;
                Some(Reason::Unknown)
            }
        };
        if let Some(reason) = wasted {
            charge_wasted_call(&state, personal_key, reason, &uuid).await;
        }
    });
}

pub fn spawn_snapshot_store(
    state: &AppState,
    uuid: &str,
    data: &Value,
    username: Option<String>,
    fetched: bool,
) {
    let personal_key = calling_personal_key().filter(|_| fetched);
    let (state, uuid, data) = (state.clone(), uuid.to_string(), data.clone());
    tokio::spawn(async move {
        let stored = store_player_snapshot(&state, &uuid, &data, username.as_deref()).await;
        if wasted_on_offline_player(&data, stored) {
            charge_wasted_call(&state, personal_key, Reason::Lookup, &uuid).await;
        }
    });
}

pub async fn refresh_player_cache(
    state: &AppState,
    uuid: &str,
    username: Option<&str>,
) -> Option<Value> {
    let data = attributed(state.hypixel.as_deref()?)
        .get_player(uuid)
        .await
        .ok()??;
    store_player_snapshot(state, uuid, &data, username).await;
    Some(data)
}

pub async fn store_player_snapshot(
    state: &AppState,
    uuid: &str,
    data: &Value,
    username: Option<&str>,
) -> Option<SnapshotResult> {
    if belongs_to_another_player(uuid, data) {
        tracing::error!("not storing a snapshot of {uuid}: the payload is for another player");
        return None;
    }
    let stored = CacheRepository::new(state.db.pool())
        .store_snapshot(uuid, data, None, Some(SNAPSHOT_SOURCE), username)
        .await
        .inspect_err(|e| tracing::warn!("failed to store a snapshot of {uuid}: {e}"))
        .ok()?;
    let mut redis = state.redis.connection();
    if let Err(e) = count_snapshot(&mut redis, &stored, Utc::now()).await {
        tracing::warn!("failed to count a stored snapshot of {uuid}: {e}");
    }
    Some(stored)
}

fn wasted_on_offline_player(player: &Value, stored: Option<SnapshotResult>) -> bool {
    matches!(stored, Some(SnapshotResult::NoChange)) && is_offline(player)
}

fn is_offline(player: &Value) -> bool {
    let at = |field| player.get(field).and_then(Value::as_i64);
    matches!((at("lastLogin"), at("lastLogout")), (Some(login), Some(logout)) if logout >= login)
}

fn belongs_to_another_player(uuid: &str, data: &Value) -> bool {
    data.get("uuid")
        .and_then(Value::as_str)
        .is_some_and(|payload| !payload.replace('-', "").eq_ignore_ascii_case(uuid))
}

async fn is_fresh(state: &AppState, uuid: &str) -> bool {
    match CacheRepository::new(state.db.pool())
        .check_state(uuid)
        .await
    {
        Ok(Some((checked, changed))) => Utc::now() - checked < fresh_for(checked, changed),
        _ => false,
    }
}

fn fresh_for(checked: DateTime<Utc>, changed: Option<DateTime<Utc>>) -> Duration {
    changed.map_or(MIN_FRESH, |changed| {
        ((checked - changed) / QUIET_SHARE).clamp(MIN_FRESH, MAX_FRESH)
    })
}

async fn claim_refresh(state: &AppState, uuid: &str) -> bool {
    redis::cmd("SET")
        .arg(refresh_claim_key(uuid))
        .arg(1)
        .arg("EX")
        .arg(REFRESH_CLAIM.num_seconds())
        .arg("NX")
        .query_async::<Option<String>>(&mut state.redis.connection())
        .await
        .map_or(true, |set| set.is_some())
}

async fn hold_refresh(state: &AppState, uuid: &str, hold: Duration) {
    let held: redis::RedisResult<()> = redis::cmd("SET")
        .arg(refresh_claim_key(uuid))
        .arg(1)
        .arg("EX")
        .arg(hold.num_seconds())
        .query_async(&mut state.redis.connection())
        .await;
    if let Err(e) = held {
        tracing::warn!("failed to hold off refreshing {uuid}: {e}");
    }
}

fn refresh_claim_key(uuid: &str) -> String {
    format!("{REFRESH_CLAIM_PREFIX}{uuid}")
}

async fn count_snapshot(
    redis: &mut ConnectionManager,
    stored: &SnapshotResult,
    at: DateTime<Utc>,
) -> Result<(), redis::RedisError> {
    let Some(counter) = snapshot_counter(stored) else {
        return Ok(());
    };
    SNAPSHOT_HISTORY.record(redis, at, &[counter]).await
}

fn snapshot_counter(stored: &SnapshotResult) -> Option<&'static str> {
    match stored {
        SnapshotResult::Stored { first: true, .. } => Some(FIRST_SNAPSHOTS),
        SnapshotResult::Stored { first: false, .. } => Some(CHANGED_SNAPSHOTS),
        SnapshotResult::NoChange => None,
    }
}

fn background_hypixel(state: &AppState) -> Option<HypixelClient> {
    state
        .hypixel
        .as_deref()
        .map(|hypixel| attributed(&hypixel.in_background()))
}

pub fn attributed(hypixel: &HypixelClient) -> HypixelClient {
    hypixel.on_behalf_of(current_caller().and_then(|caller| {
        Some(Caller {
            kind: caller.key_kind.label(),
            member_id: caller.member_id?,
        })
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use redis::{AsyncCommands, Client};
    use serde_json::json;
    use sqlx::PgPool;

    use super::*;

    const SAMPLE_INSTANT: &str = "1970-01-04T00:09:00Z";

    async fn test_stores() -> Option<(PgPool, ConnectionManager)> {
        dotenvy::dotenv().ok();
        let pool = PgPool::connect(&std::env::var("DATABASE_URL").ok()?)
            .await
            .ok()?;
        let client = Client::open(std::env::var("REDIS_URL").ok()?).ok()?;
        let redis = ConnectionManager::new(client).await.ok()?;
        Some((pool, redis))
    }

    async fn forget_player(pool: &PgPool, uuid: &str) {
        for statement in [
            "DELETE FROM player_snapshots WHERE uuid = $1",
            "DELETE FROM players WHERE uuid = $1",
        ] {
            sqlx::query(statement)
                .bind(uuid)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[test]
    fn only_an_unchanged_offline_player_is_wasted() {
        let offline = json!({"lastLogin": 1, "lastLogout": 2});
        let online = json!({"lastLogin": 2, "lastLogout": 1});
        let hidden = json!({"kills": 1});
        let unchanged = || Some(SnapshotResult::NoChange);
        assert!(wasted_on_offline_player(&offline, unchanged()));
        assert!(!wasted_on_offline_player(&online, unchanged()));
        assert!(!wasted_on_offline_player(&hidden, unchanged()));
        assert!(!wasted_on_offline_player(&offline, None));
    }

    #[test]
    fn players_quiet_for_longer_are_refreshed_less_often() {
        let checked = Utc::now();
        assert_eq!(fresh_for(checked, None), MIN_FRESH);
        assert_eq!(fresh_for(checked, Some(checked)), MIN_FRESH);
        assert_eq!(
            fresh_for(checked, Some(checked - Duration::hours(2))),
            Duration::minutes(30)
        );
        assert_eq!(
            fresh_for(checked, Some(checked - Duration::days(3))),
            MAX_FRESH
        );
    }

    #[test]
    fn a_payload_for_another_uuid_is_rejected() {
        let uuid = "8142bd741f604dab9bd9fff68da88c6e";
        let other = json!({"uuid": "8a3224705e894270a2b7cbc197c242ba"});
        let dashed = json!({"uuid": "8142BD74-1F60-4DAB-9BD9-FFF68DA88C6E"});
        assert!(belongs_to_another_player(uuid, &other));
        assert!(!belongs_to_another_player(uuid, &json!({"uuid": uuid})));
        assert!(!belongs_to_another_player(uuid, &json!({"kills": 1})));
        assert!(!belongs_to_another_player(uuid, &dashed));
    }

    #[tokio::test]
    async fn stored_snapshots_count_as_first_or_changed_and_unchanged_ones_do_not() {
        let Some((pool, mut redis)) = test_stores().await else {
            return;
        };
        let at: DateTime<Utc> = SAMPLE_INSTANT.parse().unwrap();
        let slot = SNAPSHOT_HISTORY.slot(at);
        let () = redis.del(&slot.key).await.unwrap();
        let uuid = format!("{:032x}", Utc::now().timestamp_nanos_opt().unwrap());
        let repo = CacheRepository::new(&pool);

        for data in [
            json!({"kills": 1}),
            json!({"kills": 2}),
            json!({"kills": 2}),
        ] {
            let stored = repo
                .store_snapshot(&uuid, &data, None, Some(SNAPSHOT_SOURCE), None)
                .await
                .unwrap();
            count_snapshot(&mut redis, &stored, at).await.unwrap();
        }

        let counts: HashMap<String, i64> = redis.hgetall(&slot.key).await.unwrap();
        let () = redis.del(&slot.key).await.unwrap();
        forget_player(&pool, &uuid).await;
        assert_eq!(
            counts,
            HashMap::from([("f9".to_string(), 1), ("d9".to_string(), 1)])
        );
    }

    #[test]
    fn parses_cache_ages() {
        assert_eq!(parse_cache_age("90").unwrap(), Duration::seconds(90));
        assert_eq!(parse_cache_age("30s").unwrap(), Duration::seconds(30));
        assert_eq!(parse_cache_age("5m").unwrap(), Duration::minutes(5));
        assert_eq!(parse_cache_age(" 1h ").unwrap(), Duration::hours(1));
        assert_eq!(parse_cache_age("2d").unwrap(), Duration::days(2));
    }

    #[test]
    fn rejects_malformed_cache_ages_without_panicking() {
        for raw in [
            "",
            "s",
            "-1",
            "-1h",
            "1w",
            "1.5h",
            "5\u{e4}",
            "\u{e4}",
            "5\u{1f600}",
        ] {
            assert!(parse_cache_age(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn caps_huge_cache_ages() {
        for raw in [
            "9223372036854775807",
            "9223372036854775807s",
            "99999999999999d",
        ] {
            assert_eq!(parse_cache_age(raw).unwrap(), MAX_CACHE_AGE, "{raw:?}");
        }
    }
}
