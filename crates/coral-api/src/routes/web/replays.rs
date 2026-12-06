use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use clients::{is_uuid, normalize_uuid};
use database::{AccessRank, BlacklistRepository, MemberRepository, PlayerEvent, ReplayRecording};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::session;
use crate::{error::ApiError, routes::replays, state::AppState};

const MAX_TAGGED_PLAYERS: usize = 100;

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

#[derive(Deserialize)]
pub struct TagsRequest {
    uuids: Vec<String>,
}

#[derive(Serialize)]
pub struct ActiveTag {
    tag_type: &'static str,
    name: &'static str,
    reason: String,
    added_on: i64,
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

pub async fn tags(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TagsRequest>,
) -> Result<Json<HashMap<String, Vec<ActiveTag>>>, ApiError> {
    session::current_user(&state, &headers)
        .await
        .ok_or_else(|| ApiError::Unauthorized("Sign in to see tags".into()))?;
    if request.uuids.len() > MAX_TAGGED_PLAYERS {
        return Err(ApiError::BadRequest(format!(
            "At most {MAX_TAGGED_PLAYERS} players at a time"
        )));
    }
    if !request.uuids.iter().all(|uuid| is_uuid(uuid)) {
        return Err(ApiError::BadRequest("Invalid player UUID".into()));
    }
    let uuids: Vec<String> = request
        .uuids
        .iter()
        .map(|uuid| normalize_uuid(uuid))
        .collect();
    let players = BlacklistRepository::new(state.db.pool())
        .get_players_batch(&uuids)
        .await?;
    Ok(Json(
        players
            .into_iter()
            .filter(|(_, tags)| !tags.is_empty())
            .map(|(uuid, tags)| (uuid, tags.iter().filter_map(active_tag).collect()))
            .collect(),
    ))
}

fn active_tag(tag: &PlayerEvent) -> Option<ActiveTag> {
    let definition = blacklist::lookup(tag.tag_type.as_deref()?)?;
    Some(ActiveTag {
        tag_type: definition.name,
        name: definition.display_name,
        reason: tag.reason.clone().unwrap_or_default(),
        added_on: tag.ts.timestamp_millis(),
    })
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
