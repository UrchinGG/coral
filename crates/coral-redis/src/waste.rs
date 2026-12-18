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
pub const CHARGE_DAYS: u64 = 7;

const SECS_PER_DAY: f64 = 86_400.0;
const ALLOWANCE_PREFIX: &str = "waste:allowance:personal:";
const BLOCK_PREFIX: &str = "waste:block:personal:";
const STRIKE_PREFIX: &str = "waste:strikes:personal:";
const PEAK_PREFIX: &str = "waste:peak:personal:";
const CHARGES_PREFIX: &str = "waste:charges:personal:";
const MEMBER_CHARGES_PREFIX: &str = "waste:member-charges:personal:";
const PLAYERS_PREFIX: &str = "waste:players:personal:";
const FIELD_SEPARATOR: char = '|';
const USER_AGENT_CHARS: usize = 160;

static CHARGE: LazyLock<redis::Script> = LazyLock::new(|| {
    redis::Script::new(
        r"
        local function keep_for(key, secs)
            if redis.call('TTL', key) < secs then
                redis.call('EXPIRE', key, secs)
            end
        end
        local now = tonumber(ARGV[1])
        local allowance = tonumber(ARGV[2])
        local refill = tonumber(ARGV[3])
        local spent = tonumber(redis.call('HGET', KEYS[1], 'spent')) or 0
        local at = tonumber(redis.call('HGET', KEYS[1], 'at')) or now
        spent = math.max(0, spent - (now - at) * refill) + 1
        local keep = tonumber(ARGV[11])
        redis.call('HINCRBY', KEYS[5], ARGV[9], 1)
        keep_for(KEYS[5], keep)
        redis.call('ZINCRBY', KEYS[6], 1, ARGV[10])
        keep_for(KEYS[6], keep)
        redis.call('HINCRBY', KEYS[7], ARGV[9], 1)
        keep_for(KEYS[7], keep)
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
        for _, key in ipairs({KEYS[6], KEYS[7], KEYS[8], KEYS[9]}) do
            if redis.call('EXISTS', key) == 1 then
                keep_for(key, block_for + keep)
            end
        end
        return 1
        ",
    )
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    Lookup,
    Refresh,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waste<'a> {
    pub member_id: i64,
    pub reason: Reason,
    pub player: &'a str,
    pub route: Option<&'a str>,
    pub user_agent: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tally {
    pub member_id: i64,
    pub reason: Reason,
    pub route: Option<String>,
    pub user_agent: Option<String>,
    pub charges: i64,
}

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

impl Reason {
    pub const ALL: [Self; 3] = [Self::Lookup, Self::Refresh, Self::Unknown];

    pub fn label(self) -> &'static str {
        match self {
            Self::Lookup => "lookup",
            Self::Refresh => "refresh",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.label() == label)
    }
}

impl Waste<'_> {
    fn field(&self) -> String {
        let user_agent: String = self
            .user_agent
            .unwrap_or_default()
            .chars()
            .take(USER_AGENT_CHARS)
            .collect();
        format!(
            "{}{FIELD_SEPARATOR}{}{FIELD_SEPARATOR}{}{FIELD_SEPARATOR}{user_agent}",
            self.member_id,
            self.reason.label(),
            self.route.unwrap_or_default(),
        )
    }
}

impl Tally {
    fn parse(field: &str, charges: i64) -> Option<Self> {
        let mut parts = field.splitn(4, FIELD_SEPARATOR);
        let member_id = parts.next()?.parse().ok()?;
        let reason = Reason::from_label(parts.next()?)?;
        let present = |part: &str| (!part.is_empty()).then(|| part.to_owned());
        Some(Self {
            member_id,
            reason,
            route: present(parts.next()?),
            user_agent: present(parts.next()?),
            charges,
        })
    }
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
    waste: &Waste<'_>,
    now: DateTime<Utc>,
) -> redis::RedisResult<Charge> {
    let member_id = waste.member_id;
    let blocked: i64 = CHARGE
        .key(allowance_key(member_id))
        .key(block_key(member_id))
        .key(strike_key(member_id))
        .key(peak_key(now))
        .key(charges_key(now))
        .key(players_key(member_id, now))
        .key(member_charges_key(member_id, now))
        .key(member_charges_key(member_id, day_before(now)))
        .key(players_key(member_id, day_before(now)))
        .arg(now.timestamp())
        .arg(ALLOWANCE)
        .arg(refill_per_second())
        .arg(BLOCK_FOR.num_seconds())
        .arg(MAX_BLOCK.num_seconds())
        .arg(STRIKES_FOR.num_seconds())
        .arg(member_id)
        .arg(peak_keep_secs())
        .arg(waste.field())
        .arg(waste.player)
        .arg(charge_keep_secs())
        .invoke_async(conn)
        .await?;
    Ok(match blocked {
        1 => Charge::Blocked,
        _ => Charge::Within,
    })
}

pub fn block_length(strike: i64) -> TimeDelta {
    let doublings = i32::try_from((strike - 1).clamp(0, 32)).unwrap_or(0);
    let seconds = BLOCK_FOR.num_seconds() as f64 * 2_f64.powi(doublings);
    TimeDelta::seconds(seconds.min(MAX_BLOCK.num_seconds() as f64) as i64)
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

pub async fn tallies(
    conn: &mut ConnectionManager,
    end: DateTime<Utc>,
    days: u64,
) -> redis::RedisResult<Vec<Tally>> {
    let mut pipe = redis::pipe();
    for day in days_back(end, days) {
        pipe.hgetall(charges_key(day));
    }
    let days: Vec<HashMap<String, i64>> = pipe.query_async(conn).await?;
    Ok(merge_tallies(days))
}

fn merge_tallies(days: Vec<HashMap<String, i64>>) -> Vec<Tally> {
    let mut merged: HashMap<String, i64> = HashMap::new();
    for (field, charges) in days.into_iter().flatten() {
        *merged.entry(field).or_insert(0) += charges;
    }
    merged
        .into_iter()
        .filter_map(|(field, charges)| Tally::parse(&field, charges))
        .collect()
}

pub async fn member_tallies(
    conn: &mut ConnectionManager,
    member_id: i64,
    end: DateTime<Utc>,
    days: u64,
) -> redis::RedisResult<Vec<Tally>> {
    let mut pipe = redis::pipe();
    for day in days_back(end, days) {
        pipe.hgetall(member_charges_key(member_id, day));
    }
    let days: Vec<HashMap<String, i64>> = pipe.query_async(conn).await?;
    Ok(merge_tallies(days)
        .into_iter()
        .filter(|tally| tally.member_id == member_id)
        .collect())
}

pub async fn charged_players(
    conn: &mut ConnectionManager,
    member_id: i64,
    end: DateTime<Utc>,
    days: u64,
) -> redis::RedisResult<Vec<(String, i64)>> {
    let mut pipe = redis::pipe();
    for day in days_back(end, days) {
        pipe.zrange_withscores(players_key(member_id, day), 0, -1);
    }
    let days: Vec<Vec<(String, f64)>> = pipe.query_async(conn).await?;
    let mut merged: HashMap<String, i64> = HashMap::new();
    for (player, charges) in days.into_iter().flatten() {
        *merged.entry(player).or_insert(0) += charges as i64;
    }
    let mut players: Vec<(String, i64)> = merged.into_iter().collect();
    players.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(players)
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
    days_back(now, PEAK_DAYS).map(peak_key).collect()
}

fn days_back(end: DateTime<Utc>, days: u64) -> impl Iterator<Item = DateTime<Utc>> {
    (0..days).filter_map(move |back| end.checked_sub_days(Days::new(back)))
}

fn charges_key(at: DateTime<Utc>) -> String {
    format!("{CHARGES_PREFIX}{}", at.format("%Y%m%d"))
}

fn member_charges_key(member_id: i64, at: DateTime<Utc>) -> String {
    format!("{MEMBER_CHARGES_PREFIX}{member_id}:{}", at.format("%Y%m%d"))
}

fn day_before(at: DateTime<Utc>) -> DateTime<Utc> {
    at.checked_sub_days(Days::new(1)).unwrap_or(at)
}

fn players_key(member_id: i64, at: DateTime<Utc>) -> String {
    format!("{PLAYERS_PREFIX}{member_id}:{}", at.format("%Y%m%d"))
}

fn charge_keep_secs() -> i64 {
    (CHARGE_DAYS as i64 + 1) * 86_400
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
            last = charge(conn, &waste_by(member), now).await.unwrap();
        }
        last
    }

    fn waste_by(member_id: i64) -> Waste<'static> {
        Waste {
            member_id,
            reason: Reason::Lookup,
            player: "a",
            route: Some("/v3/player"),
            user_agent: Some("overlay/2"),
        }
    }

    async fn forget_charges(conn: &mut ConnectionManager, member: i64, at: DateTime<Utc>) {
        for reason in Reason::ALL {
            for waste in [
                Waste {
                    reason,
                    ..waste_by(member)
                },
                Waste {
                    reason,
                    route: None,
                    user_agent: None,
                    ..waste_by(member)
                },
            ] {
                let _: i64 = conn.hdel(charges_key(at), waste.field()).await.unwrap();
            }
        }
        let _: i64 = conn.del(players_key(member, at)).await.unwrap();
        let _: i64 = conn.del(member_charges_key(member, at)).await.unwrap();
    }

    #[test]
    fn a_charge_reads_back_as_its_member_reason_and_client() {
        let waste = Waste {
            member_id: 7,
            reason: Reason::Refresh,
            player: "a",
            route: Some("/v3/cubelify"),
            user_agent: Some("Mozilla/5.0 (a|b)"),
        };
        assert_eq!(
            Tally::parse(&waste.field(), 3),
            Some(Tally {
                member_id: 7,
                reason: Reason::Refresh,
                route: Some("/v3/cubelify".into()),
                user_agent: Some("Mozilla/5.0 (a|b)".into()),
                charges: 3,
            })
        );
        let bare = Waste {
            route: None,
            user_agent: None,
            ..waste
        };
        let tally = Tally::parse(&bare.field(), 1).unwrap();
        assert_eq!((tally.route, tally.user_agent), (None, None));
        assert_eq!(Tally::parse("7|nonsense||", 1), None);
    }

    #[test]
    fn a_long_user_agent_is_cut_short() {
        let long = "x".repeat(USER_AGENT_CHARS * 2);
        let waste = Waste {
            user_agent: Some(&long),
            ..waste_by(1)
        };
        let tally = Tally::parse(&waste.field(), 1).unwrap();
        assert_eq!(tally.user_agent.unwrap().len(), USER_AGENT_CHARS);
    }

    #[tokio::test]
    async fn charges_are_counted_by_reason_client_and_player() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        let now = Utc::now();
        let unknown = Waste {
            reason: Reason::Unknown,
            player: "b",
            route: None,
            user_agent: None,
            ..waste_by(member)
        };
        for waste in [waste_by(member), waste_by(member), unknown] {
            charge(&mut conn, &waste, now).await.unwrap();
        }
        let mut mine: Vec<Tally> = tallies(&mut conn, now, CHARGE_DAYS)
            .await
            .unwrap()
            .into_iter()
            .filter(|tally| tally.member_id == member)
            .collect();
        mine.sort_by_key(|tally| tally.charges);
        assert_eq!(
            mine.iter()
                .map(|tally| (tally.reason, tally.charges))
                .collect::<Vec<_>>(),
            vec![(Reason::Unknown, 1), (Reason::Lookup, 2)]
        );
        assert_eq!(mine[1].user_agent.as_deref(), Some("overlay/2"));
        let mut own = member_tallies(&mut conn, member, now, CHARGE_DAYS)
            .await
            .unwrap();
        own.sort_by_key(|tally| tally.charges);
        assert_eq!(own, mine);
        assert_eq!(
            charged_players(&mut conn, member, now, CHARGE_DAYS)
                .await
                .unwrap(),
            vec![("a".to_owned(), 2), ("b".to_owned(), 1)]
        );
        lift(&mut conn, member).await.unwrap();
        forget_charges(&mut conn, member, now).await;
        let _: i64 = conn.hdel(peak_key(now), member).await.unwrap();
    }

    #[tokio::test]
    async fn a_block_keeps_the_charges_behind_it_as_long_as_it_lasts() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let member = fresh_member();
        let now = Utc::now();
        let yesterday = day_before(now);
        charge(&mut conn, &waste_by(member), yesterday)
            .await
            .unwrap();
        assert_eq!(spend_allowance(&mut conn, member).await, Charge::Blocked);
        let outlives_the_block = BLOCK_FOR.num_seconds() + charge_keep_secs() - 60;
        for key in [
            players_key(member, now),
            players_key(member, yesterday),
            member_charges_key(member, now),
            member_charges_key(member, yesterday),
        ] {
            let ttl: i64 = conn.ttl(&key).await.unwrap();
            assert!(ttl > outlives_the_block, "{key} expires in {ttl}s");
        }
        charge(&mut conn, &waste_by(member), now).await.unwrap();
        let ttl: i64 = conn.ttl(players_key(member, now)).await.unwrap();
        assert!(
            ttl > outlives_the_block,
            "a later charge shortened it to {ttl}s"
        );
        lift(&mut conn, member).await.unwrap();
        forget_strikes(&mut conn, member).await;
        for day in [now, yesterday] {
            forget_charges(&mut conn, member, day).await;
            let _: i64 = conn.hdel(peak_key(day), member).await.unwrap();
        }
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
            charge(&mut conn, &waste_by(member), now).await.unwrap();
        }
        let later = now + TimeDelta::hours(6);
        charge(&mut conn, &waste_by(member), later).await.unwrap();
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
            assert_eq!(block_length(strike), TimeDelta::weeks(weeks));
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
                charge(&mut conn, &waste_by(member), now).await.unwrap(),
                Charge::Within
            );
        }
        assert!(!is_blocked(&mut conn, member).await.unwrap());
        assert_eq!(
            charge(&mut conn, &waste_by(member), now).await.unwrap(),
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
            assert_eq!(
                charge(&mut conn, &waste_by(member), at).await.unwrap(),
                Charge::Within
            );
        }
        lift(&mut conn, member).await.unwrap();
    }
}
