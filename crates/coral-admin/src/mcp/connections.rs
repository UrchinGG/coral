use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;
use url::Url;

use super::McpState;
use super::grants::Pending;
use super::oauth::{back_to_app, is_loopback};
use crate::audit;
use crate::auth::AdminActor;
use crate::error::{AdminError, Context};
use crate::serde_ts;

#[derive(Serialize)]
struct RequestView {
    app: String,
    /// Set when the answer goes to a website rather than an app on this computer.
    site: Option<String>,
}

#[derive(Serialize)]
struct Answer {
    redirect_to: String,
}

#[derive(Serialize)]
struct ConnectionView {
    id: String,
    app: String,
    #[serde(serialize_with = "serde_ts::micros")]
    connected_at: DateTime<Utc>,
    #[serde(serialize_with = "serde_ts::micros")]
    renewed_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct Done {
    ok: bool,
}

/// The dashboard's side of MCP sign-in, for the signed-in staff member's own apps only.
pub fn router<S>(state: McpState) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/", get(list))
        .route("/{id}", delete(disconnect))
        .route("/requests/{id}", get(request))
        .route("/requests/{id}/approve", post(approve))
        .route("/requests/{id}/deny", post(deny))
        .with_state(state)
}

async fn list(
    State(state): State<McpState>,
    Extension(actor): Extension<AdminActor>,
) -> Result<Json<Vec<ConnectionView>>, AdminError> {
    let grants = state
        .grants
        .of(actor.discord_id)
        .await
        .context("read the connected apps")?;
    let connections = grants
        .into_iter()
        .map(|(id, grant)| ConnectionView {
            id,
            app: grant.client_name,
            connected_at: grant.created_at,
            renewed_at: grant.renewed_at,
        })
        .collect();
    Ok(Json(connections))
}

async fn disconnect(
    State(state): State<McpState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
) -> Result<Json<Done>, AdminError> {
    let Some(grant) = state.grants.owned(&id, actor.discord_id).await? else {
        return Err(AdminError::NotFound("no such connected app".into()));
    };
    state.grants.end(&id, actor.discord_id).await?;
    let details = json!({ "app": grant.client_name });
    record(&state, actor, "disconnect_mcp_app", &details).await;
    Ok(Json(Done { ok: true }))
}

async fn request(
    State(state): State<McpState>,
    Path(id): Path<String>,
) -> Result<Json<RequestView>, AdminError> {
    let pending = state.grants.pending(&id).await?.ok_or_else(expired)?;
    let site = Url::parse(&pending.redirect_uri)
        .ok()
        .filter(|uri| !is_loopback(uri))
        .and_then(|uri| uri.host_str().map(str::to_owned));
    Ok(Json(RequestView {
        app: pending.client_name,
        site,
    }))
}

async fn approve(
    State(state): State<McpState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Answer>, AdminError> {
    // Previews on other urchin.gg addresses get the same cookie, but must not connect apps.
    if headers.get(header::ORIGIN).map(HeaderValue::as_bytes) != Some(state.issuer().as_bytes()) {
        return Err(AdminError::Forbidden(
            "Apps can only be connected from the live dashboard".into(),
        ));
    }
    let pending = state.grants.answer(&id).await?.ok_or_else(expired)?;
    let Pending {
        redirect_uri,
        state: client_state,
        client_name,
        ..
    } = pending.clone();
    let code = state.grants.issue_code(actor.discord_id, pending).await?;
    let details = json!({ "app": client_name });
    record(&state, actor, "connect_mcp_app", &details).await;
    let pairs = [("code", code.as_str())];
    Ok(Json(Answer {
        redirect_to: back_to_app(&state, &redirect_uri, client_state.as_deref(), &pairs),
    }))
}

async fn deny(
    State(state): State<McpState>,
    Path(id): Path<String>,
) -> Result<Json<Answer>, AdminError> {
    let pending = state.grants.answer(&id).await?.ok_or_else(expired)?;
    let pairs = [("error", "access_denied")];
    let client_state = pending.state.as_deref();
    Ok(Json(Answer {
        redirect_to: back_to_app(&state, &pending.redirect_uri, client_state, &pairs),
    }))
}

async fn record(state: &McpState, actor: AdminActor, action: &str, details: &serde_json::Value) {
    let target = actor.discord_id.to_string();
    audit::record(&state.pool, actor.discord_id, action, &target, details).await;
}

fn expired() -> AdminError {
    AdminError::NotFound(
        "This sign-in has expired or was already answered. Start again from your app.".into(),
    )
}
