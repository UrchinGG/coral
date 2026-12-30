use chrono::{DateTime, Days, TimeDelta, TimeZone, Utc};
use database::Database;
use reqlog::KeyKind;
use reqlog::rollup::Span;
use sqlx::PgPool;

use super::Failures;
use super::abuse::{agents, callers, networks, uploads};
use super::health::window_totals;
use crate::error::AdminError;

const BUCKET_COUNT: usize = 12;

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2018, 6, 15, 12, minute, 0).unwrap()
}

async fn pool() -> Option<PgPool> {
    let db = Database::connect(&std::env::var("DATABASE_URL").ok()?)
        .await
        .ok()?;
    Some(db.pool().clone())
}

async fn create_log_partition(pool: &PgPool, day: DateTime<Utc>) {
    let from = day.date_naive();
    sqlx::query(&format!(
        "CREATE TABLE IF NOT EXISTS api_request_log_{} PARTITION OF api_request_log
         FOR VALUES FROM ('{from}') TO ('{to}')",
        from.format("%Y%m%d"),
        to = from + Days::new(1),
    ))
    .execute(pool)
    .await
    .unwrap();
}

async fn clear_log(pool: &PgPool) {
    sqlx::query("DELETE FROM api_request_log WHERE ts >= $1 AND ts < $2")
        .bind(at(0))
        .bind(at(59))
        .execute(pool)
        .await
        .unwrap();
}

struct Logged {
    count: usize,
    kind: &'static str,
    prefix: Option<&'static str>,
    ip: &'static str,
    agent: &'static str,
    status: i16,
}

const LOGGED: [Logged; 6] = [
    Logged {
        count: 20,
        kind: "unverified",
        prefix: Some("abcd1234"),
        ip: "2001:db8:0:1::",
        agent: "urchin-siege/1.0",
        status: 429,
    },
    Logged {
        count: 10,
        kind: "unverified",
        prefix: Some("abcd1234"),
        ip: "2001:db8:0:1::",
        agent: "urchin-siege/1.0",
        status: 200,
    },
    Logged {
        count: 5,
        kind: "invalid",
        prefix: Some("ffffffff"),
        ip: "203.0.113.9",
        agent: "curl/8.5.0",
        status: 401,
    },
    Logged {
        count: 1,
        kind: "none",
        prefix: None,
        ip: "203.0.113.9",
        agent: "Starfish/2.4",
        status: 408,
    },
    Logged {
        count: 1,
        kind: "none",
        prefix: None,
        ip: "203.0.113.9",
        agent: "Starfish/2.4",
        status: 413,
    },
    Logged {
        count: 3,
        kind: "internal",
        prefix: None,
        ip: "10.0.0.2",
        agent: "coral-bot/1.0",
        status: 200,
    },
];

async fn insert_log(pool: &PgPool) {
    let mut address = 0;
    for logged in &LOGGED {
        for _ in 0..logged.count {
            address += 1;
            let ip = match logged.ip.ends_with("::") {
                true => format!("{}{address:x}", logged.ip),
                false => logged.ip.to_string(),
            };
            sqlx::query(
                "INSERT INTO api_request_log (ts, method, path, status, key_kind, key_prefix,
                   ip, user_agent, latency_ms)
                 VALUES ($1, 'GET', '/v3/player', $2, $3, $4, $5, $6, 1)",
            )
            .bind(at(10))
            .bind(logged.status)
            .bind(logged.kind)
            .bind(logged.prefix)
            .bind(ip)
            .bind(logged.agent)
            .execute(pool)
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
async fn abuse_tables_group_the_raw_log_by_caller_network_agent_and_upload() {
    let Some(pool) = pool().await else {
        return;
    };
    create_log_partition(&pool, at(0)).await;
    clear_log(&pool).await;
    insert_log(&pool).await;
    let (from, to) = (at(0), at(30));
    let found = tokio::join!(
        callers(&pool, from, to),
        networks(&pool, from, to),
        agents(&pool, from, to),
        uploads(&pool, from, to),
    );
    clear_log(&pool).await;
    let ((callers, scanned), (networks, _), (agents, _), (uploads, _)) = (
        found.0.unwrap(),
        found.1.unwrap(),
        found.2.unwrap(),
        found.3.unwrap(),
    );

    assert_eq!(scanned, Some(40));
    let top = &callers[0];
    assert_eq!(top.caller.key_kind, KeyKind::Unverified);
    assert_eq!(top.caller.key_prefix.as_deref(), Some("abcd1234"));
    assert_eq!((top.requests, top.rate_limited, top.agents), (30, 20, 1));
    assert!(top.loud && top.failing);
    let bad_keys = callers
        .iter()
        .find(|caller| caller.caller.key_kind == KeyKind::Invalid)
        .unwrap();
    assert_eq!(
        (bad_keys.requests, bad_keys.caller.key_prefix.clone()),
        (5, None)
    );
    let bots = callers
        .iter()
        .find(|caller| caller.caller.key_kind == KeyKind::Internal)
        .unwrap();
    assert!(!bots.loud);

    let v6 = &networks[0];
    assert_eq!(v6.network.as_deref(), Some("2001:db8:0:1::/64"));
    assert_eq!((v6.requests, v6.addresses), (30, 30));
    let v4 = networks
        .iter()
        .find(|network| network.network.as_deref() == Some("203.0.113.9"))
        .unwrap();
    assert_eq!((v4.requests, v4.anonymous, v4.invalid_keys), (7, 7, 5));
    assert_eq!(v4.top_ip.as_deref(), Some("203.0.113.9"));

    let seen: Vec<&str> = agents
        .iter()
        .map(|agent| agent.user_agent.as_str())
        .collect();
    assert_eq!(seen, vec!["urchin-siege/1.0", "curl/8.5.0"]);
    assert_eq!(agents[0].words, vec!["siege"]);

    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].network.as_deref(), Some("203.0.113.9"));
    assert_eq!((uploads[0].stalled, uploads[0].oversized), (1, 1));
}

async fn clear_minutes(pool: &PgPool) {
    sqlx::query("DELETE FROM api_traffic_minute WHERE minute >= $1 AND minute < $2")
        .bind(at(0))
        .bind(at(59))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn health_counts_each_watched_status_from_the_minute_rollup() {
    let Some(pool) = pool().await else {
        return;
    };
    clear_minutes(&pool).await;
    for (minute, status, kind, requests) in [
        (1, 200_i16, KeyKind::Personal, 90),
        (1, 500, KeyKind::Personal, 2),
        (2, 401, KeyKind::Invalid, 4),
        (2, 401, KeyKind::Session, 1),
        (3, 408, KeyKind::None, 3),
        (3, 413, KeyKind::None, 1),
    ] {
        let mut buckets = [0_i32; BUCKET_COUNT];
        buckets[1] = requests;
        sqlx::query(
            "INSERT INTO api_traffic_minute (minute, route, method, status, cause, key_kind,
               requests, latency_sum_ms, latency_max_ms, latency_buckets)
             VALUES ($1, '/v3/player', 'GET', $2, 0, $3, $4, 0, 20, $5)",
        )
        .bind(at(minute))
        .bind(status)
        .bind(kind.code())
        .bind(requests)
        .bind(&buckets[..])
        .execute(&pool)
        .await
        .unwrap();
    }
    let span = Span::new(at(0), at(0) + TimeDelta::minutes(5)).unwrap();
    let totals = window_totals(&pool, span).await;
    let empty = window_totals(&pool, Span::new(at(30), at(35)).unwrap()).await;
    clear_minutes(&pool).await;
    let totals = totals.unwrap().counts;
    assert_eq!(totals.requests, 101);
    assert_eq!(totals.c5xx, 2);
    assert_eq!(totals.c401_invalid, 4);
    assert_eq!((totals.c408, totals.c413), (3, 1));
    assert_eq!(empty.unwrap().counts.requests, 0);
}

#[test]
fn failed_parts_are_listed_with_their_code_and_read_parts_pass_through() {
    let mut failures = Failures::default();
    assert_eq!(failures.read("ok", Ok::<_, AdminError>(3)), Some(3));
    assert_eq!(
        failures.read::<i64>("slow", Err(AdminError::Timeout("statement".into()))),
        None
    );
    assert_eq!(
        serde_json::to_value(&failures).unwrap(),
        serde_json::json!([{ "part": "slow", "code": "timeout" }])
    );
}
