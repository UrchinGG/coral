use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{DateTime, Days, TimeDelta, Utc};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;

pub const ALLOWANCE: f64 = 500.0;
pub const REFILL_PER_DAY: f64 = 2_500.0;
pub const BLOCK_FOR: TimeDelta = TimeDelta::days(7);
pub const MAX_BLOCK: TimeDelta = TimeDelta::weeks(8);
pub const STRIKES_FOR: TimeDelta = TimeDelta::days(90);
pub const PEAK_DAYS: u64 = 30;

const SECS_PER_DAY: f64 = 86_400.0;
const ALLOWANCE_PREFIX: &str = "waste:allowance:personal:";
const BLOCK_PREFIX: &str = "waste:block:personal:";
const STRIKE_PREFIX: &str = "waste:strikes:personal:";
const PEAK_PREFIX: &str = "waste:peak:personal:";

static CHARGE: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r"
        local now = tonumber(ARGV[1])
        local allowance = tonumber(ARGV[2])
        local refill = tonumber(ARGV[3])
        local spent = tonumber(redis.call('HGET', KEYS[1], 'spent')) or 0
        local at = tonumber(redis.call('HGET', KEYS[1], 'at')) or now
        spent = math.max(0, spent - (now - at) * refill) + 1
        local peak = tonumber(redis.call('HGET', KEYS[4], ARGV[7])) or 0
        if spent > peak then
            redis.call('HSET', KEYS[4], ARGV[7], math.min(spent, allowance))
            redis.call('EXPIRE', KEYS[4], ARGV[8])
        end
        if spent < allowance then
            redis.call('HSET', KEYS[1], 'spent', spent, 'at', now)
            redis.call('EXPIRE', KEYS[1], math.ceil(spent / refill))
            return 0
        end
        redis.call('DEL', KEYS[1])
        if redis.call('EXISTS', KEYS[2]) == 1 then
            return 0
        end
        local strikes = redis.call('INCR', KEYS[3])
        redis.call('EXPIRE', KEYS[3], ARGV[6])
        local block_for = math.floor(math.min(ARGV[4] * 2 ^ (strikes - 1), ARGV[5]))
        redis.call('SET', KEYS[2], now .. ':' .. (now + block_for), 'EX', block_for)
        return 1
        ",
    )
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Within,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub member_id: i64,
    pub blocked_at: DateTime<Utc>,
    pub until: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Allowance {
    pub member_id: i64,
    pub spent: f64,
}

impl Block {
    fn parse(member_id: i64, raw: &str) -> Option<Self> {
        let (blocked_at, until) = match raw.split_once(':') {
            Some((at, until)) => (at.parse().ok()?, until.parse().ok()?),
            None => {
                let at: i64 = raw.parse().ok()?;
                (at, at + BLOCK_FOR.num_seconds())
            }
        };
        Some(Self {
            member_id,
            blocked_at: DateTime::from_timestamp(blocked_at, 0)?,
            until: DateTime::from_timestamp(until, 0)?,
        })
    }
}

pub async fn charge(
    conn: &mut ConnectionManager,
    member_id: i64,
    now: DateTime<Utc>,
) -> redis::RedisResult<Charge> {
    let blocked: i64 = CHARGE
        .key(allowance_key(member_id))
        .key(block_key(member_id))
        .key(strike_key(member_id))
        .key(peak_key(now))
        .arg(now.timestamp())
        .arg(ALLOWANCE)
        .arg(refill_per_second())
        .arg(BLOCK_FOR.num_seconds())
        .arg(MAX_BLOCK.num_seconds())
        .arg(STRIKES_FOR.num_seconds())
        .arg(member_id)
        .arg(peak_keep_secs())
        .invoke_async(conn)
        .await?;
    Ok(match blocked {
        1 => Charge::Blocked,
        _ => Charge::Within,
    })
}

pub async fn is_blocked(conn: &mut ConnectionManager, member_id: i64) -> redis::RedisResult<bool> {
    conn.exists(block_key(member_id)).await
}

pub async fn block(
    conn: &mut ConnectionManager,
    member_id: i64,
) -> redis::RedisResult<Option<Block>> {
    let raw: Option<String> = conn.get(block_key(member_id)).await?;
    Ok(raw.and_then(|raw| Block::parse(member_id, &raw)))
}

pub async fn strikes(conn: &mut ConnectionManager, member_id: i64) -> redis::RedisResult<i64> {
    let strikes: Option<i64> = conn.get(strike_key(member_id)).await?;
    Ok(strikes.unwrap_or(0))
}

pub async fn peak_of(
    conn: &mut ConnectionManager,
    member_id: i64,
    now: DateTime<Utc>,
) -> redis::RedisResult<f64> {
    let mut pipe = redis::pipe();
    for key in peak_keys(now) {
        pipe.hget(key, member_id);
    }
    let days: Vec<Option<f64>> = pipe.query_async(conn).await?;
    Ok(days.into_iter().flatten().fold(0.0, f64::max))
}

pub async fn peaks(
    conn: &mut ConnectionManager,
    now: DateTime<Utc>,
) -> redis::RedisResult<HashMap<i64, f64>> {
    let mut pipe = redis::pipe();
    for key in peak_keys(now) {
        pipe.hgetall(key);
    }
    let days: Vec<HashMap<i64, f64>> = pipe.query_async(conn).await?;
    let mut peaks: HashMap<i64, f64> = HashMap::new();
    for (member, spent) in days.into_iter().flatten() {
        let peak = peaks.entry(member).or_insert(0.0);
        *peak = peak.max(spent);
    }
    Ok(peaks)
}

pub async fn blocks(conn: &mut ConnectionManager) -> redis::RedisResult<Vec<Block>> {
    let keys = keys_with_prefix(conn, BLOCK_PREFIX).await?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let raw: Vec<Option<String>> = conn.mget(&keys).await?;
    Ok(keys
        .iter()
        .zip(raw)
        .filter_map(|(key, raw)| Block::parse(key.strip_prefix(BLOCK_PREFIX)?.parse().ok()?, &raw?))
        .collect())
}

pub async fn spent(
    conn: &mut ConnectionManager,
    member_id: i64,
    now: DateTime<Utc>,
) -> redis::RedisResult<f64> {
    let (spent, at): (Option<f64>, Option<i64>) = redis::cmd("HMGET")
        .arg(allowance_key(member_id))
        .arg("spent")
        .arg("at")
        .query_async(conn)
        .await?;
    Ok(drained(spent, at, now))
}

pub async fn allowances(
    conn: &mut ConnectionManager,
    now: DateTime<Utc>,
) -> redis::RedisResult<Vec<Allowance>> {
    let keys = keys_with_prefix(conn, ALLOWANCE_PREFIX).await?;
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for key in &keys {
        pipe.cmd("HMGET").arg(key).arg("spent").arg("at");
    }
    let readings: Vec<(Option<f64>, Option<i64>)> = pipe.query_async(conn).await?;
    Ok(keys
        .iter()
        .zip(readings)
        .filter_map(|(key, (spent, at))| {
            Some(Allowance {
                member_id: key.strip_prefix(ALLOWANCE_PREFIX)?.parse().ok()?,
                spent: drained(spent, at, now),
            })
        })
        .filter(|allowance| allowance.spent > 0.0)
        .collect())
}

pub async fn lift(conn: &mut ConnectionManager, member_id: i64) -> redis::RedisResult<bool> {
    let (lifted, _): (i64, i64) = redis::pipe()
        .del(block_key(member_id))
        .del(allowance_key(member_id))
        .query_async(conn)
        .await?;
    Ok(lifted == 1)
}

async fn keys_with_prefix(
    conn: &mut ConnectionManager,
    prefix: &str,
) -> redis::RedisResult<Vec<String>> {
    let mut keys = Vec::new();
    let mut found = conn.scan_match::<_, String>(format!("{prefix}*")).await?;
    while let Some(key) = found.next_item().await {
        keys.push(key);
    }
    Ok(keys)
}

fn drained(spent: Option<f64>, at: Option<i64>, now: DateTime<Utc>) -> f64 {
    match (spent, at) {
        (Some(spent), Some(at)) => {
            (spent - (now.timestamp() - at) as f64 * refill_per_second()).max(0.0)
        }
        _ => 0.0,
    }
}

fn refill_per_second() -> f64 {
    REFILL_PER_DAY / SECS_PER_DAY
}

fn allowance_key(member_id: i64) -> String {
    format!("{ALLOWANCE_PREFIX}{member_id}")
}

fn block_key(member_id: i64) -> String {
    format!("{BLOCK_PREFIX}{member_id}")
}

fn strike_key(member_id: i64) -> String {
    format!("{STRIKE_PREFIX}{member_id}")
}

fn peak_key(at: DateTime<Utc>) -> String {
    format!("{PEAK_PREFIX}{}", at.format("%Y%m%d"))
}

fn peak_keys(now: DateTime<Utc>) -> Vec<String> {
    (0..PEAK_DAYS)
        .filter_map(|back| now.checked_sub_days(Days::new(back)))
        .map(peak_key)
        .collect()
}

fn peak_keep_secs() -> i64 {
    (PEAK_DAYS as i64 + 1) * 86_400
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RedisPool;

    async fn test_conn() -> Option<ConnectionManager> {
        let url = std::env::var("REDIS_URL").ok()?;
        Some(RedisPool::connect(&url).await.ok()?.connection())
    }

    #[test]
    fn spent_allowance_drains_at_the_refill_rate() {
        let start = DateTime::from_timestamp(0, 0).unwrap();
        let fifty_refilled = start + TimeDelta::seconds((50.0 / refill_per_second()) as i64);
        assert_eq!(drained(Some(100.0), Some(0), start), 100.0);
        assert!((drained(Some(100.0), Some(0), fifty_refilled) - 50.0).abs() < 0.01);
        assert_eq!(
            drained(Some(10.0), Some(0), start + TimeDelta::days(1)),
            0.0
        );
        assert_eq!(drained(None, None, start), 0.0);
    }

    #[test]
    fn blocks_from_before_strikes_last_the_old_week() {
        let block = Block::parse(7, "1000").unwrap();
        assert_eq!(block.blocked_at.timestamp(), 1000);
        assert_eq!(block.until, block.blocked_at + BLOCK_FOR);
        let block = Block::parse(7, "1000:5000").unwrap();
        assert_eq!(block.until.timestamp(), 5000);
        assert_eq!(Block::parse(7, "nonsense"), None);
    }

    async fn spend_allowance(conn: &mut ConnectionManager, member: i64) -> Charge {
        let now = Utc::now();
        let mut last = Charge::Within;
        for _ in 0..ALLOWANCE as i64 {
            last = charge(conn, member, now).await.unwrap();
        }
        last
    }

    async fn forget_strikes(conn: &mut ConnectionManager, member: i64) {
        let _: i64 = conn.del(strike_key(member)).await.unwrap();
    }

    #[tokio::test]
    async fn the_peak_spend_of_the_day_is_kept() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        let now = Utc::now();
        for _ in 0..40 {
            charge(&mut conn, member, now).await.unwrap();
        }
        let later = now + TimeDelta::hours(6);
        charge(&mut conn, member, later).await.unwrap();
        assert_eq!(peak_of(&mut conn, member, later).await.unwrap(), 40.0);
        assert_eq!(
            peaks(&mut conn, later).await.unwrap().get(&member),
            Some(&40.0)
        );
        lift(&mut conn, member).await.unwrap();
        for day in [now, later] {
            let _: i64 = conn.hdel(peak_key(day), member).await.unwrap();
        }
    }

    #[tokio::test]
    async fn each_block_lasts_twice_as_long_as_the_last() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        for (strike, weeks) in [(1, 1), (2, 2), (3, 4), (4, 8), (5, 8)] {
            assert_eq!(spend_allowance(&mut conn, member).await, Charge::Blocked);
            let block = block(&mut conn, member).await.unwrap().unwrap();
            assert_eq!(block.until - block.blocked_at, TimeDelta::weeks(weeks));
            assert_eq!(strikes(&mut conn, member).await.unwrap(), strike);
            assert!(lift(&mut conn, member).await.unwrap());
        }
        forget_strikes(&mut conn, member).await;
    }

    fn fresh_member() -> i64 {
        i64::from(rand::random::<u32>()) + i64::from(u32::MAX)
    }

    #[tokio::test]
    async fn spending_the_whole_allowance_at_once_blocks_the_key() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        let now = Utc::now();
        for _ in 1..ALLOWANCE as i64 {
            assert_eq!(
                charge(&mut conn, member, now).await.unwrap(),
                Charge::Within
            );
        }
        assert!(!is_blocked(&mut conn, member).await.unwrap());
        assert_eq!(
            charge(&mut conn, member, now).await.unwrap(),
            Charge::Blocked
        );
        assert!(is_blocked(&mut conn, member).await.unwrap());
        assert!(
            blocks(&mut conn)
                .await
                .unwrap()
                .iter()
                .any(|b| b.member_id == member)
        );
        assert_eq!(
            block(&mut conn, member).await.unwrap().map(|b| b.member_id),
            Some(member)
        );
        assert!(lift(&mut conn, member).await.unwrap());
        assert_eq!(block(&mut conn, member).await.unwrap(), None);
        assert!(!is_blocked(&mut conn, member).await.unwrap());
        forget_strikes(&mut conn, member).await;
    }

    #[tokio::test]
    async fn waste_spread_below_the_refill_rate_never_blocks() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        let gap = TimeDelta::seconds((SECS_PER_DAY / REFILL_PER_DAY).ceil() as i64);
        let start = Utc::now();
        for call in 0..2 * ALLOWANCE as i32 {
            let at = start + gap * call;
            assert_eq!(charge(&mut conn, member, at).await.unwrap(), Charge::Within);
        }
        lift(&mut conn, member).await.unwrap();
    }
}
