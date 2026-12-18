use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use clients::{
    HypixelBudget, NAME_LOOKUP_BUDGET_PREFIX, NAME_LOOKUP_WINDOW_SECS, NAME_LOOKUPS_PER_WINDOW,
    PENALTY_KEY_PATTERN,
};
use coral_redis::{LIMIT_WINDOW_SECS, RedisPool};
use redis::aio::ConnectionManager;
use serde::Serialize;

use super::Failures;
use super::signals::fixed_window;
use crate::error::{AdminError, Context};
use crate::serde_ts;
use crate::traffic::upstream::capacity;

/// Mirrors `BACKOFF_PREFIX` and the scopes `DiscordResolver` backs off in coral-api's discord module.
pub const DISCORD_BACKOFF_PREFIX: &str = "cache:discord:backoff:";
pub const DISCORD_SCOPES: [&str; 3] = ["global", "guild_member", "user"];
/// Mirrors the shared Discord bearer lookup limit in coral-api's Starfish routes.
pub const BEARER_LOOKUP_LIMITER: &str = "sf:bearer-lookup:all";
pub const BEARER_LOOKUPS_PER_WINDOW: i64 = 2_000;

const SCAN_COUNT: usize = 5_000;
const MAX_SCAN_STEPS: usize = 40;
const BUCKET_CHARS: usize = 8;
const NO_KEY: i64 = -2;

#[derive(Debug, Serialize)]
pub struct Budgets {
    pub hypixel: Option<HypixelStatus>,
    pub mojang: Option<WindowBudget>,
    pub discord: Option<Vec<Backoff>>,
    pub starfish_bearer: Option<WindowBudget>,
    pub failures: Failures,
    #[serde(serialize_with = "serde_ts::micros")]
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct HypixelStatus {
    pub capacity: Option<HypixelBudget>,
    pub penalties: Vec<Penalty>,
    /// False when the key scan stopped early, so a penalty may exist unseen.
    pub scanned_all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Penalty {
    pub bucket: String,
    pub ttl_s: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WindowBudget {
    pub used: i64,
    pub limit: i64,
    pub window_s: i64,
    pub resets_in_s: Option<i64>,
    pub previous: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Backoff {
    pub scope: &'static str,
    pub ttl_s: Option<i64>,
}

pub async fn budgets(redis: &RedisPool, now: DateTime<Utc>) -> Budgets {
    let (hypixel, mojang, discord, bearer) = tokio::join!(
        hypixel(redis),
        mojang(redis.connection(), now),
        discord(redis.connection()),
        bearer_lookups(redis.connection(), now),
    );
    let mut failures = Failures::default();
    Budgets {
        hypixel: failures.read("hypixel", hypixel),
        mojang: failures.read("mojang", mojang),
        discord: failures.read("discord", discord),
        starfish_bearer: failures.read("starfish bearer lookups", bearer),
        failures,
        generated_at: now,
    }
}

async fn hypixel(redis: &RedisPool) -> Result<HypixelStatus, AdminError> {
    let (capacity, (penalties, scanned_all)) =
        tokio::try_join!(capacity(redis), penalties(redis.connection()))?;
    Ok(HypixelStatus {
        capacity,
        penalties,
        scanned_all,
    })
}

/// Penalty keys are named by a hash of the Hypixel key, which the admin never holds,
/// so they are found by a SCAN that stops after a bounded number of steps.
async fn penalties(mut conn: ConnectionManager) -> Result<(Vec<Penalty>, bool), AdminError> {
    let mut keys = BTreeSet::new();
    let mut cursor: u64 = 0;
    let mut scanned_all = false;
    for _ in 0..MAX_SCAN_STEPS {
        let (next, found): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(PENALTY_KEY_PATTERN)
            .arg("COUNT")
            .arg(SCAN_COUNT)
            .query_async(&mut conn)
            .await
            .context("scan for Hypixel penalties")?;
        keys.extend(found);
        cursor = next;
        if cursor == 0 {
            scanned_all = true;
            break;
        }
    }
    let keys: Vec<String> = keys.into_iter().collect();
    let ttls = ttls(&mut conn, &keys)
        .await
        .context("read the Hypixel penalty TTLs")?;
    let penalties = keys
        .iter()
        .zip(ttls)
        .filter(|(_, ttl)| *ttl != NO_KEY)
        .map(|(key, ttl_s)| Penalty {
            bucket: penalty_bucket(key),
            ttl_s,
        })
        .collect();
    Ok((penalties, scanned_all))
}

fn penalty_bucket(key: &str) -> String {
    let (head, tail) = PENALTY_KEY_PATTERN
        .split_once('*')
        .expect("the penalty pattern has one wildcard");
    let id = key
        .strip_prefix(head)
        .and_then(|rest| rest.strip_suffix(tail))
        .unwrap_or(key);
    id.chars().take(BUCKET_CHARS).collect()
}

async fn mojang(
    mut conn: ConnectionManager,
    now: DateTime<Utc>,
) -> Result<WindowBudget, AdminError> {
    let window = fixed_window(now.timestamp(), NAME_LOOKUP_WINDOW_SECS);
    let (used, previous): (Option<i64>, Option<i64>) = redis::pipe()
        .get(name_lookup_key(window.index))
        .get(name_lookup_key(window.index - 1))
        .query_async(&mut conn)
        .await
        .context("read the Mojang name lookup budget")?;
    Ok(WindowBudget {
        used: used.unwrap_or_default(),
        limit: NAME_LOOKUPS_PER_WINDOW,
        window_s: NAME_LOOKUP_WINDOW_SECS,
        resets_in_s: Some(window.resets_in_s),
        previous: Some(previous.unwrap_or_default()),
    })
}

pub fn name_lookup_key(window: i64) -> String {
    format!("{NAME_LOOKUP_BUDGET_PREFIX}{window}")
}

async fn discord(mut conn: ConnectionManager) -> Result<Vec<Backoff>, AdminError> {
    let keys: Vec<String> = DISCORD_SCOPES
        .iter()
        .map(|scope| format!("{DISCORD_BACKOFF_PREFIX}{scope}"))
        .collect();
    let ttls = ttls(&mut conn, &keys)
        .await
        .context("read the Discord backoffs")?;
    Ok(DISCORD_SCOPES
        .into_iter()
        .zip(ttls)
        .map(|(scope, ttl)| Backoff {
            scope,
            ttl_s: live_ttl(ttl),
        })
        .collect())
}

/// The limiter keeps one sorted-set member per call, scored by its unix second.
async fn bearer_lookups(
    mut conn: ConnectionManager,
    now: DateTime<Utc>,
) -> Result<WindowBudget, AdminError> {
    let since = now.timestamp() - LIMIT_WINDOW_SECS;
    let used: i64 = redis::cmd("ZCOUNT")
        .arg(coral_redis::key(BEARER_LOOKUP_LIMITER))
        .arg(format!("({since}"))
        .arg("+inf")
        .query_async(&mut conn)
        .await
        .context("count the Starfish bearer lookups")?;
    Ok(WindowBudget {
        used,
        limit: BEARER_LOOKUPS_PER_WINDOW,
        window_s: LIMIT_WINDOW_SECS,
        resets_in_s: None,
        previous: None,
    })
}

async fn ttls(conn: &mut ConnectionManager, keys: &[String]) -> redis::RedisResult<Vec<i64>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for key in keys {
        pipe.ttl(key);
    }
    pipe.query_async(conn).await
}

/// TTL answers -2 for a missing key and -1 for one without expiry; only a counting-down key is live.
fn live_ttl(ttl: i64) -> Option<i64> {
    (ttl > 0).then_some(ttl)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn penalty_buckets_are_the_short_hash_between_prefix_and_suffix() {
        assert_eq!(penalty_bucket("hp:rl:0123456789abcdef:penalty"), "01234567");
        assert_eq!(penalty_bucket("odd"), "odd");
    }

    #[test]
    fn name_lookup_keys_follow_the_mojang_client() {
        assert_eq!(name_lookup_key(10), "mj:budget:names:10");
    }

    #[test]
    fn only_counting_down_keys_are_live_backoffs() {
        assert_eq!(live_ttl(-2), None);
        assert_eq!(live_ttl(-1), None);
        assert_eq!(live_ttl(0), None);
        assert_eq!(live_ttl(12), Some(12));
    }

    #[test]
    fn the_bearer_limiter_key_carries_the_shared_prefix() {
        assert_eq!(
            coral_redis::key(BEARER_LOOKUP_LIMITER),
            "ratelimit:sf:bearer-lookup:all"
        );
    }
}
