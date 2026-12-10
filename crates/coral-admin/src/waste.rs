use std::collections::HashMap;

use chrono::{DateTime, Utc};
use coral_redis::RedisPool;
use coral_redis::hypixel_calls::{self, Calls};
use coral_redis::waste::{self, ALLOWANCE, PEAK_DAYS, REFILL_PER_DAY};
use futures_util::future::try_join_all;
use reqlog::KeyKind;
use serde::Serialize;
use sqlx::PgPool;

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
    Ok(Usage {
        spent,
        peak_spent,
        peak_days: PEAK_DAYS,
        strikes,
        blocked_until: block.map(|block| block.until),
        hypixel_calls,
    })
}
