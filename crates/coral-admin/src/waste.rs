use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use coral_redis::RedisPool;
use coral_redis::hypixel_calls::{self, Calls};
use coral_redis::waste::{
    self, ALLOWANCE, CHARGE_DAYS, PEAK_DAYS, REFILL_PER_DAY, Reason, Tally, block_length,
};
use futures_util::future::try_join_all;
use reqlog::KeyKind;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::{AdminError, Context};
use crate::refs::EntityRef;
use crate::serde_ts;

const CALLER_KINDS: [KeyKind; 4] = [
    KeyKind::Personal,
    KeyKind::Developer,
    KeyKind::Session,
    KeyKind::Minecraft,
];
const TOP_CALLERS: usize = 15;
const TOP_PLAYERS: usize = 10;
const TOP_CLIENTS: usize = 20;
const AT_RISK_SHARE: f64 = 0.5;

type ClientKey = (Option<String>, Option<String>);

#[derive(Debug, Serialize)]
pub struct WasteStanding {
    allowance: f64,
    refill_per_day: f64,
    #[serde(flatten)]
    usage: Usage,
}

#[derive(Debug, Default, Serialize)]
pub struct Usage {
    spent: f64,
    peak_spent: f64,
    peak_days: u64,
    strikes: i64,
    #[serde(serialize_with = "serde_ts::micros_opt")]
    blocked_until: Option<DateTime<Utc>>,
    hypixel_calls: Vec<KindCalls>,
    charges: Charges,
}

#[derive(Debug, Default, Serialize)]
pub struct Charges {
    days: u64,
    total: i64,
    reasons: Vec<ReasonCharges>,
    clients: Vec<ClientCharges>,
    players: Vec<PlayerCharges>,
    distinct_players: usize,
}

#[derive(Debug, Serialize)]
pub struct ReasonCharges {
    reason: &'static str,
    charges: i64,
}

#[derive(Debug, Serialize)]
pub struct ClientCharges {
    route: Option<String>,
    user_agent: Option<String>,
    charges: i64,
}

#[derive(Debug, Serialize)]
pub struct PlayerCharges {
    player: EntityRef,
    charges: i64,
}

#[derive(Debug, Serialize)]
pub struct WasteCharges {
    days: u64,
    reasons: Vec<ReasonTotals>,
    clients: Vec<ClientTotals>,
}

#[derive(Debug, Serialize)]
pub struct ReasonTotals {
    reason: &'static str,
    today: i64,
    week: i64,
    keys: usize,
}

#[derive(Debug, Serialize)]
pub struct ClientTotals {
    route: Option<String>,
    user_agent: Option<String>,
    charges: i64,
    keys: usize,
    blocked_keys: usize,
}

#[derive(Debug, Serialize)]
pub struct AtRisk {
    allowance: f64,
    refill_per_day: f64,
    share: f64,
    keys: Vec<RiskyKey>,
}

#[derive(Debug, Serialize)]
pub struct RiskyKey {
    account: EntityRef,
    spent: f64,
    strikes: i64,
    next_block_days: i64,
}

#[derive(Debug, Serialize)]
pub struct KindCalls {
    kind: KeyKind,
    today: i64,
    week: i64,
}

#[derive(Debug, Serialize)]
pub struct HypixelCallers {
    kinds: Vec<KindCallers>,
}

#[derive(Debug, Serialize)]
pub struct KindCallers {
    kind: KeyKind,
    callers: Vec<Caller>,
}

#[derive(Debug, Serialize)]
pub struct Caller {
    account: EntityRef,
    today: i64,
    week: i64,
}

#[derive(Debug, Serialize)]
pub struct WastePeaks {
    allowance: f64,
    days: u64,
    peaks: Vec<f64>,
}

pub async fn standing(
    redis: &RedisPool,
    member_id: Option<i64>,
    now: DateTime<Utc>,
) -> Result<WasteStanding, AdminError> {
    let usage = match member_id {
        Some(member_id) => usage_of(redis, member_id, now).await?,
        None => Usage::default(),
    };
    Ok(WasteStanding {
        allowance: ALLOWANCE,
        refill_per_day: REFILL_PER_DAY,
        usage,
    })
}

pub async fn discord_ids(pool: &PgPool, members: &[i64]) -> Result<HashMap<i64, i64>, AdminError> {
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT id, discord_id FROM members WHERE id = ANY($1)")
            .bind(members)
            .fetch_all(pool)
            .await
            .context("find the accounts of keys spending their waste allowance")?;
    Ok(rows.into_iter().collect())
}

pub async fn hypixel_callers(
    pool: &PgPool,
    redis: &RedisPool,
    now: DateTime<Utc>,
) -> Result<HypixelCallers, AdminError> {
    let ranked = try_join_all(CALLER_KINDS.map(|kind| async move {
        hypixel_calls::top(&mut redis.connection(), kind.label(), now, TOP_CALLERS)
            .await
            .context("rank the keys making Hypixel calls")
            .map(|ranked| (kind, ranked))
    }))
    .await?;
    let members: Vec<i64> = ranked
        .iter()
        .flat_map(|(_, ranked)| ranked.iter().map(|(member, _)| *member))
        .collect();
    let discord = discord_ids(pool, &members).await?;
    let kinds = ranked
        .into_iter()
        .map(|(kind, ranked)| KindCallers {
            kind,
            callers: ranked
                .into_iter()
                .filter_map(|(member_id, calls)| {
                    Some(Caller {
                        account: EntityRef::Account {
                            discord_id: *discord.get(&member_id)?,
                            member_id: Some(member_id),
                        },
                        today: calls.today,
                        week: calls.week,
                    })
                })
                .collect(),
        })
        .collect();
    Ok(HypixelCallers { kinds })
}

pub async fn waste_peaks(redis: &RedisPool, now: DateTime<Utc>) -> Result<WastePeaks, AdminError> {
    let mut peaks: Vec<f64> = waste::peaks(&mut redis.connection(), now)
        .await
        .context("read the waste allowance peaks")?
        .into_values()
        .collect();
    peaks.sort_by(f64::total_cmp);
    Ok(WastePeaks {
        allowance: ALLOWANCE,
        days: PEAK_DAYS,
        peaks,
    })
}

pub async fn charges_of(
    redis: &RedisPool,
    member_id: i64,
    end: DateTime<Utc>,
    days: u64,
) -> Result<Charges, AdminError> {
    let mut conn = redis.connection();
    let tallies = waste::member_tallies(&mut conn, member_id, end, days)
        .await
        .context("read the key's waste charges")?;
    let players = waste::charged_players(&mut conn, member_id, end, days)
        .await
        .context("read the players behind the key's waste charges")?;
    Ok(summarize(days, &tallies, &players))
}

fn summarize(days: u64, tallies: &[Tally], players: &[(String, i64)]) -> Charges {
    let reasons = Reason::ALL
        .into_iter()
        .map(|reason| ReasonCharges {
            reason: reason.label(),
            charges: tallies
                .iter()
                .filter(|tally| tally.reason == reason)
                .map(|tally| tally.charges)
                .sum(),
        })
        .filter(|reason| reason.charges > 0)
        .collect();
    let mut clients: HashMap<ClientKey, i64> = HashMap::new();
    for tally in tallies {
        *clients
            .entry((tally.route.clone(), tally.user_agent.clone()))
            .or_insert(0) += tally.charges;
    }
    let mut clients: Vec<ClientCharges> = clients
        .into_iter()
        .map(|((route, user_agent), charges)| ClientCharges {
            route,
            user_agent,
            charges,
        })
        .collect();
    clients.sort_by_key(|client| Reverse(client.charges));
    Charges {
        days,
        total: tallies.iter().map(|tally| tally.charges).sum(),
        reasons,
        clients,
        players: players
            .iter()
            .take(TOP_PLAYERS)
            .filter_map(|(player, charges)| {
                Some(PlayerCharges {
                    player: EntityRef::Player {
                        uuid: Uuid::try_parse(player).ok()?,
                    },
                    charges: *charges,
                })
            })
            .collect(),
        distinct_players: players.len(),
    }
}

pub async fn waste_charges(
    redis: &RedisPool,
    now: DateTime<Utc>,
) -> Result<WasteCharges, AdminError> {
    let mut conn = redis.connection();
    let today = waste::tallies(&mut conn, now, 1)
        .await
        .context("read today's waste charges")?;
    let week = waste::tallies(&mut conn, now, CHARGE_DAYS)
        .await
        .context("read the week's waste charges")?;
    let blocked: HashSet<i64> = waste::blocks(&mut conn)
        .await
        .context("read the keys blocked for wasting Hypixel calls")?
        .into_iter()
        .map(|block| block.member_id)
        .collect();
    Ok(WasteCharges {
        days: CHARGE_DAYS,
        reasons: reason_totals(&today, &week),
        clients: client_totals(&week, &blocked),
    })
}

fn reason_totals(today: &[Tally], week: &[Tally]) -> Vec<ReasonTotals> {
    let sum = |tallies: &[Tally], reason: Reason| -> i64 {
        tallies
            .iter()
            .filter(|tally| tally.reason == reason)
            .map(|tally| tally.charges)
            .sum()
    };
    Reason::ALL
        .into_iter()
        .map(|reason| ReasonTotals {
            reason: reason.label(),
            today: sum(today, reason),
            week: sum(week, reason),
            keys: week
                .iter()
                .filter(|tally| tally.reason == reason)
                .map(|tally| tally.member_id)
                .collect::<HashSet<_>>()
                .len(),
        })
        .collect()
}

fn client_totals(week: &[Tally], blocked: &HashSet<i64>) -> Vec<ClientTotals> {
    let mut clients: HashMap<ClientKey, (i64, HashSet<i64>)> = HashMap::new();
    for tally in week {
        let client = clients
            .entry((tally.route.clone(), tally.user_agent.clone()))
            .or_default();
        client.0 += tally.charges;
        client.1.insert(tally.member_id);
    }
    let mut totals: Vec<ClientTotals> = clients
        .into_iter()
        .map(|((route, user_agent), (charges, keys))| ClientTotals {
            route,
            user_agent,
            charges,
            keys: keys.len(),
            blocked_keys: keys.iter().filter(|key| blocked.contains(key)).count(),
        })
        .collect();
    totals.sort_by_key(|client| Reverse(client.charges));
    totals.truncate(TOP_CLIENTS);
    totals
}

pub async fn at_risk(
    pool: &PgPool,
    redis: &RedisPool,
    now: DateTime<Utc>,
) -> Result<AtRisk, AdminError> {
    let mut risky: Vec<_> = waste::allowances(&mut redis.connection(), now)
        .await
        .context("read the keys spending their waste allowance")?
        .into_iter()
        .filter(|allowance| allowance.spent >= ALLOWANCE * AT_RISK_SHARE)
        .collect();
    risky.sort_by(|a, b| b.spent.total_cmp(&a.spent));
    let strikes = try_join_all(risky.iter().map(|allowance| async move {
        waste::strikes(&mut redis.connection(), allowance.member_id)
            .await
            .context("read the key's waste strikes")
    }))
    .await?;
    let members: Vec<i64> = risky.iter().map(|allowance| allowance.member_id).collect();
    let discord = discord_ids(pool, &members).await?;
    let keys = risky
        .into_iter()
        .zip(strikes)
        .filter_map(|(allowance, strikes)| {
            Some(RiskyKey {
                account: EntityRef::Account {
                    discord_id: *discord.get(&allowance.member_id)?,
                    member_id: Some(allowance.member_id),
                },
                spent: allowance.spent,
                strikes,
                next_block_days: block_length(strikes + 1).num_days(),
            })
        })
        .collect();
    Ok(AtRisk {
        allowance: ALLOWANCE,
        refill_per_day: REFILL_PER_DAY,
        share: AT_RISK_SHARE,
        keys,
    })
}

async fn usage_of(
    redis: &RedisPool,
    member_id: i64,
    now: DateTime<Utc>,
) -> Result<Usage, AdminError> {
    let mut conn = redis.connection();
    let spent = waste::spent(&mut conn, member_id, now)
        .await
        .context("read the key's waste allowance")?;
    let peak_spent = waste::peak_of(&mut conn, member_id, now)
        .await
        .context("read the key's waste peak")?;
    let strikes = waste::strikes(&mut conn, member_id)
        .await
        .context("read the key's waste strikes")?;
    let block = waste::block(&mut conn, member_id)
        .await
        .context("read the key's waste block")?;
    let mut hypixel_calls = Vec::new();
    for kind in CALLER_KINDS {
        let Calls { today, week } =
            hypixel_calls::of_member(&mut conn, kind.label(), member_id, now)
                .await
                .context("count the account's Hypixel calls")?;
        if week > 0 {
            hypixel_calls.push(KindCalls { kind, today, week });
        }
    }
    let charges = charges_of(redis, member_id, now, CHARGE_DAYS).await?;
    Ok(Usage {
        spent,
        peak_spent,
        peak_days: PEAK_DAYS,
        strikes,
        blocked_until: block.map(|block| block.until),
        hypixel_calls,
        charges,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(member_id: i64, reason: Reason, route: &str, charges: i64) -> Tally {
        Tally {
            member_id,
            reason,
            route: Some(route.into()),
            user_agent: Some("Mozilla/5.0".into()),
            charges,
        }
    }

    #[test]
    fn a_summary_adds_charges_up_by_reason_and_client() {
        let tallies = [
            tally(1, Reason::Lookup, "/v3/player", 5),
            tally(1, Reason::Refresh, "/v3/player", 2),
            tally(1, Reason::Lookup, "/v3/cubelify", 9),
        ];
        let player = "0123456789abcdef0123456789abcdef".to_owned();
        let charges = summarize(7, &tallies, &[(player, 4), ("bad".into(), 1)]);
        assert_eq!(charges.total, 16);
        assert_eq!(
            charges
                .reasons
                .iter()
                .map(|reason| (reason.reason, reason.charges))
                .collect::<Vec<_>>(),
            vec![("lookup", 14), ("refresh", 2)]
        );
        assert_eq!(charges.clients[0].route.as_deref(), Some("/v3/cubelify"));
        assert_eq!(charges.clients[1].charges, 7);
        assert_eq!(charges.players.len(), 1);
        assert_eq!(charges.distinct_players, 2);
    }

    #[test]
    fn client_totals_count_keys_and_the_blocked_ones() {
        let week = [
            tally(1, Reason::Lookup, "/v3/player", 5),
            tally(2, Reason::Unknown, "/v3/player", 3),
            tally(3, Reason::Lookup, "/v3/cubelify", 1),
        ];
        let totals = client_totals(&week, &HashSet::from([2]));
        assert_eq!(totals[0].charges, 8);
        assert_eq!((totals[0].keys, totals[0].blocked_keys), (2, 1));
        assert_eq!((totals[1].keys, totals[1].blocked_keys), (1, 0));
    }

    #[test]
    fn reason_totals_split_today_from_the_week() {
        let today = [tally(1, Reason::Lookup, "/v3/player", 2)];
        let week = [
            tally(1, Reason::Lookup, "/v3/player", 6),
            tally(2, Reason::Lookup, "/v3/player", 1),
        ];
        let totals = reason_totals(&today, &week);
        let lookup = totals.iter().find(|r| r.reason == "lookup").unwrap();
        assert_eq!((lookup.today, lookup.week, lookup.keys), (2, 7, 2));
        assert!(totals.iter().any(|r| r.reason == "unknown" && r.week == 0));
    }
}
