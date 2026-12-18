use std::env;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde_json::{Map, Value};
use tokio::task::JoinHandle;

use reqlog::{
    Caller, Cause, Client, Detail, KEY_PREFIX_CHARS, KeyKind, LogEntry, MAX_REQUEST_BODY, Origin,
    Recorded, RequestContext, SHUTDOWN_DRAIN, STORED_BODY_BYTES, SUBJECT_SOURCES_ENV, StoredText,
    SubjectSources, WriterConfig,
};

pub use reqlog::RequestLog;

use crate::state::AppState;

const MAX_PATH_BYTES: usize = 1024;
const MAX_QUERY_BYTES: usize = 2048;
const MAX_USER_AGENT_BYTES: usize = 512;
const HEALTH_PATH: &str = "/health";
const REQUEST_ID_HEADER: &str = "x-request-id";
const API_KEY_HEADER: &str = "x-api-key";
const SESSION_HEADER: &str = "x-starfish-session";
const AUTHORIZATION_HEADER: &str = "authorization";
const CLIENT_IP_HEADER: &str = "cf-connecting-ip";
const FORWARDED_FOR_HEADER: &str = "x-forwarded-for";
const COUNTRY_HEADER: &str = "cf-ipcountry";
const USER_AGENT_HEADER: &str = "user-agent";
const REDACTED: &str = "[redacted]";
const KEY_QUERY_PREFIX: &str = "key=";
const FIRST_ERROR_STATUS: u16 = StatusCode::BAD_REQUEST.as_u16();

struct RequestFacts {
    method: String,
    path: String,
    route: Option<String>,
    query: Option<String>,
    client: Client,
    credential_presented: bool,
    headers: Value,
}

/// How long a request body may go without sending a byte before it is cut off.
const BODY_IDLE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(15)
};

/// Watches a request body as the handler reads it, keeping only the start for the log.
/// Only that start is read before the handler runs, so a caller who stalls mid-upload
/// holds no more than the handler itself would, and only until the idle timeout.
#[derive(Default)]
struct BodyTap {
    declared: Option<u64>,
    kept: Mutex<Vec<u8>>,
    seen: AtomicUsize,
    stalled: AtomicBool,
}

struct Exchange {
    facts: RequestFacts,
    body: Arc<BodyTap>,
    status: u16,
    latency_ms: i32,
    error_body: Option<String>,
    recorded: Recorded,
}

pub fn start(state: &AppState) -> Result<(RequestLog, JoinHandle<()>)> {
    let sources = subject_sources()?;
    let pool = state.db.pool().clone();
    let partitions_ready = reqlog::partitions::spawn_maintenance(pool.clone());
    let (log, receiver) = reqlog::channel();
    let writer = reqlog::spawn_writer(
        WriterConfig {
            pool,
            redis: state.redis.connection(),
            sources,
            partitions_ready,
        },
        receiver,
    );
    Ok((log, writer))
}

pub async fn drain(writer: JoinHandle<()>) {
    match tokio::time::timeout(SHUTDOWN_DRAIN, writer).await {
        Ok(Ok(())) => tracing::info!("request log drained"),
        Ok(Err(e)) => tracing::error!("request log writer failed: {e}"),
        Err(_) => tracing::warn!("request log drain timed out; unwritten entries were lost"),
    }
}

pub async fn log_requests(State(log): State<RequestLog>, request: Request, next: Next) -> Response {
    if request.uri().path() == HEALTH_PATH {
        let (parts, _) = request.into_parts();
        return next.run(Request::from_parts(parts, Body::empty())).await;
    }
    let started = Instant::now();
    let facts = RequestFacts::capture(&request);
    let (parts, body) = request.into_parts();
    let tap = Arc::new(BodyTap::declaring(body.size_hint().exact()));
    let context = Arc::new(RequestContext::new(facts.origin()));
    let body = tap.capture(body).await;
    let mut response = if tap.declared_too_large() {
        StatusCode::PAYLOAD_TOO_LARGE.into_response()
    } else if tap.stalled.load(Ordering::Relaxed) {
        StatusCode::REQUEST_TIMEOUT.into_response()
    } else {
        reqlog::scope(context.clone(), next.run(Request::from_parts(parts, body))).await
    };
    if tap.stalled.load(Ordering::Relaxed) && response.status() == StatusCode::BAD_REQUEST {
        response = StatusCode::REQUEST_TIMEOUT.into_response();
    }
    let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
    let status = response.status().as_u16();
    let (mut response, error_body) = capture_error_body(response).await;
    let exchange = Exchange {
        facts,
        body: tap,
        status,
        latency_ms,
        error_body,
        recorded: context.take(),
    };
    let entry = exchange.into_entry();
    response.headers_mut().insert(
        REQUEST_ID_HEADER,
        HeaderValue::from_str(&entry.request_id.to_string())
            .expect("a uuid is always a valid header value"),
    );
    log.submit(entry);
    response
}

impl RequestFacts {
    fn origin(&self) -> Origin {
        Origin {
            route: self.route.clone(),
            user_agent: self.client.user_agent.clone(),
        }
    }

    fn capture(request: &Request) -> Self {
        let headers = request.headers();
        let key = api_key(request);
        Self {
            method: request.method().as_str().to_owned(),
            path: bounded(request.uri().path(), MAX_PATH_BYTES),
            route: request
                .extensions()
                .get::<MatchedPath>()
                .map(|matched| matched.as_str().to_owned()),
            query: request.uri().query().map(|q| bounded(q, MAX_QUERY_BYTES)),
            client: Client {
                ip: client_ip(headers),
                country: header_text(headers, COUNTRY_HEADER),
                user_agent: header_text(headers, USER_AGENT_HEADER)
                    .map(|agent| bounded(&agent, MAX_USER_AGENT_BYTES)),
                key_prefix: key
                    .as_deref()
                    .map(|key| key.chars().take(KEY_PREFIX_CHARS).collect()),
            },
            credential_presented: key.is_some()
                || headers.contains_key(SESSION_HEADER)
                || headers.contains_key(AUTHORIZATION_HEADER),
            headers: header_json(headers),
        }
    }
}

/// Callers who never proved who they are keep only the start of their body, so junk
/// uploads cannot fill the request log.
const ANONYMOUS_BODY_BYTES: usize = 1024;

impl BodyTap {
    fn declaring(declared: Option<u64>) -> Self {
        Self {
            declared,
            ..Self::default()
        }
    }

    fn declared_too_large(&self) -> bool {
        self.declared
            .is_some_and(|declared| declared > MAX_REQUEST_BODY as u64)
    }

    /// Reads the part of the body the log keeps, then hands the handler a body that
    /// replays that part and streams the rest.
    async fn capture(self: &Arc<Self>, body: Body) -> Body {
        let mut stream = body.into_data_stream();
        let mut early = Vec::new();
        let mut rest = Some(());
        while self.seen.load(Ordering::Relaxed) < STORED_BODY_BYTES {
            match self.next(&mut stream).await {
                Some(Ok(chunk)) => early.push(Ok(chunk)),
                Some(Err(error)) => {
                    early.push(Err(error));
                    rest = None;
                    break;
                }
                None => {
                    rest = None;
                    break;
                }
            }
        }
        let tap = self.clone();
        let rest = futures_util::stream::unfold(rest.map(|()| stream), move |stream| {
            let tap = tap.clone();
            async move {
                let mut stream = stream?;
                match tap.next(&mut stream).await? {
                    Ok(chunk) => Some((Ok(chunk), Some(stream))),
                    Err(error) => Some((Err(error), None)),
                }
            }
        });
        Body::from_stream(futures_util::stream::iter(early).chain(rest))
    }

    async fn next(
        &self,
        stream: &mut axum::body::BodyDataStream,
    ) -> Option<Result<Bytes, axum::Error>> {
        match tokio::time::timeout(BODY_IDLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                self.record(&chunk);
                Some(Ok(chunk))
            }
            Ok(Some(Err(error))) => Some(Err(error)),
            Ok(None) => None,
            Err(_) => {
                self.stalled.store(true, Ordering::Relaxed);
                let stalled = std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the request body stopped arriving",
                );
                Some(Err(axum::Error::new(stalled)))
            }
        }
    }

    fn record(&self, chunk: &[u8]) {
        self.seen.fetch_add(chunk.len(), Ordering::Relaxed);
        let mut kept = self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let room = STORED_BODY_BYTES.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..room.min(chunk.len())]);
    }

    fn bytes(&self) -> Bytes {
        Bytes::from(
            self.kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        )
    }

    fn size(&self) -> usize {
        let seen = self.seen.load(Ordering::Relaxed);
        self.declared.map_or(seen, |declared| {
            (declared.min(usize::MAX as u64) as usize).max(seen)
        })
    }
}

impl Exchange {
    fn into_entry(self) -> LogEntry {
        let ts = reqlog::now();
        let route_matched = self.facts.route.is_some();
        let outcome = self.recorded.outcome;
        let semantic_status = outcome.map_or(self.status, |outcome| outcome.status);
        let cause = outcome
            .map(|outcome| outcome.cause)
            .or(self.recorded.cause)
            .unwrap_or_else(|| Cause::from_status(semantic_status, route_matched));
        let caller = self.recorded.caller.unwrap_or_else(|| {
            Caller::anonymous(match self.facts.credential_presented {
                true => KeyKind::Unverified,
                false => KeyKind::None,
            })
        });
        let error = match self.status {
            FIRST_ERROR_STATUS.. => self.error_body,
            _ => outcome.map(|outcome| outcome.reason.to_owned()),
        };
        let accepted = route_matched && semantic_status < FIRST_ERROR_STATUS;
        let body = self.body.bytes();
        let received = self.body.size();
        let identified = caller.member_id.is_some() || caller.key_kind == KeyKind::Internal;
        let kept_body = match identified {
            true => &body[..],
            false => &body[..body.len().min(ANONYMOUS_BODY_BYTES)],
        };
        LogEntry {
            request_id: reqlog::request_id_for(ts),
            ts,
            method: self.facts.method,
            path: self.facts.path,
            route: self.facts.route,
            query: self.facts.query,
            client: self.facts.client,
            caller,
            status: self.status,
            outcome_status: outcome
                .map(|outcome| outcome.status)
                .filter(|status| *status != self.status),
            cause,
            latency_ms: self.latency_ms,
            error,
            detail: Detail::capture(
                self.facts.headers,
                kept_body,
                received,
                accepted,
                self.recorded.server_error,
            ),
        }
    }
}

async fn capture_error_body(response: Response) -> (Response, Option<String>) {
    if response.status().as_u16() < FIRST_ERROR_STATUS {
        return (response, None);
    }
    let (parts, body) = response.into_parts();
    match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => {
            let error = (!bytes.is_empty()).then(|| StoredText::decode(&bytes).text);
            (Response::from_parts(parts, Body::from(bytes)), error)
        }
        Err(e) => {
            tracing::warn!("error response body could not be read for the request log: {e}");
            (Response::from_parts(parts, Body::empty()), None)
        }
    }
}

fn bounded(text: &str, limit: usize) -> String {
    text[..text.floor_char_boundary(limit)].to_owned()
}

fn header_json(headers: &HeaderMap) -> Value {
    let mut out = Map::new();
    for (name, value) in headers {
        let value = match name.as_str() {
            AUTHORIZATION_HEADER => REDACTED.into(),
            _ => String::from_utf8_lossy(value.as_bytes()),
        };
        match out.get_mut(name.as_str()) {
            Some(Value::String(existing)) => {
                existing.push_str(", ");
                existing.push_str(&value);
            }
            _ => {
                out.insert(name.as_str().to_owned(), Value::String(value.into_owned()));
            }
        }
    }
    Value::Object(out)
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

/// The address a per-client limit is keyed on. One IPv6 subscriber usually holds a whole
/// /64, so its addresses share one key.
pub(crate) fn limit_key(ip: Option<IpAddr>) -> String {
    match ip {
        Some(IpAddr::V6(v6)) if v6.to_ipv4_mapped().is_none() => {
            let segments = v6.segments();
            format!(
                "{:x}:{:x}:{:x}:{:x}::/64",
                segments[0], segments[1], segments[2], segments[3]
            )
        }
        Some(IpAddr::V6(v6)) => v6
            .to_ipv4_mapped()
            .map_or_else(String::new, |v4| v4.to_string()),
        Some(ip) => ip.to_string(),
        None => "unknown".to_string(),
    }
}

pub(crate) fn client_ip(headers: &HeaderMap) -> Option<IpAddr> {
    headers
        .get(CLIENT_IP_HEADER)
        .or_else(|| headers.get(FORWARDED_FOR_HEADER))
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .and_then(|value| value.trim().parse().ok())
}

fn api_key(request: &Request) -> Option<String> {
    if let Some(header) = request
        .headers()
        .get(API_KEY_HEADER)
        .and_then(|value| value.to_str().ok())
    {
        return Some(header.to_owned());
    }
    request
        .uri()
        .query()?
        .split('&')
        .find_map(|pair| pair.strip_prefix(KEY_QUERY_PREFIX).map(str::to_owned))
}

fn subject_sources() -> Result<SubjectSources> {
    let Ok(raw) = env::var(SUBJECT_SOURCES_ENV) else {
        return Ok(SubjectSources::All);
    };
    raw.parse()
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("invalid {SUBJECT_SOURCES_ENV}"))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod limit_key_tests {
    use super::limit_key;

    #[test]
    fn ipv6_addresses_in_one_slash_64_share_a_key() {
        let a = limit_key(Some("2001:db8:1:2:aaaa::1".parse().unwrap()));
        let b = limit_key(Some("2001:db8:1:2:ffff:ffff:ffff:ffff".parse().unwrap()));
        assert_eq!(a, b);
        assert_eq!(a, "2001:db8:1:2::/64");
        assert_ne!(a, limit_key(Some("2001:db8:1:3::1".parse().unwrap())));
    }

    #[test]
    fn ipv4_and_mapped_ipv4_keep_the_full_address() {
        assert_eq!(limit_key(Some("1.2.3.4".parse().unwrap())), "1.2.3.4");
        assert_eq!(
            limit_key(Some("::ffff:1.2.3.4".parse().unwrap())),
            "1.2.3.4"
        );
        assert_eq!(limit_key(None), "unknown");
    }
}

#[cfg(test)]
mod body_tests {
    use axum::Router;
    use axum::body::{Body, Bytes};
    use axum::http::{Request, StatusCode};
    use axum::routing::post;
    use futures_util::StreamExt;
    use tower::ServiceExt;

    use super::log_requests;

    fn app() -> (Router, reqlog::LogReceiver) {
        let (log, receiver) = reqlog::channel();
        let app = Router::new()
            .route(
                "/echo",
                post(|body: Bytes| async move { body.len().to_string() }),
            )
            .route("/ignore", post(|| async { "ignored" }))
            .layer(axum::middleware::from_fn_with_state(log, log_requests));
        (app, receiver)
    }

    async fn send(path: &str, body: Body) -> (StatusCode, String) {
        let (app, _receiver) = app();
        let response = app
            .oneshot(Request::post(path).body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let text = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&text).into_owned())
    }

    fn stalling_after(bytes: usize) -> Body {
        let first = futures_util::stream::once(async move {
            Ok::<_, std::io::Error>(Bytes::from(vec![b'a'; bytes]))
        });
        Body::from_stream(first.chain(futures_util::stream::pending()))
    }

    #[tokio::test]
    async fn handlers_receive_small_and_large_bodies_whole() {
        assert_eq!(
            send("/echo", Body::from("hello")).await,
            (StatusCode::OK, "5".into())
        );
        let large = vec![b'a'; 300 * 1024];
        let chunks = futures_util::stream::iter(
            large
                .chunks(8 * 1024)
                .map(|chunk| Ok::<_, std::io::Error>(Bytes::copy_from_slice(chunk)))
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            send("/echo", Body::from_stream(chunks)).await,
            (StatusCode::OK, (300 * 1024).to_string())
        );
    }

    #[tokio::test]
    async fn a_body_that_stalls_before_the_logged_prefix_times_out() {
        let (status, _) = send("/ignore", stalling_after(1024)).await;
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    }

    #[tokio::test]
    async fn a_body_that_stalls_while_the_handler_reads_times_out() {
        let (status, _) = send("/echo", stalling_after(100 * 1024)).await;
        assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    }

    #[tokio::test]
    async fn a_stalled_body_the_handler_ignores_does_not_hold_the_request() {
        let (status, text) = send("/ignore", stalling_after(100 * 1024)).await;
        assert_eq!((status, text.as_str()), (StatusCode::OK, "ignored"));
    }

    #[tokio::test]
    async fn a_declared_length_over_the_limit_is_refused() {
        let (status, _) = send("/ignore", Body::from(vec![b'a'; 3 * 1024 * 1024])).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }
}
