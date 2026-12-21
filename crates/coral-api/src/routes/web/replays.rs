use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use chrono::{DateTime, Utc};
use database::{
    AccessRank, BlacklistRepository, LibraryReplay, MemberRepository, ReplayFilter, ReplayLibrary,
    ReplayRecording, ReplayRecordingRepository,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{session, signed_in};
use crate::{
    error::ApiError,
    responses::{TagResponse, tag_responses},
    routes::replays,
    state::AppState,
};

const LISTED: usize = 20;
const READY: &str = "ready";

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    q: String,
}

#[derive(Serialize)]
pub struct ListedReplay {
    replay_id: Uuid,
    game: Option<String>,
    mode: Option<String>,
    map: Option<String>,
    duration_ms: Option<i32>,
    played_at: DateTime<Utc>,
    players: Vec<ListedPlayer>,
}

#[derive(Serialize)]
pub struct ListedPlayer {
    username: String,
    team: Option<String>,
}

#[derive(Deserialize)]
pub struct WatchQuery {
    key: Option<String>,
}

#[derive(Serialize)]
pub struct WatchedRecording {
    state: String,
    detail: String,
    duration_ms: Option<i32>,
    recorded_ms: Vec<i32>,
}

impl From<LibraryReplay> for ListedReplay {
    fn from(replay: LibraryReplay) -> Self {
        ListedReplay {
            replay_id: replay.recording.replay_id,
            game: replay.game,
            mode: replay.mode,
            map: replay.map,
            duration_ms: replay.recording.duration_ms,
            played_at: replay.played,
            players: replay
                .players
                .into_iter()
                .filter_map(|player| {
                    Some(ListedPlayer {
                        username: player.username?,
                        team: player.team,
                    })
                })
                .collect(),
        }
    }
}

/// The recordings last played that match a search: every one for staff, for others those they requested.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Vec<ListedReplay>>, ApiError> {
    let user = signed_in(&state, &headers).await?;
    let staff = is_staff(&state, user.discord_id).await?;
    let filter = ReplayFilter {
        requested_by: (!staff).then_some(user.discord_id),
        state: Some(READY.to_owned()),
        ..ReplayFilter::searching(&query.q)
    };
    let page = ReplayLibrary::new(state.db.pool())
        .page(filter, None, LISTED)
        .await?;
    Ok(Json(
        page.replays.into_iter().map(ListedReplay::from).collect(),
    ))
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
        recorded_ms: recording.recorded_ms,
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
    Path(replay_id): Path<Uuid>,
    Query(query): Query<WatchQuery>,
) -> Result<Json<HashMap<String, Vec<TagResponse>>>, ApiError> {
    watchable(&state, &headers, replay_id, query.key.as_deref()).await?;
    let players = ReplayRecordingRepository::new(state.db.pool())
        .players(replay_id)
        .await?;
    let tagged = BlacklistRepository::new(state.db.pool())
        .get_players_batch(&players)
        .await?;
    let mut names = HashMap::new();
    let mut tags = HashMap::new();
    for (uuid, active) in tagged.into_iter().filter(|(_, tags)| !tags.is_empty()) {
        tags.insert(
            uuid,
            tag_responses(&active, &state.discord, &mut names, false).await,
        );
    }
    Ok(Json(tags))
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
    if user.discord_id == recording.requested_by || is_staff(state, user.discord_id).await? {
        Ok(recording)
    } else {
        Err(ApiError::Forbidden("This replay is private".into()))
    }
}

async fn is_staff(state: &AppState, discord_id: i64) -> Result<bool, ApiError> {
    Ok(MemberRepository::new(state.db.pool())
        .get_by_discord_id(discord_id)
        .await?
        .is_some_and(|member| AccessRank::from_level(member.access_level) >= AccessRank::Helper))
}
