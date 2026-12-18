use std::sync::LazyLock;

use chrono::{DateTime, TimeDelta, Utc};
use coral_redis::RedisPool;
use reqlog::{KeyKind, Service};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

use super::Failures;
use super::signals::{
    INVALID_KEY_PREFIX, agent_pattern, is_failing, is_loud, is_throttled, network_limit_key, share,
    suspicious_words,
};
use crate::error::{AdminError, Context};
use crate::refs::EntityRef;
use crate::serde_ts;
use crate::traffic::caller::{CALLER_IDENTITY_JOINS, CallerKey};
use crate::traffic::range::RangeBounds;

pub const TOP_CALLERS: i64 = 25;
pub const TOP_NETWORKS: i64 = 25;
pub const TOP_AGENTS: i64 = 50;
pub const TOP_UPLOADS: i64 = 50;

const REQUEST_TIMEOUT: i16 = 408;
const PAYLOAD_TOO_LARGE: i16 = 413;

/// The client network: an IPv6 /64, or the IPv4 address (IPv4-mapped ones included).
const NETWORK: &str = "CASE WHEN NOT pg_input_is_valid(l.ip, 'inet') THEN NULL \
     WHEN family(l.ip::inet) = 6 AND NOT l.ip::inet << '::ffff:0:0/96'::inet \
     THEN network(set_masklen(l.ip::inet, 64))::text \
     ELSE host(l.ip::inet) END";
/// Our own services are told apart by user agent, like the caller rollup.
const PRODUCT: &str =
    "CASE WHEN l.key_kind = 'internal' THEN btrim(split_part(l.user_agent, '/', 1)) END";
/// Members are named by their account, sessions by their actor, and anonymous or bad keys
/// collapse into one caller per kind, as in the caller rollup.
const KEY_PREFIX: &str = "CASE WHEN l.member_id IS NULL \
     AND l.key_kind NOT IN ('none', 'invalid', 'session', 'internal') THEN l.key_prefix END";
const STATUS: &str = "coalesce(l.outcome_status, l.status)";
const ANONYMOUS_KINDS: &str = "('none', 'invalid', 'unverified')";
const CALLER_GROUP: &str = "l.key_kind, l.member_id, l.actor_id";
const IDENTITY_COLUMNS: &str =
    "grouped.*, requester.discord_id AS member_discord_id, acting.id AS actor_member_id";

static CALLERS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH grouped AS (
  SELECT {CALLER_GROUP}, {KEY_PREFIX} AS key_prefix, {PRODUCT} AS product,
         count(*) AS requests,
         count(*) FILTER (WHERE {STATUS} >= 400 AND {STATUS} <> 429) AS errors,
         count(*) FILTER (WHERE {STATUS} = 429) AS rate_limited,
         count(DISTINCT l.user_agent) AS agents,
         max(l.ts) AS last_seen,
         (sum(count(*)) OVER ())::bigint AS total
  FROM api_request_log l
  WHERE l.ts >= $1 AND l.ts < $2
  GROUP BY 1, 2, 3, 4, 5
  ORDER BY requests DESC
  LIMIT $3
)
SELECT {IDENTITY_COLUMNS} FROM grouped {CALLER_IDENTITY_JOINS}
ORDER BY grouped.requests DESC"
    )
});

static NETWORKS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH grouped AS (
  SELECT {NETWORK} AS network,
         count(*) AS requests,
         count(DISTINCT l.ip) AS addresses,
         count(*) FILTER (WHERE l.key_kind IN {ANONYMOUS_KINDS}) AS anonymous,
         count(*) FILTER (WHERE l.key_kind = 'invalid') AS invalid_keys,
         count(*) FILTER (WHERE l.key_kind = 'internal') AS internal,
         count(*) FILTER (WHERE {STATUS} = 429) AS rate_limited,
         count(*) FILTER (WHERE {STATUS} >= 400 AND {STATUS} <> 429) AS errors,
         count(DISTINCT ({CALLER_GROUP})) AS callers,
         mode() WITHIN GROUP (ORDER BY l.ip) AS top_ip,
         mode() WITHIN GROUP (ORDER BY l.user_agent) AS top_agent,
         mode() WITHIN GROUP (ORDER BY l.member_id) AS top_member,
         max(l.ts) AS last_seen,
         (sum(count(*)) OVER ())::bigint AS total
  FROM api_request_log l
  WHERE l.ts >= $1 AND l.ts < $2
  GROUP BY 1
  ORDER BY requests DESC
  LIMIT $3
)
SELECT grouped.*, top.discord_id AS top_member_discord_id
FROM grouped LEFT JOIN members top ON top.id = grouped.top_member
ORDER BY grouped.requests DESC"
    )
});

static AGENTS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH grouped AS (
  SELECT l.user_agent, {CALLER_GROUP}, {KEY_PREFIX} AS key_prefix, {PRODUCT} AS product,
         count(*) AS requests,
         count(*) FILTER (WHERE {STATUS} >= 400) AS failures,
         count(DISTINCT {NETWORK}) AS networks,
         max(l.ts) AS last_seen
  FROM api_request_log l
  WHERE l.ts >= $1 AND l.ts < $2 AND l.user_agent ~* $3
  GROUP BY 1, 2, 3, 4, 5, 6
  ORDER BY requests DESC
  LIMIT $4
)
SELECT {IDENTITY_COLUMNS} FROM grouped {CALLER_IDENTITY_JOINS}
ORDER BY grouped.requests DESC"
    )
});

static UPLOADS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH grouped AS (
  SELECT {NETWORK} AS network, {CALLER_GROUP}, {KEY_PREFIX} AS key_prefix, {PRODUCT} AS product,
         count(*) FILTER (WHERE l.status = {REQUEST_TIMEOUT}) AS stalled,
         count(*) FILTER (WHERE l.status = {PAYLOAD_TOO_LARGE}) AS oversized,
         max(l.ts) AS last_seen
  FROM api_request_log l
  WHERE l.status IN ({REQUEST_TIMEOUT}, {PAYLOAD_TOO_LARGE}) AND l.ts >= $1 AND l.ts < $2
  GROUP BY 1, 2, 3, 4, 5, 6
  ORDER BY count(*) DESC
  LIMIT $3
)
SELECT {IDENTITY_COLUMNS} FROM grouped {CALLER_IDENTITY_JOINS}
ORDER BY grouped.stalled + grouped.oversized DESC"
    )
});

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum AbuseWindow {
    #[default]
    #[serde(rename = "15m")]
    Quarter,
    #[serde(rename = "1h")]
    Hour,
}

impl AbuseWindow {
    pub fn length(self) -> TimeDelta {
        match self {
            Self::Quarter => TimeDelta::minutes(15),
            Self::Hour => TimeDelta::hours(1),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Abuse {
    pub window: AbuseWindow,
    #[serde(flatten)]
    pub range: RangeBounds,
    pub total: Option<i64>,
    pub callers: Option<Vec<CallerSignal>>,
    pub networks: Option<Vec<NetworkSignal>>,
    pub agents: Option<Vec<AgentSignal>>,
    pub uploads: Option<Vec<UploadSignal>>,
    pub failures: Failures,
    #[serde(serialize_with = "serde_ts::micros")]
    pub generated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Caller {
    pub requester: EntityRef,
    pub actor: Option<EntityRef>,
    pub key_kind: KeyKind,
    pub key_prefix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallerSignal {
    #[serde(flatten)]
    pub caller: Caller,
    pub requests: i64,
    pub errors: i64,
    pub rate_limited: i64,
    pub agents: i64,
    pub share: f64,
    pub failure_rate: f64,
    pub loud: bool,
    pub failing: bool,
    #[serde(serialize_with = "serde_ts::micros")]
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NetworkSignal {
    pub network: Option<String>,
    pub top_ip: Option<String>,
    pub addresses: i64,
    pub requests: i64,
    pub share: f64,
    pub anonymous: i64,
    pub invalid_keys: i64,
    pub rate_limited: i64,
    pub errors: i64,
    pub callers: i64,
    pub top_agent: Option<String>,
    pub top_member: Option<EntityRef>,
    /// Invalid keys this network sent in the limiter's current window, when Redis answered.
    pub invalid_strikes: Option<i64>,
    pub throttled: bool,
    pub loud: bool,
    #[serde(serialize_with = "serde_ts::micros")]
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentSignal {
    pub user_agent: String,
    pub words: Vec<&'static str>,
    #[serde(flatten)]
    pub caller: Caller,
    pub requests: i64,
    pub failures: i64,
    pub networks: i64,
    #[serde(serialize_with = "serde_ts::micros")]
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadSignal {
    pub network: Option<String>,
    #[serde(flatten)]
    pub caller: Caller,
    pub stalled: i64,
    pub oversized: i64,
    #[serde(serialize_with = "serde_ts::micros")]
    pub last_seen: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
struct RawCaller {
    key_kind: Option<String>,
    member_id: Option<i64>,
    actor_id: Option<i64>,
    key_prefix: Option<String>,
    product: Option<String>,
    member_discord_id: Option<i64>,
    actor_member_id: Option<i64>,
}

#[derive(Debug, FromRow)]
struct CallerRow {
    #[sqlx(flatten)]
    caller: RawCaller,
    requests: i64,
    errors: i64,
    rate_limited: i64,
    agents: i64,
    last_seen: DateTime<Utc>,
    total: i64,
}

#[derive(Debug, FromRow)]
struct NetworkRow {
    network: Option<String>,
    requests: i64,
    addresses: i64,
    anonymous: i64,
    invalid_keys: i64,
    internal: i64,
    rate_limited: i64,
    errors: i64,
    callers: i64,
    top_ip: Option<String>,
    top_agent: Option<String>,
    top_member: Option<i64>,
    top_member_discord_id: Option<i64>,
    last_seen: DateTime<Utc>,
    total: i64,
}

#[derive(Debug, FromRow)]
struct AgentRow {
    user_agent: String,
    #[sqlx(flatten)]
    caller: RawCaller,
    requests: i64,
    failures: i64,
    networks: i64,
    last_seen: DateTime<Utc>,
}

#[derive(Debug, FromRow)]
struct UploadRow {
    network: Option<String>,
    #[sqlx(flatten)]
    caller: RawCaller,
    stalled: i64,
    oversized: i64,
    last_seen: DateTime<Utc>,
}

pub async fn abuse(
    pool: &PgPool,
    redis: &RedisPool,
    window: AbuseWindow,
    now: DateTime<Utc>,
) -> Abuse {
    let from = now - window.length();
    let (callers, networks, agents, uploads) = tokio::join!(
        callers(pool, from, now),
        networks(pool, from, now),
        agents(pool, from, now),
        uploads(pool, from, now),
    );
    let mut failures = Failures::default();
    let callers = failures.read("callers", callers);
    let mut networks = failures.read("networks", networks);
    if let Some(networks) = networks.as_mut() {
        failures.read(
            "invalid-key throttle",
            mark_throttled(redis, networks).await,
        );
    }
    let total = callers
        .as_ref()
        .map(|(_, total)| *total)
        .or_else(|| networks.as_ref().map(|(_, total)| *total));
    Abuse {
        window,
        range: RangeBounds { from, to: now },
        total,
        callers: callers.map(|(callers, _)| callers),
        networks: networks.map(|(networks, _)| networks),
        agents: failures.read("user agents", agents),
        uploads: failures.read("uploads", uploads),
        failures,
        generated_at: now,
    }
}

pub(super) async fn callers(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<(Vec<CallerSignal>, i64), AdminError> {
    let rows: Vec<CallerRow> = sqlx::query_as(&CALLERS_SQL)
        .bind(from)
        .bind(to)
        .bind(TOP_CALLERS)
        .fetch_all(pool)
        .await
        .context("rank the recent callers")?;
    let total = rows.first().map_or(0, |row| row.total);
    Ok((
        rows.into_iter()
            .map(|row| caller_signal(row, total))
            .collect(),
        total,
    ))
}

fn caller_signal(row: CallerRow, total: i64) -> CallerSignal {
    let caller = row.caller.caller();
    let failures = row.errors + row.rate_limited;
    CallerSignal {
        share: share(row.requests, total),
        failure_rate: share(failures, row.requests),
        loud: is_loud(row.requests, total, Some(caller.key_kind)),
        failing: is_failing(row.requests, failures),
        caller,
        requests: row.requests,
        errors: row.errors,
        rate_limited: row.rate_limited,
        agents: row.agents,
        last_seen: row.last_seen,
    }
}

pub(super) async fn networks(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<(Vec<NetworkSignal>, i64), AdminError> {
    let rows: Vec<NetworkRow> = sqlx::query_as(&NETWORKS_SQL)
        .bind(from)
        .bind(to)
        .bind(TOP_NETWORKS)
        .fetch_all(pool)
        .await
        .context("rank the recent client networks")?;
    let total = rows.first().map_or(0, |row| row.total);
    Ok((
        rows.into_iter()
            .map(|row| network_signal(row, total))
            .collect(),
        total,
    ))
}

fn network_signal(row: NetworkRow, total: i64) -> NetworkSignal {
    let top_member = match (row.top_member, row.top_member_discord_id) {
        (Some(member_id), Some(discord_id)) => Some(EntityRef::Account {
            discord_id,
            member_id: Some(member_id),
        }),
        _ => None,
    };
    NetworkSignal {
        share: share(row.requests, total),
        loud: is_loud(row.requests - row.internal, total, None),
        network: row.network,
        top_ip: row.top_ip,
        addresses: row.addresses,
        requests: row.requests,
        anonymous: row.anonymous,
        invalid_keys: row.invalid_keys,
        rate_limited: row.rate_limited,
        errors: row.errors,
        callers: row.callers,
        top_agent: row.top_agent,
        top_member,
        invalid_strikes: None,
        throttled: false,
        last_seen: row.last_seen,
    }
}

async fn mark_throttled(
    redis: &RedisPool,
    networks: &mut (Vec<NetworkSignal>, i64),
) -> Result<(), AdminError> {
    let buckets: Vec<(usize, String)> = networks
        .0
        .iter()
        .enumerate()
        .filter_map(|(index, network)| {
            let key = network_limit_key(network.network.as_deref()?)?;
            Some((index, format!("{INVALID_KEY_PREFIX}{key}")))
        })
        .collect();
    if buckets.is_empty() {
        return Ok(());
    }
    let mut pipe = redis::pipe();
    for (_, key) in &buckets {
        pipe.get(key);
    }
    let counts: Vec<Option<i64>> = pipe
        .query_async(&mut redis.connection())
        .await
        .context("read the invalid-key throttle")?;
    for ((index, _), count) in buckets.into_iter().zip(counts) {
        let strikes = count.unwrap_or_default();
        let network = &mut networks.0[index];
        network.invalid_strikes = Some(strikes);
        network.throttled = is_throttled(strikes);
    }
    Ok(())
}

pub(super) async fn agents(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<AgentSignal>, AdminError> {
    let rows: Vec<AgentRow> = sqlx::query_as(&AGENTS_SQL)
        .bind(from)
        .bind(to)
        .bind(agent_pattern())
        .bind(TOP_AGENTS)
        .fetch_all(pool)
        .await
        .context("find suspicious user agents")?;
    Ok(rows
        .into_iter()
        .map(|row| AgentSignal {
            words: suspicious_words(&row.user_agent),
            caller: row.caller.caller(),
            user_agent: row.user_agent,
            requests: row.requests,
            failures: row.failures,
            networks: row.networks,
            last_seen: row.last_seen,
        })
        .collect())
}

pub(super) async fn uploads(
    pool: &PgPool,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<UploadSignal>, AdminError> {
    let rows: Vec<UploadRow> = sqlx::query_as(&UPLOADS_SQL)
        .bind(from)
        .bind(to)
        .bind(TOP_UPLOADS)
        .fetch_all(pool)
        .await
        .context("find stalled and oversized uploads")?;
    Ok(rows
        .into_iter()
        .map(|row| UploadSignal {
            network: row.network,
            caller: row.caller.caller(),
            stalled: row.stalled,
            oversized: row.oversized,
            last_seen: row.last_seen,
        })
        .collect())
}

impl RawCaller {
    fn caller(&self) -> Caller {
        let key_kind = self
            .key_kind
            .as_deref()
            .and_then(KeyKind::from_label)
            .unwrap_or(KeyKind::Legacy);
        let key = CallerKey {
            key_kind: key_kind.code(),
            member_id: self.member_id,
            member_discord_id: self.member_discord_id,
            actor_id: self.actor_id,
            actor_member_id: self.actor_member_id,
            key_prefix: self.key_prefix.clone(),
            service: Service::from_user_agent(self.product.as_deref()).code(),
        };
        Caller {
            requester: key.requester(),
            actor: key.actor(),
            key_kind,
            key_prefix: self.key_prefix.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 18, 21, 0, 0).unwrap()
    }

    fn raw(kind: &str) -> RawCaller {
        RawCaller {
            key_kind: Some(kind.into()),
            member_id: None,
            actor_id: None,
            key_prefix: None,
            product: None,
            member_discord_id: None,
            actor_member_id: None,
        }
    }

    #[test]
    fn windows_parse_their_wire_names_and_default_to_fifteen_minutes() {
        let hour: AbuseWindow = serde_json::from_str(r#""1h""#).unwrap();
        assert_eq!(hour.length(), TimeDelta::hours(1));
        assert_eq!(AbuseWindow::default().length(), TimeDelta::minutes(15));
        assert!(serde_json::from_str::<AbuseWindow>(r#""24h""#).is_err());
    }

    #[test]
    fn raw_callers_read_their_kind_label_and_service() {
        let bot = RawCaller {
            product: Some("coral-bot".into()),
            ..raw("internal")
        };
        assert_eq!(
            bot.caller().requester,
            EntityRef::Internal {
                service: Service::Bot
            }
        );
        let member = RawCaller {
            member_id: Some(7),
            member_discord_id: Some(70),
            ..raw("personal")
        };
        assert_eq!(
            member.caller().requester,
            EntityRef::Account {
                discord_id: 70,
                member_id: Some(7)
            }
        );
        assert_eq!(raw("invalid").caller().requester, EntityRef::Anonymous);
        assert_eq!(raw("nonsense").caller().key_kind, KeyKind::Legacy);
    }

    #[test]
    fn caller_flags_follow_share_and_failure_rate() {
        let row = |kind: &str, requests, errors, rate_limited| CallerRow {
            caller: raw(kind),
            requests,
            errors,
            rate_limited,
            agents: 1,
            last_seen: at(),
            total: 1_000,
        };
        let abuser = caller_signal(row("unverified", 400, 150, 150), 1_000);
        assert!(abuser.loud && abuser.failing);
        assert!((abuser.share - 0.4).abs() < f64::EPSILON);
        assert!((abuser.failure_rate - 0.75).abs() < f64::EPSILON);
        let bot = caller_signal(row("internal", 600, 0, 0), 1_000);
        assert!(!bot.loud && !bot.failing);
        let quiet = caller_signal(row("personal", 50, 10, 0), 1_000);
        assert!(!quiet.loud && !quiet.failing);
    }

    #[test]
    fn the_queries_filter_the_log_by_time_first() {
        for sql in [&*CALLERS_SQL, &*NETWORKS_SQL, &*AGENTS_SQL, &*UPLOADS_SQL] {
            assert!(sql.contains("l.ts >= $1 AND l.ts < $2"), "{sql}");
            assert!(sql.contains("LIMIT $"), "{sql}");
        }
        assert!(UPLOADS_SQL.contains("l.status IN (408, 413)"));
    }
}
