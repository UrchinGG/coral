use std::collections::HashMap;

use chrono::{DateTime, Days, Utc};
use redis::aio::ConnectionManager;

pub const KEEP_DAYS: u64 = 7;

const PREFIX: &str = "hypixel:calls:";
const KEEP_SECS: i64 = (KEEP_DAYS as i64 + 1) * 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caller {
    pub kind: &'static str,
    pub member_id: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Calls {
    pub today: i64,
    pub week: i64,
}

pub async fn record(
    conn: &mut ConnectionManager,
    caller: Caller,
    now: DateTime<Utc>,
) -> redis::RedisResult<()> {
    let key = day_key(caller.kind, now);
    redis::pipe()
        .hincr(&key, caller.member_id, 1)
        .ignore()
        .expire(&key, KEEP_SECS)
        .ignore()
        .query_async(conn)
        .await
}

pub async fn of_member(
    conn: &mut ConnectionManager,
    kind: &str,
    member_id: i64,
    now: DateTime<Utc>,
) -> redis::RedisResult<Calls> {
    let mut pipe = redis::pipe();
    for key in week_keys(kind, now) {
        pipe.hget(key, member_id);
    }
    let days: Vec<Option<i64>> = pipe.query_async(conn).await?;
    Ok(Calls {
        today: days.first().copied().flatten().unwrap_or(0),
        week: days.into_iter().flatten().sum(),
    })
}

pub async fn top(
    conn: &mut ConnectionManager,
    kind: &str,
    now: DateTime<Utc>,
    limit: usize,
) -> redis::RedisResult<Vec<(i64, Calls)>> {
    let mut pipe = redis::pipe();
    for key in week_keys(kind, now) {
        pipe.hgetall(key);
    }
    let days: Vec<HashMap<i64, i64>> = pipe.query_async(conn).await?;
    let mut totals: HashMap<i64, Calls> = HashMap::new();
    for (index, day) in days.into_iter().enumerate() {
        for (member, calls) in day {
            let total = totals.entry(member).or_insert(Calls { today: 0, week: 0 });
            total.week += calls;
            if index == 0 {
                total.today += calls;
            }
        }
    }
    let mut ranked: Vec<(i64, Calls)> = totals.into_iter().collect();
    ranked.sort_by(|a, b| b.1.today.cmp(&a.1.today).then(b.1.week.cmp(&a.1.week)));
    ranked.truncate(limit);
    Ok(ranked)
}

fn week_keys(kind: &str, now: DateTime<Utc>) -> Vec<String> {
    (0..KEEP_DAYS)
        .filter_map(|back| now.checked_sub_days(Days::new(back)))
        .map(|day| day_key(kind, day))
        .collect()
}

fn day_key(kind: &str, at: DateTime<Utc>) -> String {
    format!("{PREFIX}{kind}:{}", at.format("%Y%m%d"))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::RedisPool;

    async fn test_conn() -> Option<ConnectionManager> {
        let url = std::env::var("REDIS_URL").ok()?;
        Some(RedisPool::connect(&url).await.ok()?.connection())
    }

    #[test]
    fn a_week_of_keys_starts_today() {
        let now = Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap();
        let keys = week_keys("developer", now);
        assert_eq!(keys.len(), 7);
        assert_eq!(keys[0], "hypixel:calls:developer:20261203");
        assert_eq!(keys[6], "hypixel:calls:developer:20261127");
    }

    #[tokio::test]
    async fn calls_add_up_by_day_and_week() {
        let Some(mut conn) = test_conn().await else {
            return;
        };
        let kind = "test";
        let member = i64::from(rand::random::<u32>()) + i64::from(u32::MAX);
        let today = Utc::now();
        let yesterday = today - chrono::TimeDelta::days(1);
        let caller = Caller {
            kind,
            member_id: member,
        };
        for at in [today, today, yesterday] {
            record(&mut conn, caller, at).await.unwrap();
        }
        let calls = of_member(&mut conn, kind, member, today).await.unwrap();
        assert_eq!(calls, Calls { today: 2, week: 3 });
        let ranked = top(&mut conn, kind, today, 100).await.unwrap();
        assert!(ranked.contains(&(member, Calls { today: 2, week: 3 })));
        let _: () = redis::pipe()
            .hdel(day_key(kind, today), member)
            .ignore()
            .hdel(day_key(kind, yesterday), member)
            .ignore()
            .query_async(&mut conn)
            .await
            .unwrap();
    }
}
