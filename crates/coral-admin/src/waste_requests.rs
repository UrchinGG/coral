use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use coral_redis::RedisPool;
use coral_redis::waste;
use reqlog::LOG_RETENTION_DAYS;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};

use crate::error::{AdminError, Context};
use crate::serde_ts;
use crate::traffic::class::StatusClass;

const PAGE_SIZE: i64 = 50;
const TOP_CLIENTS: i64 = 50;
const CLIENT_SAMPLE: i64 = 50_000;
const HIDDEN: &str = "[hidden]";
const SHORTEST_SECRET: usize = 8;
const SECRET_NAME_PARTS: [&str; 11] = [
    "key",
    "token",
    "session",
    "cookie",
    "auth",
    "secret",
    "pass",
    "credential",
    "signature",
    "forwarded",
    "addr",
];
const ADDRESS_HEADERS: [&str; 1] = ["via"];
const ADDRESS_WORDS: [&str; 6] = ["ip", "ipv4", "ipv6", "clientip", "remoteip", "realip"];

const KEYS_SQL: &str = "SELECT api_key FROM member_api_keys WHERE member_id = $1
     UNION SELECT api_key FROM developer_keys WHERE member_id = $1
     UNION SELECT api_key FROM members WHERE id = $1 AND api_key IS NOT NULL";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WasteFilter {
    pub cursor: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub q: Option<String>,
    pub route: Option<String>,
    pub method: Option<String>,
    pub class: Option<StatusClass>,
    pub key_kind: Option<String>,
    pub agent: Option<String>,
}

#[derive(Serialize)]
pub struct WasteRequests {
    block: Option<Block>,
    retention_days: u64,
    clients: Option<Vec<Client>>,
    clients_sampled_from: Option<i64>,
    items: Vec<WasteRequest>,
    next_cursor: Option<String>,
}

#[derive(Serialize)]
struct Block {
    #[serde(serialize_with = "serde_ts::micros")]
    blocked_at: DateTime<Utc>,
    #[serde(serialize_with = "serde_ts::micros")]
    until: DateTime<Utc>,
}

#[derive(Serialize, FromRow)]
struct Client {
    method: Option<String>,
    route: Option<String>,
    key_kind: Option<String>,
    user_agent: Option<String>,
    requests: i64,
    failed: i64,
    since_block: Option<i64>,
    #[serde(serialize_with = "serde_ts::micros")]
    last_seen: DateTime<Utc>,
    #[serde(skip)]
    sampled: i64,
}

#[derive(Serialize)]
struct WasteRequest {
    #[serde(serialize_with = "serde_ts::micros")]
    ts: DateTime<Utc>,
    method: Option<String>,
    route: Option<String>,
    path: Option<String>,
    query: Option<String>,
    status: Option<i16>,
    outcome_status: Option<i16>,
    key_kind: Option<String>,
    user_agent: Option<String>,
    latency_ms: Option<i32>,
    headers: BTreeMap<String, String>,
    hidden_headers: Vec<String>,
    body: Option<String>,
    body_bytes: Option<i32>,
}

#[derive(FromRow)]
struct RequestRecord {
    ts: DateTime<Utc>,
    method: Option<String>,
    route: Option<String>,
    path: Option<String>,
    query: Option<String>,
    status: Option<i16>,
    outcome_status: Option<i16>,
    key_kind: Option<String>,
    user_agent: Option<String>,
    latency_ms: Option<i32>,
    headers: Option<Value>,
    body: Option<String>,
    body_bytes: Option<i32>,
}

pub async fn waste_requests(
    pool: &PgPool,
    redis: &RedisPool,
    member_id: i64,
    filter: WasteFilter,
    now: DateTime<Utc>,
) -> Result<WasteRequests, AdminError> {
    let block = waste::block(&mut redis.connection(), member_id)
        .await
        .context("read the key's waste block")?
        .map(|block| Block {
            blocked_at: block.blocked_at,
            until: block.until,
        });
    let before = filter
        .cursor
        .as_deref()
        .map(|raw| {
            raw.parse::<i64>()
                .ok()
                .and_then(DateTime::from_timestamp_micros)
                .ok_or_else(|| AdminError::BadRequest(format!("{raw} is not a cursor")))
        })
        .transpose()?;
    let oldest = now - TimeDelta::days(LOG_RETENTION_DAYS as i64);
    let since = filter.from.map_or(oldest, |from| from.max(oldest));
    let secrets: Vec<String> = sqlx::query_scalar(KEYS_SQL)
        .bind(member_id)
        .fetch_all(pool)
        .await
        .context("read the account's keys to hide them")?;
    let scope = Scope {
        member_id,
        since,
        until: filter.to.map_or(now, |to| to.min(now)),
        filter: &filter,
    };
    let (clients, clients_sampled_from) = match before {
        Some(_) => (None, None),
        None => {
            let (clients, capped) = clients(
                pool,
                &scope,
                block.as_ref().map(|block| block.blocked_at),
                &secrets,
            )
            .await?;
            (Some(clients), capped.then_some(CLIENT_SAMPLE))
        }
    };
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT l.ts, l.method, l.route, l.path, l.query, l.status,
            l.outcome_status, l.key_kind, l.user_agent, l.latency_ms,
            d.headers, d.body, d.body_bytes
         FROM api_request_log l
         LEFT JOIN api_request_detail d ON d.ts = l.ts AND d.request_id = l.request_id",
    );
    scope.push_where(&mut query);
    if let Some(before) = before {
        query.push(" AND l.ts < ").push_bind(before);
    }
    query
        .push(" ORDER BY l.ts DESC LIMIT ")
        .push_bind(PAGE_SIZE);
    let records: Vec<RequestRecord> = query
        .build_query_as()
        .fetch_all(pool)
        .await
        .context("read an account's requests")?;
    let next_cursor = (records.len() as i64 == PAGE_SIZE)
        .then(|| {
            records
                .last()
                .map(|record| record.ts.timestamp_micros().to_string())
        })
        .flatten();
    Ok(WasteRequests {
        block,
        retention_days: LOG_RETENTION_DAYS,
        clients,
        clients_sampled_from,
        items: records
            .into_iter()
            .map(|record| scrubbed(record, &secrets))
            .collect(),
        next_cursor,
    })
}

struct Scope<'a> {
    member_id: i64,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    filter: &'a WasteFilter,
}

impl Scope<'_> {
    fn push_where(&self, query: &mut QueryBuilder<'_, Postgres>) {
        let filter = self.filter;
        query
            .push(" WHERE l.member_id = ")
            .push_bind(self.member_id)
            .push(" AND l.ts >= ")
            .push_bind(self.since)
            .push(" AND l.ts < ")
            .push_bind(self.until);
        if let Some(route) = &filter.route {
            query
                .push(" AND coalesce(l.route, l.path) = ")
                .push_bind(route.clone());
        }
        if let Some(method) = &filter.method {
            query.push(" AND l.method = ").push_bind(method.clone());
        }
        if let Some(class) = filter.class {
            query.push(" AND ").push(class.predicate());
        }
        if let Some(kind) = &filter.key_kind {
            query.push(" AND l.key_kind = ").push_bind(kind.clone());
        }
        match filter.agent.as_deref() {
            Some("") => {
                query.push(" AND l.user_agent IS NULL");
            }
            Some(agent) => {
                query
                    .push(" AND l.user_agent = ")
                    .push_bind(agent.to_owned());
            }
            None => {}
        }
        if let Some(text) = filter.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            let text = text.to_lowercase();
            query
                .push(" AND (strpos(lower(l.path), ")
                .push_bind(text.clone())
                .push(") > 0 OR strpos(lower(coalesce(l.query, '')), ")
                .push_bind(text.clone())
                .push(") > 0 OR strpos(lower(coalesce(l.user_agent, '')), ")
                .push_bind(text)
                .push(") > 0)");
        }
    }
}

async fn clients(
    pool: &PgPool,
    scope: &Scope<'_>,
    blocked_at: Option<DateTime<Utc>>,
    secrets: &[String],
) -> Result<(Vec<Client>, bool), AdminError> {
    let mut query = QueryBuilder::<Postgres>::new(
        "SELECT recent.method, recent.route, recent.key_kind, recent.user_agent,
            count(*) AS requests,
            count(*) FILTER (WHERE recent.status >= 400) AS failed,
            CASE WHEN ",
    );
    query
        .push_bind(blocked_at)
        .push("::timestamptz IS NULL THEN NULL ELSE count(*) FILTER (WHERE recent.ts >= ")
        .push_bind(blocked_at)
        .push(
            ") END AS since_block, max(recent.ts) AS last_seen,
            (sum(count(*)) OVER ())::bigint AS sampled
         FROM (SELECT l.method, coalesce(l.route, l.path) AS route, l.key_kind,
                l.user_agent, l.status, l.ts
               FROM api_request_log l",
        );
    scope.push_where(&mut query);
    query
        .push(" ORDER BY l.ts DESC LIMIT ")
        .push_bind(CLIENT_SAMPLE)
        .push(") AS recent GROUP BY 1, 2, 3, 4 ORDER BY count(*) DESC LIMIT ")
        .push_bind(TOP_CLIENTS);
    let clients: Vec<Client> = query
        .build_query_as()
        .fetch_all(pool)
        .await
        .context("count the endpoints and user agents an account called")?;
    let capped = clients
        .first()
        .is_some_and(|client| client.sampled >= CLIENT_SAMPLE);
    let clients = clients
        .into_iter()
        .map(|client| Client {
            route: client.route.map(|route| hide_secrets(&route, secrets)),
            ..client
        })
        .collect();
    Ok((clients, capped))
}

fn scrubbed(record: RequestRecord, secrets: &[String]) -> WasteRequest {
    let (headers, hidden_headers) = split_headers(record.headers.as_ref(), secrets);
    WasteRequest {
        ts: record.ts,
        method: record.method,
        route: record.route,
        path: record.path.map(|path| hide_secrets(&path, secrets)),
        query: record.query.map(|query| hide_query(&query, secrets)),
        status: record.status,
        outcome_status: record.outcome_status,
        key_kind: record.key_kind,
        user_agent: record.user_agent,
        latency_ms: record.latency_ms,
        headers,
        hidden_headers,
        body: record.body.map(|body| hide_body(&body, secrets)),
        body_bytes: record.body_bytes,
    }
}

fn split_headers(
    headers: Option<&Value>,
    secrets: &[String],
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut shown = BTreeMap::new();
    let mut hidden = Vec::new();
    let Some(Value::Object(headers)) = headers else {
        return (shown, hidden);
    };
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if secret_name(&lower) || lower.contains("ip") || ADDRESS_HEADERS.contains(&lower.as_str())
        {
            hidden.push(name.clone());
            continue;
        }
        let text = match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        shown.insert(name.clone(), hide_secrets(&text, secrets));
    }
    (shown, hidden)
}

fn hide_query(query: &str, secrets: &[String]) -> String {
    let pairs: Vec<String> = query
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) if sensitive_field(name) => format!("{name}={HIDDEN}"),
            _ => pair.to_owned(),
        })
        .collect();
    hide_secrets(&pairs.join("&"), secrets)
}

fn hide_body(body: &str, secrets: &[String]) -> String {
    let shown = match serde_json::from_str::<Value>(body) {
        Ok(mut json) => {
            hide_json_fields(&mut json);
            json.to_string()
        }
        Err(_) if body.contains('=') && !body.contains(char::is_whitespace) => {
            hide_query(body, secrets)
        }
        Err(_) => body.to_owned(),
    };
    hide_secrets(&shown, secrets)
}

fn hide_json_fields(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            for (name, field) in fields.iter_mut() {
                if sensitive_field(name) {
                    *field = Value::String(HIDDEN.into());
                } else {
                    hide_json_fields(field);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(hide_json_fields),
        _ => {}
    }
}

fn sensitive_field(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    secret_name(&lower)
        || lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| ADDRESS_WORDS.contains(&word))
}

fn secret_name(lower: &str) -> bool {
    SECRET_NAME_PARTS.iter().any(|part| lower.contains(part))
}

fn hide_secrets(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|secret| secret.len() >= SHORTEST_SECRET)
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret.as_str(), HIDDEN)
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const SECRET: &str = "8b0e5a52-4c1e-4b8e-9d55-0d6f0f1c2a3b";

    fn secrets() -> Vec<String> {
        vec![SECRET.to_owned(), "short".to_owned()]
    }

    #[test]
    fn credential_and_address_headers_are_left_out() {
        let headers = json!({
            "user-agent": "Mozilla/5.0",
            "x-api-key": SECRET,
            "authorization": "[redacted]",
            "cookie": "a=b",
            "cf-connecting-ip": "1.2.3.4",
            "x-forwarded-for": "1.2.3.4",
            "x-starfish-session": "abc",
            "accept": "application/json",
            "referer": format!("https://example.com/?k={SECRET}"),
        });
        let (shown, hidden) = split_headers(Some(&headers), &secrets());
        assert_eq!(
            shown.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["accept", "referer", "user-agent"]
        );
        assert_eq!(shown["referer"], "https://example.com/?k=[hidden]");
        assert_eq!(hidden.len(), 6);
    }

    #[test]
    fn the_key_parameter_and_any_known_key_are_hidden() {
        assert_eq!(
            hide_query(&format!("uuid=abc&KEY={SECRET}&x=1"), &secrets()),
            "uuid=abc&KEY=[hidden]&x=1"
        );
        assert_eq!(
            hide_query(&format!("other={SECRET}"), &secrets()),
            "other=[hidden]"
        );
    }

    #[test]
    fn query_parameters_named_like_credentials_or_addresses_are_hidden() {
        assert_eq!(
            hide_query(
                "uuid=abc&token=t1&session=s1&client_ip=1.2.3.4&name=x",
                &secrets()
            ),
            "uuid=abc&token=[hidden]&session=[hidden]&client_ip=[hidden]&name=x"
        );
    }

    #[test]
    fn json_fields_named_like_credentials_are_hidden_at_any_depth() {
        let body = r#"{"uuids":["a","b"],"auth":{"api_key":"third-party","password":"p"},"clientIp":"1.2.3.4","description":"keep"}"#;
        let shown: Value = serde_json::from_str(&hide_body(body, &secrets())).unwrap();
        assert_eq!(
            shown,
            json!({
                "uuids": ["a", "b"],
                "auth": "[hidden]",
                "clientIp": "[hidden]",
                "description": "keep",
            })
        );
        let nested: Value =
            serde_json::from_str(&hide_body(r#"[{"player":"x","api_key":"k"}]"#, &secrets()))
                .unwrap();
        assert_eq!(nested, json!([{"player": "x", "api_key": "[hidden]"}]));
    }

    #[test]
    fn form_bodies_hide_like_queries_and_text_keeps_only_known_keys_hidden() {
        assert_eq!(
            hide_body("a=1&password=p", &secrets()),
            "a=1&password=[hidden]"
        );
        assert_eq!(
            hide_body(&format!("plain text with {SECRET}"), &secrets()),
            "plain text with [hidden]"
        );
    }

    #[test]
    fn address_headers_beyond_the_usual_ones_are_left_out() {
        let headers = json!({
            "via": "1.1 proxy",
            "x-envoy-external-address": "1.2.3.4",
            "x-real-ip": "1.2.3.4",
            "content-type": "application/json",
        });
        let (shown, hidden) = split_headers(Some(&headers), &secrets());
        assert_eq!(shown.keys().collect::<Vec<_>>(), vec!["content-type"]);
        assert_eq!(hidden.len(), 3);
    }

    #[test]
    fn short_strings_are_never_treated_as_keys() {
        assert_eq!(hide_secrets("a short body", &secrets()), "a short body");
    }

    async fn blocked(redis: &RedisPool, member_id: i64) {
        let waste = waste::Waste {
            member_id,
            reason: waste::Reason::Lookup,
            player: "a",
            route: None,
            user_agent: None,
        };
        let now = Utc::now();
        for _ in 0..waste::ALLOWANCE as i64 {
            waste::charge(&mut redis.connection(), &waste, now)
                .await
                .unwrap();
        }
    }

    async fn unblock(redis: &RedisPool, member_id: i64) {
        let mut conn = redis.connection();
        waste::lift(&mut conn, member_id).await.unwrap();
        let _: i64 = redis::cmd("DEL")
            .arg(format!("waste:strikes:personal:{member_id}"))
            .query_async(&mut conn)
            .await
            .unwrap();
    }

    async fn logged(pool: &PgPool, member_id: i64, ts: DateTime<Utc>, query: &str) -> uuid::Uuid {
        let request_id = uuid::Uuid::new_v4();
        sqlx::query(
            "INSERT INTO api_request_log
               (ts, member_id, key_kind, ip, method, path, route, query, status, user_agent, request_id)
             VALUES ($1, $2, 'personal', '1.2.3.4', 'GET', '/v3/player', '/v3/player', $3, 200,
               'Mozilla/5.0', $4)",
        )
        .bind(ts)
        .bind(member_id)
        .bind(query)
        .bind(request_id)
        .execute(pool)
        .await
        .unwrap();
        request_id
    }

    async fn detail_partition(pool: &PgPool, at: DateTime<Utc>) {
        let from = at.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS api_request_detail_{} PARTITION OF api_request_detail
             FOR VALUES FROM ('{from}') TO ('{}')",
            from.format("%Y%m%d"),
            from + TimeDelta::days(1)
        ))
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_blocked_key_shows_its_requests_without_its_secrets() {
        let Some(pool) = crate::routes::accounts::test_db::pool().await else {
            return;
        };
        let Some(redis) = std::env::var("REDIS_URL").ok() else {
            return;
        };
        let redis = RedisPool::connect(&redis).await.unwrap();
        let key = crate::routes::accounts::test_db::unique_key();
        let member_id = crate::routes::accounts::test_db::member(&pool, &key)
            .await
            .member_id
            .unwrap();
        let before = Utc::now() - TimeDelta::seconds(30);
        let request = logged(&pool, member_id, before, &format!("uuid=x&key={key}")).await;
        detail_partition(&pool, before).await;
        sqlx::query(
            "INSERT INTO api_request_detail (request_id, ts, member_id, headers, body, body_bytes)
             VALUES ($1, $2, $3, $4, $5, 10)",
        )
        .bind(request)
        .bind(before)
        .bind(member_id)
        .bind(json!({"x-api-key": key, "accept": "*/*", "cf-connecting-ip": "1.2.3.4"}))
        .bind(format!("{{\"key\":\"{key}\"}}"))
        .execute(&pool)
        .await
        .unwrap();
        blocked(&redis, member_id).await;
        let after = Utc::now() + TimeDelta::seconds(1);
        logged(&pool, member_id, after, "uuid=y").await;

        let answer = waste_requests(
            &pool,
            &redis,
            member_id,
            WasteFilter::default(),
            after + TimeDelta::seconds(1),
        )
        .await;
        unblock(&redis, member_id).await;
        let answer = answer.unwrap();
        let text = serde_json::to_string(&answer).unwrap();
        assert!(!text.contains(&key), "{text}");
        assert!(!text.contains("1.2.3.4"), "{text}");
        assert_eq!(answer.items.len(), 2);
        assert_eq!(answer.items[0].query.as_deref(), Some("uuid=y"));
        let first = &answer.items[1];
        assert_eq!(first.query.as_deref(), Some("uuid=x&key=[hidden]"));
        assert_eq!(first.headers.keys().collect::<Vec<_>>(), vec!["accept"]);
        assert_eq!(first.hidden_headers.len(), 2);
        assert_eq!(first.body.as_deref(), Some("{\"key\":\"[hidden]\"}"));
        let clients = answer.clients.as_ref().unwrap();
        assert_eq!(clients.len(), 1);
        assert_eq!((clients[0].requests, clients[0].since_block), (2, Some(1)));
        assert!(answer.block.is_some());
        assert_eq!(answer.next_cursor, None);
    }

    #[tokio::test]
    async fn a_key_that_is_not_blocked_shows_its_requests_filtered() {
        let Some(pool) = crate::routes::accounts::test_db::pool().await else {
            return;
        };
        let Some(redis) = std::env::var("REDIS_URL").ok() else {
            return;
        };
        let redis = RedisPool::connect(&redis).await.unwrap();
        let key = crate::routes::accounts::test_db::unique_key();
        let member_id = crate::routes::accounts::test_db::member(&pool, &key)
            .await
            .member_id
            .unwrap();
        let now = Utc::now();
        logged(&pool, member_id, now - TimeDelta::seconds(20), "uuid=first").await;
        logged(
            &pool,
            member_id,
            now - TimeDelta::seconds(10),
            "uuid=second",
        )
        .await;
        let ask = |filter: WasteFilter| waste_requests(&pool, &redis, member_id, filter, now);

        let all = ask(WasteFilter::default()).await.unwrap();
        assert!(all.block.is_none());
        assert_eq!(all.items.len(), 2);
        let clients = all.clients.unwrap();
        assert_eq!((clients[0].requests, clients[0].since_block), (2, None));

        let searched = ask(WasteFilter {
            q: Some("SECOND".into()),
            ..WasteFilter::default()
        })
        .await
        .unwrap();
        assert_eq!(searched.items.len(), 1);
        assert_eq!(searched.items[0].query.as_deref(), Some("uuid=second"));

        let no_agent = ask(WasteFilter {
            agent: Some(String::new()),
            ..WasteFilter::default()
        })
        .await
        .unwrap();
        assert!(no_agent.items.is_empty());

        let failed = ask(WasteFilter {
            class: Some(StatusClass::Error),
            ..WasteFilter::default()
        })
        .await
        .unwrap();
        assert!(failed.items.is_empty());

        let earlier = ask(WasteFilter {
            to: Some(now - TimeDelta::seconds(15)),
            ..WasteFilter::default()
        })
        .await
        .unwrap();
        assert_eq!(earlier.items.len(), 1);
        assert_eq!(earlier.items[0].query.as_deref(), Some("uuid=first"));
        assert_eq!(earlier.clients.unwrap()[0].requests, 1);

        let older = ask(WasteFilter {
            cursor: Some(all.items[0].ts.timestamp_micros().to_string()),
            ..WasteFilter::default()
        })
        .await
        .unwrap();
        assert!(older.clients.is_none());
        assert_eq!(older.items[0].query.as_deref(), Some("uuid=first"));
    }

    #[test]
    fn missing_detail_shows_no_headers() {
        let (shown, hidden) = split_headers(None, &secrets());
        assert!(shown.is_empty() && hidden.is_empty());
    }
}
