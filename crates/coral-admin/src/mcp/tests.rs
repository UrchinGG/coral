use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, Response, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use database::AccessRank;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use url::Url;

use super::McpState;
use crate::auth::{AuthConfig, StaffRanks};
use crate::boot::BootSource;
use crate::coverage::{Coverage, CoverageCache};
use crate::error::AdminError;
use crate::perimeter;
use crate::session::SESSION_COOKIE;
use crate::session::tests::MemorySessions;

const BASE: &str = "https://admin.example";
const CALLBACK: &str = "http://127.0.0.1:4000/callback";
const VERIFIER: &str = "a-verifier-that-is-long-enough-to-be-allowed-by-the-spec";
const UUID: &str = "94589c87999b4a7ab3add2ae50711e64";
const OWNER: i64 = 1;
const HELPER: i64 = 2;
const MEMBER: i64 = 3;

#[derive(Default)]
struct Ranks(Mutex<HashMap<i64, AccessRank>>, AtomicBool);

#[async_trait::async_trait]
impl StaffRanks for Ranks {
    async fn rank(&self, discord_id: i64) -> Result<AccessRank, AdminError> {
        if self.1.load(Ordering::Relaxed) {
            return Err(AdminError::Database("secret".into()));
        }
        let ranks = self.0.lock().unwrap();
        let rank = ranks.get(&discord_id).copied();
        Ok(rank.unwrap_or(AccessRank::Default))
    }
}

struct Site {
    app: Router,
    sessions: Arc<MemorySessions>,
    ranks: Arc<Ranks>,
    mcp: McpState,
}

struct App {
    client_id: String,
    tokens: Value,
}

fn stub_api() -> Router {
    let player = || async {
        Json(json!({ "name": "oJugg", "last_ip": "1.2.3.4", "keys": { "personal": "secret" } }))
    };
    Router::new()
        .route("/players/{uuid}", get(player).post(|| async { "changed" }))
        .route(
            "/requests/query",
            post(|Json(body): Json<Value>| async { Json(body) }),
        )
        .route(
            "/traffic/summary",
            get(|| async { Json(json!({ "total": 5 })) }),
        )
        .route(
            "/traffic/hypixel-callers",
            get(|| async { Json(json!({ "kinds": [] })) }),
        )
        .route(
            "/status/budgets",
            get(|| async { AdminError::Database("secret".into()) }),
        )
        .route(
            "/status/{view}",
            get(|| async { Json(json!({ "ok": true })) }),
        )
}

impl Site {
    fn new() -> Self {
        let sessions = Arc::new(MemorySessions::default());
        let ranks = Arc::new(Ranks::default());
        ranks.0.lock().unwrap().insert(HELPER, AccessRank::Helper);
        let auth = Arc::new(AuthConfig {
            owner_ids: HashSet::from([OWNER]),
            base_url: Url::parse(BASE).unwrap(),
            sessions: sessions.clone(),
            ranks: ranks.clone(),
        });
        let coverage = CoverageCache::fixed(Coverage::default());
        let boot = BootSource::new(None, coverage, Vec::new());
        let mcp = McpState::unstored(auth.clone());
        Self {
            app: perimeter::router(auth, boot, stub_api(), mcp.clone()),
            mcp,
            sessions,
            ranks,
        }
    }

    async fn send(&self, request: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(request).await.unwrap()
    }

    async fn form(&self, path: &str, fields: &[(&str, &str)]) -> (StatusCode, Value) {
        let mut body = url::form_urlencoded::Serializer::new(String::new());
        body.extend_pairs(fields);
        let request = Request::post(path)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body.finish().into())
            .unwrap();
        answer(self.send(request).await).await
    }

    async fn dashboard(&self, who: i64, method: &str, path: &str) -> (StatusCode, Value) {
        let cookie = format!("{SESSION_COOKIE}={}", self.sessions.sign_in(who));
        let request = Request::builder()
            .method(method)
            .uri(format!("/dashboard/api{path}"))
            .header(header::COOKIE, cookie)
            .header("sec-fetch-site", "same-origin")
            .header(header::ORIGIN, BASE)
            .body(Body::empty())
            .unwrap();
        answer(self.send(request).await).await
    }

    async fn register(&self, redirect: &str) -> (StatusCode, Value) {
        let body = json!({ "client_name": "Claude Code", "redirect_uris": [redirect] });
        let request = Request::post("/oauth/register")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string().into())
            .unwrap();
        answer(self.send(request).await).await
    }

    async fn authorize(&self, client_id: &str, changes: &[(&str, &str)]) -> Response<Body> {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
        let mut fields = HashMap::from([
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", CALLBACK),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "app-state"),
            ("resource", "https://admin.example/mcp"),
        ]);
        fields.extend(changes.iter().copied());
        let url = Url::parse_with_params("https://x/oauth/authorize", fields).unwrap();
        let target = format!("{}?{}", url.path(), url.query().unwrap());
        self.send(Request::get(target).body(Body::empty()).unwrap())
            .await
    }

    /// Registers and asks to sign in, returning the client and the request to answer.
    async fn ask(&self) -> (String, String) {
        let (_, client) = self.register(CALLBACK).await;
        let client_id = client["client_id"].as_str().unwrap().to_owned();
        let page = location(&self.authorize(&client_id, &[]).await);
        assert!(
            page.as_str()
                .starts_with("https://admin.example/dashboard/connect?")
        );
        (client_id, param(&page, "request").unwrap())
    }

    async fn code(&self, who: i64) -> (String, String) {
        let (client_id, request) = self.ask().await;
        let path = format!("/connections/requests/{request}/approve");
        let (status, body) = self.dashboard(who, "POST", &path).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let back = Url::parse(body["redirect_to"].as_str().unwrap()).unwrap();
        assert!(back.as_str().starts_with(CALLBACK));
        assert_eq!(param(&back, "state").as_deref(), Some("app-state"));
        (client_id, param(&back, "code").unwrap())
    }

    async fn exchange(&self, client: &str, code: &str, verifier: &str) -> (StatusCode, Value) {
        let fields = [
            ("grant_type", "authorization_code"),
            ("client_id", client),
            ("code", code),
            ("redirect_uri", CALLBACK),
            ("code_verifier", verifier),
        ];
        self.form("/oauth/token", &fields).await
    }

    async fn refresh(&self, client: &str, token: &str) -> (StatusCode, Value) {
        let fields = [
            ("grant_type", "refresh_token"),
            ("client_id", client),
            ("refresh_token", token),
        ];
        self.form("/oauth/token", &fields).await
    }

    async fn connect(&self, who: i64) -> App {
        let (client_id, code) = self.code(who).await;
        let (status, tokens) = self.exchange(&client_id, &code, VERIFIER).await;
        assert_eq!(status, StatusCode::OK, "{tokens}");
        App { client_id, tokens }
    }

    async fn rpc(&self, token: &str, method: &str, params: Value) -> (StatusCode, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = Request::post("/mcp")
            .header(header::HOST, "admin.example")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("mcp-protocol-version", "2025-06-18")
            .body(body.to_string().into())
            .unwrap();
        answer(self.send(request).await).await
    }

    async fn tool(&self, token: &str, name: &str, arguments: Value) -> Value {
        let params = json!({ "name": name, "arguments": arguments });
        self.rpc(token, "tools/call", params).await.1
    }
}

impl App {
    fn access(&self) -> &str {
        self.tokens["access_token"].as_str().unwrap()
    }

    fn refresh(&self) -> &str {
        self.tokens["refresh_token"].as_str().unwrap()
    }
}

async fn answer(response: Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn location(response: &Response<Body>) -> Url {
    Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
}

fn param(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn tool_names(list: &Value) -> Vec<&str> {
    let tools = list["result"]["tools"].as_array().unwrap();
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_stranger_is_pointed_at_the_sign_in() {
    let site = Site::new();
    let request = Request::post("/mcp").body(Body::empty()).unwrap();
    let response = site.send(request).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()[header::WWW_AUTHENTICATE]
        .to_str()
        .unwrap();
    let metadata = "https://admin.example/.well-known/oauth-protected-resource/mcp";
    assert!(challenge.contains(metadata), "{challenge}");
    let request = Request::get(Url::parse(metadata).unwrap().path());
    let (_, resource) = answer(site.send(request.body(Body::empty()).unwrap()).await).await;
    assert_eq!(resource["resource"], "https://admin.example/mcp");
    assert_eq!(resource["authorization_servers"], json!([BASE]));
}

#[tokio::test]
async fn the_dashboard_cookie_does_not_open_the_mcp_server() {
    let site = Site::new();
    let request = Request::post("/mcp")
        .header(
            header::COOKIE,
            format!("{SESSION_COOKIE}={}", site.sessions.sign_in(OWNER)),
        )
        .body(Body::empty())
        .unwrap();
    assert_eq!(site.send(request).await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn an_owner_connects_an_app_and_reads_without_keys_or_ips() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    let hello = json!({
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": { "name": "test", "version": "1" },
    });
    let (status, hello) = site.rpc(app.access(), "initialize", hello).await;
    assert_eq!(status, StatusCode::OK, "{hello}");
    assert_eq!(hello["result"]["serverInfo"]["name"], "urchin");
    let (_, list) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(tool_names(&list).len(), 7, "{list}");
    let player = site
        .tool(app.access(), "get_player", json!({ "uuid": UUID }))
        .await;
    assert_eq!(
        player["result"]["content"][0]["text"],
        r#"{"name":"oJugg"}"#
    );
    let rows = site
        .tool(app.access(), "query_requests", json!({ "status": 500 }))
        .await;
    let rows = rows["result"]["content"][0]["text"].as_str().unwrap();
    let rows: Value = serde_json::from_str(rows).unwrap();
    assert_eq!(rows, json!({ "limit": 25, "status": 500 }));
}

#[tokio::test]
async fn browsers_on_other_sites_are_refused_even_with_a_token() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    let request = Request::post("/mcp")
        .header(header::HOST, "admin.example")
        .header(header::ORIGIN, "https://evil.example")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.access()))
        .body(Body::empty())
        .unwrap();
    assert_eq!(site.send(request).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_helper_gets_only_what_their_rank_allows() {
    let site = Site::new();
    let app = site.connect(HELPER).await;
    let (_, list) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(
        tool_names(&list),
        ["search", "get_player", "get_account", "traffic"]
    );
    let hidden = site.tool(app.access(), "query_requests", json!({})).await;
    assert!(hidden["error"].is_object(), "{hidden}");
    let summary = site
        .tool(app.access(), "traffic", json!({ "view": "summary" }))
        .await;
    assert_eq!(summary["result"]["isError"], true, "{summary}");
}

#[tokio::test]
async fn an_admin_sees_hypixel_callers_but_not_the_request_log() {
    let site = Site::new();
    let app = site.connect(HELPER).await;
    let ranks = &site.ranks.0;
    ranks.lock().unwrap().insert(HELPER, AccessRank::Admin);
    let (_, list) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(
        tool_names(&list),
        [
            "search",
            "get_player",
            "get_account",
            "status",
            "traffic",
            "hypixel"
        ]
    );
    let callers = site
        .tool(app.access(), "hypixel", json!({ "view": "callers" }))
        .await;
    assert_eq!(callers["result"]["isError"], false, "{callers}");
}

#[tokio::test]
async fn losing_the_staff_rank_cuts_the_app_off_at_once() {
    let site = Site::new();
    let app = site.connect(HELPER).await;
    site.ranks.0.lock().unwrap().clear();
    let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = site.refresh(&app.client_id, app.refresh()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn members_cannot_answer_a_sign_in_and_other_sites_cannot_answer_for_staff() {
    let site = Site::new();
    let (_, request) = site.ask().await;
    let path = format!("/connections/requests/{request}/approve");
    let (status, _) = site.dashboard(MEMBER, "POST", &path).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let forged = Request::post(format!("/dashboard/api{path}"))
        .header(
            header::COOKIE,
            format!("{SESSION_COOKIE}={}", site.sessions.sign_in(OWNER)),
        )
        .header("sec-fetch-site", "cross-site")
        .body(Body::empty())
        .unwrap();
    assert_eq!(site.send(forged).await.status(), StatusCode::FORBIDDEN);
    let (status, view) = site
        .dashboard(OWNER, "GET", &format!("/connections/requests/{request}"))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view, json!({ "app": "Claude Code", "site": null }));
}

#[tokio::test]
async fn a_denied_or_answered_sign_in_cannot_be_used_again() {
    let site = Site::new();
    let (_, request) = site.ask().await;
    let path = format!("/connections/requests/{request}");
    let (_, denied) = site.dashboard(OWNER, "POST", &format!("{path}/deny")).await;
    let back = Url::parse(denied["redirect_to"].as_str().unwrap()).unwrap();
    assert_eq!(param(&back, "error").as_deref(), Some("access_denied"));
    assert_eq!(param(&back, "code"), None);
    let (status, _) = site
        .dashboard(OWNER, "POST", &format!("{path}/approve"))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn codes_need_their_verifier_and_client_and_work_once() {
    let site = Site::new();
    let (client, code) = site.code(OWNER).await;
    let (status, _) = site.exchange(&client, &code, "wrong").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = site.exchange(&client, &code, VERIFIER).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a failed try spends the code"
    );
    let (_, code) = site.code(OWNER).await;
    let (status, _) = site.exchange("someone-else", &code, VERIFIER).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_repeated_refresh_works_briefly_and_later_disconnects_the_app() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    let mut access = vec![app.access().to_owned()];
    for _ in 0..2 {
        let (status, renewed) = site.refresh(&app.client_id, app.refresh()).await;
        assert_eq!(status, StatusCode::OK);
        access.push(renewed["access_token"].as_str().unwrap().to_owned());
    }
    for token in &access {
        let (status, _) = site.rpc(token, "tools/list", json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
    site.mcp.grants.forget_grace(app.refresh()).await;
    let (status, _) = site.refresh(&app.client_id, app.refresh()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    for token in &access {
        let (status, _) = site.rpc(token, "tools/list", json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn a_database_outage_pauses_apps_without_disconnecting_them() {
    let site = Site::new();
    let app = site.connect(HELPER).await;
    site.ranks.1.store(true, Ordering::Relaxed);
    let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = site.refresh(&app.client_id, app.refresh()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    site.ranks.1.store(false, Ordering::Relaxed);
    let (status, _) = site.refresh(&app.client_id, app.refresh()).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn previews_cannot_connect_apps_with_the_shared_cookie() {
    let site = Site::new();
    let (_, request) = site.ask().await;
    let path = format!("/dashboard/api/connections/requests/{request}/approve");
    for origin in [Some("https://pr-1.admin.example"), None] {
        let cookie = format!("{SESSION_COOKIE}={}", site.sessions.sign_in(OWNER));
        let mut approve = Request::post(&path)
            .header(header::COOKIE, cookie)
            .header("sec-fetch-site", "same-origin");
        if let Some(origin) = origin {
            approve = approve.header(header::ORIGIN, origin);
        }
        let response = site.send(approve.body(Body::empty()).unwrap()).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin:?}");
    }
}

#[tokio::test]
async fn server_errors_reach_apps_without_their_message() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    let failed = site
        .tool(app.access(), "status", json!({ "view": "budgets" }))
        .await;
    assert_eq!(failed["result"]["isError"], true, "{failed}");
    let text = failed["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(text, "500 Internal Server Error: database");
}

#[tokio::test]
async fn staff_see_and_disconnect_only_their_own_apps() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    let (_, own) = site.dashboard(OWNER, "GET", "/connections").await;
    assert_eq!(own[0]["app"], "Claude Code");
    let path = format!("/connections/{}", own[0]["id"].as_str().unwrap());
    assert_eq!(
        site.dashboard(HELPER, "GET", "/connections").await.1,
        json!([])
    );
    let (status, _) = site.dashboard(HELPER, "DELETE", &path).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = site.dashboard(OWNER, "DELETE", &path).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn revoking_a_token_disconnects_only_its_own_client() {
    let site = Site::new();
    let app = site.connect(OWNER).await;
    for (client, after) in [
        ("someone-else", StatusCode::OK),
        (app.client_id.as_str(), StatusCode::UNAUTHORIZED),
    ] {
        let fields = [("token", app.refresh()), ("client_id", client)];
        assert_eq!(site.form("/oauth/revoke", &fields).await.0, StatusCode::OK);
        let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
        assert_eq!(status, after, "{client}");
    }
}

#[tokio::test]
async fn sign_ins_only_go_to_the_registered_address_with_pkce() {
    let site = Site::new();
    let (status, _) = site.register("https://evil.example/callback").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, client) = site.register(CALLBACK).await;
    let client = client["client_id"].as_str().unwrap();
    let elsewhere = [("redirect_uri", "https://evil.example/callback")];
    let response = site.authorize(client, &elsewhere).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.headers().get(header::LOCATION).is_none());
    for change in [
        ("code_challenge_method", "plain"),
        ("code_challenge", ""),
        ("resource", "https://other.example/mcp"),
        ("response_type", "token"),
    ] {
        let back = location(&site.authorize(client, &[change]).await);
        assert!(back.as_str().starts_with(CALLBACK), "{change:?}");
        assert!(param(&back, "error").is_some(), "{change:?}");
    }
}

#[tokio::test]
async fn registering_and_calling_are_rate_limited() {
    let site = Site::new();
    for _ in 0..20 {
        assert_eq!(site.register(CALLBACK).await.0, StatusCode::CREATED);
    }
    let (status, _) = site.register(CALLBACK).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    let (_, client) = Site::new().register(CALLBACK).await;
    let site = Site::new();
    let client = client["client_id"].as_str().unwrap();
    for _ in 0..60 {
        let status = site.authorize(client, &[]).await.status();
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let status = site.authorize(client, &[]).await.status();
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    let site = Site::new();
    let app = site.connect(OWNER).await;
    for _ in 0..120 {
        let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, _) = site.rpc(app.access(), "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
}
