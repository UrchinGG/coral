use std::time::Duration;

use axum::Json;
use axum::extract::rejection::{FormRejection, JsonRejection};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::grants::{self, ACCESS_TTL, Client, Pending, Tokens};
use super::{McpState, SCOPE};
use crate::error::AdminError;
use crate::perimeter::MOUNT;
use crate::permissions::Permission;

/// Hosted apps that may receive a sign-in, besides apps running on the staff member's computer.
const HOSTED_REDIRECTS: [&str; 2] = [
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
];
const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];
const MAX_REDIRECTS: usize = 10;
const MAX_REDIRECT_CHARS: usize = 500;
const MAX_NAME_CHARS: usize = 60;
const MAX_STATE_CHARS: usize = 1000;
const CHALLENGE_CHARS: usize = 43;
const DEFAULT_NAME: &str = "Unnamed app";
const CLIENT_IP_HEADER: &str = "cf-connecting-ip";
const HOUR: Duration = Duration::from_secs(60 * 60);
const REGISTRATIONS_PER_HOUR: u64 = 20;
const SIGN_INS_PER_HOUR: u64 = 60;
const CODE_GRANT: &str = "authorization_code";
const REFRESH_GRANT: &str = "refresh_token";
const BAD_LINK: &str = "This sign-in link isn't valid. Start again from your app.";

#[derive(Debug)]
pub struct OauthError {
    status: StatusCode,
    error: &'static str,
    description: &'static str,
}

#[derive(Deserialize)]
pub struct Registration {
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

#[derive(Deserialize)]
pub struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    resource: Option<String>,
}

#[derive(Deserialize)]
pub struct TokenForm {
    grant_type: Option<String>,
    client_id: Option<String>,
    code: Option<String>,
    redirect_uri: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
}

#[derive(Deserialize)]
pub struct RevokeForm {
    token: Option<String>,
    client_id: Option<String>,
}

impl OauthError {
    fn bad(error: &'static str, description: &'static str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            error,
            description,
        }
    }

    fn unavailable() -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            error: "temporarily_unavailable",
            description: "Try again in a moment",
        }
    }

    fn invalid_grant() -> Self {
        Self::bad("invalid_grant", "Sign in again from your app")
    }
}

impl IntoResponse for OauthError {
    fn into_response(self) -> Response {
        let body = json!({ "error": self.error, "error_description": self.description });
        (self.status, Json(body)).into_response()
    }
}

impl From<redis::RedisError> for OauthError {
    fn from(error: redis::RedisError) -> Self {
        tracing::error!("MCP sign-in could not reach Redis: {error}");
        Self::unavailable()
    }
}

impl From<AdminError> for OauthError {
    fn from(error: AdminError) -> Self {
        tracing::error!("MCP sign-in could not read a staff rank: {error}");
        Self::unavailable()
    }
}

impl From<JsonRejection> for OauthError {
    fn from(_: JsonRejection) -> Self {
        Self::bad("invalid_client_metadata", "Send the app's details as JSON")
    }
}

impl From<FormRejection> for OauthError {
    fn from(_: FormRejection) -> Self {
        Self::bad("invalid_request", "Send the fields as a form")
    }
}

pub async fn protected_resource(State(state): State<McpState>) -> impl IntoResponse {
    Json(json!({
        "resource": state.resource(),
        "authorization_servers": [state.issuer()],
        "bearer_methods_supported": ["header"],
        "scopes_supported": [SCOPE],
        "resource_name": "Urchin staff dashboard",
    }))
}

pub async fn authorization_server(State(state): State<McpState>) -> impl IntoResponse {
    Json(json!({
        "issuer": state.issuer(),
        "authorization_endpoint": state.url("/oauth/authorize"),
        "token_endpoint": state.url("/oauth/token"),
        "registration_endpoint": state.url("/oauth/register"),
        "revocation_endpoint": state.url("/oauth/revoke"),
        "scopes_supported": [SCOPE],
        "response_types_supported": ["code"],
        "grant_types_supported": [CODE_GRANT, REFRESH_GRANT],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
    }))
}

pub async fn register(
    State(state): State<McpState>,
    headers: HeaderMap,
    body: Result<Json<Registration>, JsonRejection>,
) -> Result<Response, OauthError> {
    limit(&state, &headers, "register", REGISTRATIONS_PER_HOUR).await?;
    let Json(body) = body?;
    if !(1..=MAX_REDIRECTS).contains(&body.redirect_uris.len())
        || !body.redirect_uris.iter().all(|uri| allowed_redirect(uri))
    {
        return Err(OauthError::bad(
            "invalid_redirect_uri",
            "Only Claude and apps on your own computer can connect",
        ));
    }
    let name = body.client_name.as_deref().map(clean_name);
    let client = Client {
        name: name
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_NAME.into()),
        redirect_uris: body.redirect_uris,
    };
    let id = state.grants.register(&client).await?;
    let body = json!({
        "client_id": id,
        "client_name": client.name,
        "redirect_uris": client.redirect_uris,
        "grant_types": [CODE_GRANT, REFRESH_GRANT],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "scope": SCOPE,
    });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

/// Checks the app's request, then hands over to the dashboard page where staff allow or deny it.
pub async fn authorize(
    State(state): State<McpState>,
    headers: HeaderMap,
    Query(query): Query<AuthorizeQuery>,
) -> Result<Response, OauthError> {
    limit(&state, &headers, "authorize", SIGN_INS_PER_HOUR).await?;
    let Some(client_id) = query.client_id else {
        return Ok(bad_link());
    };
    let Some(client) = state.grants.client(&client_id).await? else {
        return Ok(bad_link());
    };
    let redirect_uri = query.redirect_uri.filter(|given| {
        allowed_redirect(given)
            && client
                .redirect_uris
                .iter()
                .any(|registered| same_redirect(registered, given))
    });
    let Some(redirect_uri) = redirect_uri else {
        return Ok(bad_link());
    };
    let client_state = query.state.as_deref();
    let problem = if query.response_type.as_deref() != Some("code") {
        Some(("unsupported_response_type", "Only codes are supported"))
    } else if query.code_challenge_method.as_deref() != Some("S256")
        || query.code_challenge.as_ref().map(String::len) != Some(CHALLENGE_CHARS)
    {
        Some(("invalid_request", "PKCE with S256 is required"))
    } else if client_state.is_some_and(|state| state.len() > MAX_STATE_CHARS) {
        Some(("invalid_request", "state is too long"))
    } else if !same_resource(&state, query.resource.as_deref()) {
        Some(("invalid_target", "Only the MCP server can be requested"))
    } else {
        None
    };
    if let Some((error, description)) = problem {
        let pairs = [("error", error), ("error_description", description)];
        let to = back_to_app(&state, &redirect_uri, client_state, &pairs);
        return Ok(Redirect::to(&to).into_response());
    }
    let pending = Pending {
        client_id,
        client_name: client.name,
        redirect_uri,
        challenge: query.code_challenge.unwrap_or_default(),
        state: query.state,
    };
    let id = state.grants.ask(&pending).await?;
    let page = state.url(&format!("{MOUNT}/connect?request={id}"));
    Ok(Redirect::to(&page).into_response())
}

pub async fn token(
    State(state): State<McpState>,
    form: Result<Form<TokenForm>, FormRejection>,
) -> Result<Response, OauthError> {
    let Form(form) = form?;
    if !same_resource(&state, form.resource.as_deref()) {
        return Err(OauthError::bad(
            "invalid_target",
            "Only the MCP server can be requested",
        ));
    }
    let tokens = match form.grant_type.as_deref() {
        Some(CODE_GRANT) => exchange_code(&state, form).await?,
        Some(REFRESH_GRANT) => refresh(&state, form).await?,
        _ => {
            return Err(OauthError::bad(
                "unsupported_grant_type",
                "Use authorization_code or refresh_token",
            ));
        }
    };
    let body = json!({
        "access_token": tokens.access,
        "token_type": "Bearer",
        "expires_in": ACCESS_TTL.as_secs(),
        "refresh_token": tokens.refresh,
        "scope": SCOPE,
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)).into_response())
}

pub async fn revoke(
    State(state): State<McpState>,
    form: Result<Form<RevokeForm>, FormRejection>,
) -> Result<StatusCode, OauthError> {
    let Form(form) = form?;
    let (Some(token), Some(client_id)) = (form.token, form.client_id) else {
        return Err(OauthError::bad(
            "invalid_request",
            "token and client_id are required",
        ));
    };
    state.grants.revoke_token(&token, &client_id).await?;
    Ok(StatusCode::OK)
}

async fn exchange_code(state: &McpState, form: TokenForm) -> Result<Tokens, OauthError> {
    let code = form.code.as_deref().ok_or_else(OauthError::invalid_grant)?;
    let code = state
        .grants
        .redeem_code(code)
        .await?
        .ok_or_else(OauthError::invalid_grant)?;
    let verifier = form.code_verifier.as_deref().unwrap_or_default();
    let matches = form.client_id.as_deref() == Some(code.request.client_id.as_str())
        && form.redirect_uri.as_deref() == Some(code.request.redirect_uri.as_str())
        && grants::pkce_matches(verifier, &code.request.challenge);
    if !matches || !is_staff(state, code.discord_id).await? {
        return Err(OauthError::invalid_grant());
    }
    Ok(state.grants.connect(code).await?)
}

async fn refresh(state: &McpState, form: TokenForm) -> Result<Tokens, OauthError> {
    let token = form
        .refresh_token
        .as_deref()
        .ok_or_else(OauthError::invalid_grant)?;
    let (refresh, grant) = state
        .grants
        .by_refresh(token)
        .await?
        .ok_or_else(OauthError::invalid_grant)?;
    if form.client_id.as_deref() != Some(grant.client_id.as_str())
        || !is_staff(state, grant.discord_id).await?
    {
        state
            .grants
            .end(&refresh.grant_id, grant.discord_id)
            .await?;
        return Err(OauthError::invalid_grant());
    }
    if !state.grants.spend(token, &refresh, &grant).await? {
        return Err(OauthError::invalid_grant());
    }
    state
        .grants
        .renew(&refresh.grant_id, grant)
        .await?
        .ok_or_else(OauthError::invalid_grant)
}

async fn is_staff(state: &McpState, discord_id: i64) -> Result<bool, AdminError> {
    Ok(state.auth.try_rank(discord_id).await? >= Permission::Staff.minimum())
}

/// Each of these stores something for anyone who asks, so one address only gets so many.
async fn limit(
    state: &McpState,
    headers: &HeaderMap,
    what: &str,
    per_hour: u64,
) -> Result<(), OauthError> {
    let caller = headers
        .get(CLIENT_IP_HEADER)
        .and_then(|ip| ip.to_str().ok())
        .unwrap_or("unknown");
    if state
        .grants
        .count(&format!("{what}:{caller}"), HOUR)
        .await?
        > per_hour
    {
        return Err(OauthError {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: "slow_down",
            description: "Too many tries from here. Try again later",
        });
    }
    Ok(())
}

fn same_resource(state: &McpState, given: Option<&str>) -> bool {
    given.is_none_or(|given| given.trim_end_matches('/') == state.resource())
}

/// Where the browser goes to give the app its answer.
pub fn back_to_app(
    state: &McpState,
    redirect_uri: &str,
    client_state: Option<&str>,
    pairs: &[(&str, &str)],
) -> String {
    let mut url = Url::parse(redirect_uri).expect("redirects are checked before they are kept");
    url.query_pairs_mut()
        .extend_pairs(pairs)
        .append_pair("iss", &state.issuer())
        .extend_pairs(client_state.map(|state| ("state", state)));
    url.into()
}

pub fn is_loopback(uri: &Url) -> bool {
    uri.scheme() == "http"
        && uri
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host))
}

fn allowed_redirect(raw: &str) -> bool {
    if HOSTED_REDIRECTS.contains(&raw) {
        return true;
    }
    raw.len() <= MAX_REDIRECT_CHARS
        && Url::parse(raw).is_ok_and(|uri| {
            is_loopback(&uri)
                && uri.fragment().is_none()
                && uri.username().is_empty()
                && uri.password().is_none()
        })
}

/// Apps on this computer listen on a new port each time, so loopback ports are not compared.
fn same_redirect(registered: &str, given: &str) -> bool {
    if registered == given {
        return true;
    }
    let (Ok(mut registered), Ok(mut given)) = (Url::parse(registered), Url::parse(given)) else {
        return false;
    };
    is_loopback(&registered)
        && is_loopback(&given)
        && registered.set_port(None).is_ok()
        && given.set_port(None).is_ok()
        && registered == given
}

/// Names are shown on the consent page, so characters that could disguise the text are dropped.
fn clean_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ' || c.is_alphanumeric())
        .take(MAX_NAME_CHARS)
        .collect();
    name.trim().to_owned()
}

fn bad_link() -> Response {
    let page = format!("<!doctype html><title>Can't connect</title><p>{BAD_LINK}</p>");
    (StatusCode::BAD_REQUEST, Html(page)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_and_this_computer_receive_sign_ins() {
        for uri in [
            "https://claude.ai/api/mcp/auth_callback",
            "http://127.0.0.1:5123/callback",
            "http://localhost/callback",
            "http://[::1]:80/cb",
        ] {
            assert!(allowed_redirect(uri), "{uri}");
        }
        for uri in [
            "https://evil.example/callback",
            "https://claude.ai/other",
            "https://claude.ai.evil.example/api/mcp/auth_callback",
            "https://localhost/callback",
            "http://localhost.evil.example/callback",
            "http://localhost@evil.example/callback",
            "http://user@localhost/callback",
            "http://localhost/callback#x",
            "javascript:alert(1)",
            "cursor://callback",
            "",
        ] {
            assert!(!allowed_redirect(uri), "{uri}");
        }
    }

    #[test]
    fn loopback_ports_may_differ_but_nothing_else() {
        let registered = "http://127.0.0.1:3000/callback";
        assert!(same_redirect(registered, "http://127.0.0.1:9999/callback"));
        assert!(!same_redirect(registered, "http://127.0.0.1:3000/other"));
        assert!(!same_redirect(registered, "http://localhost:3000/callback"));
    }

    #[test]
    fn names_lose_control_and_direction_characters() {
        assert_eq!(clean_name(" Claude\u{202e} Code\n "), "Claude Code");
        assert_eq!(clean_name(&"x".repeat(200)).len(), MAX_NAME_CHARS);
    }
}
