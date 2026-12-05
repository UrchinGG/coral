use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use database::{AccessRank, MemberRepository, ReplayRecording};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::session;
use crate::{error::ApiError, routes::replays, state::AppState};

#[derive(Deserialize)]
pub struct WatchQuery {
    key: Option<String>,
}

#[derive(Serialize)]
pub struct WatchedRecording {
    state: String,
    detail: String,
    duration_ms: Option<i32>,
}

pub async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(replay_id): Path<Uuid>,
    Query(query): Query<WatchQuery>,
) -> Result<Json<WatchedRecording>, ApiError> {
    let recording = watchable(&state, &headers, replay_id, query.key.as_deref()).await?;
    Ok(Json(WatchedRecording {
        state: recording.state,
        detail: recording.state_detail,
        duration_ms: recording.duration_ms,
    }))
}

pub async fn download(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(replay_id): Path<Uuid>,
    Query(query): Query<WatchQuery>,
) -> Result<Response, ApiError> {
    let recording = watchable(&state, &headers, replay_id, query.key.as_deref()).await?;
    replays::archive(&recording).await
}

async fn watchable(
    state: &AppState,
    headers: &HeaderMap,
    replay_id: Uuid,
    key: Option<&str>,
) -> Result<ReplayRecording, ApiError> {
    let recording = replays::recording(state, replay_id).await?;
    if recording.public || key == Some(recording.share_key.as_str()) {
        return Ok(recording);
    }
    let user = session::current_user(state, headers)
        .await
        .ok_or_else(|| ApiError::Unauthorized("Sign in to watch this replay".into()))?;
    let staff = MemberRepository::new(state.db.pool())
        .get_by_discord_id(user.discord_id)
        .await?
        .is_some_and(|member| AccessRank::from_level(member.access_level) > AccessRank::Default);
    if staff || user.discord_id == recording.requested_by {
        Ok(recording)
    } else {
        Err(ApiError::Forbidden("This replay is private".into()))
    }
}
