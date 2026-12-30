use std::collections::HashMap;
use std::io::Cursor;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::Value;

use clients::{is_uuid, normalize_uuid};
use database::{BlacklistRepository, CacheRepository, permissions};
use hypixel::extract_rank_prefix;

use crate::{
    auth::{AuthenticatedMember, DeveloperKeyAuth},
    cache::{
        attributed, parse_cache_age, refresh_player_cache, spawn_background_refresh,
        spawn_snapshot_store,
    },
    error::{ApiError, ErrorResponse},
    player_uuid::player_uuid,
    responses::{PlayerStatsResponse, PlayerTagsResponse, tag_responses},
    state::AppState,
};

#[derive(Deserialize)]
pub(crate) struct PlayerQuery {
    pub player: Option<String>,
    pub uuid: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub max_cache_age: Option<String>,
}

pub(crate) struct PlayerData {
    pub data: Option<Value>,
    pub stale: bool,
    pub fetched: bool,
}

impl PlayerData {
    fn stored(snapshot: Value) -> Self {
        Self {
            data: Some(snapshot),
            stale: true,
            fetched: false,
        }
    }
}

pub(crate) async fn resolve_player_data(
    state: &AppState,
    uuid: &str,
    max_cache_age: Option<Duration>,
) -> Result<PlayerData, ApiError> {
    crate::cache::spawn_guild_refresh(state, uuid);
    let cache = CacheRepository::new(state.db.pool());

    if let Some(max_age) = max_cache_age {
        if let Some(checked) = cache.last_checked(uuid).await? {
            if Utc::now() - checked <= max_age {
                if let Some(snapshot) = cache.get_latest_snapshot(uuid).await? {
                    return Ok(PlayerData::stored(snapshot));
                }
            }
        }
    }

    match attributed(state.require_hypixel()?)
        .fetch_player(uuid)
        .await
    {
        Ok(fetched) => Ok(PlayerData {
            data: fetched.value,
            stale: false,
            fetched: !fetched.cached,
        }),
        Err(err) if max_cache_age.is_some() => match cache.get_latest_snapshot(uuid).await? {
            Some(snapshot) => Ok(PlayerData::stored(snapshot)),
            None => Err(err.into()),
        },
        Err(err) => Err(err.into()),
    }
}

pub fn public_router() -> Router<AppState> {
    Router::new().route("/player/tags", get(player_tags))
}

#[derive(Deserialize)]
pub(crate) struct PlayerTagsQuery {
    pub player: Option<String>,
    pub uuid: Option<String>,
    pub name: Option<String>,
    #[serde(default)]
    pub reveal_hidden: bool,
}

#[derive(Deserialize)]
pub(crate) struct FaceQuery {
    pub player: Option<String>,
    pub uuid: Option<String>,
    pub name: Option<String>,
    pub size: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct BodyQuery {
    pub player: Option<String>,
    pub uuid: Option<String>,
    pub name: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

pub fn internal_router() -> Router<AppState> {
    Router::new()
        .route("/player/profile", get(player_stats))
        .route("/player/skin", get(player_skin))
        .route("/player/face", get(player_face))
        .route("/player/body", get(player_body))
}

pub async fn resolve_identifier(
    state: &AppState,
    identifier: &str,
) -> Result<(String, Option<String>), ApiError> {
    if is_uuid(identifier) {
        Ok((player_uuid(identifier)?, None))
    } else {
        let id = state.mojang.resolve(identifier).await?;
        Ok((normalize_uuid(&id.uuid), Some(id.username)))
    }
}

pub(crate) fn pick_identifier<'a>(
    player: Option<&'a str>,
    uuid: Option<&'a str>,
    name: Option<&'a str>,
) -> Result<&'a str, ApiError> {
    player
        .or(uuid)
        .or(name)
        .ok_or_else(|| ApiError::BadRequest("query parameter 'player' required".into()))
}

pub(crate) trait PlayerTarget {
    fn identifier(&self) -> Result<&str, ApiError>;
}

macro_rules! player_target {
    ($($t:ty),+ $(,)?) => {$(
        impl PlayerTarget for $t {
            fn identifier(&self) -> Result<&str, ApiError> {
                pick_identifier(self.player.as_deref(), self.uuid.as_deref(), self.name.as_deref())
            }
        }
    )+};
}

player_target!(PlayerQuery, PlayerTagsQuery, FaceQuery, BodyQuery);

pub(crate) fn format_display_name(player: &Value) -> Option<String> {
    let name = player.get("displayname").and_then(Value::as_str)?;
    Some(format!(
        "{}{name}",
        extract_rank_prefix(player).unwrap_or_default()
    ))
}

pub(crate) async fn player_display_name(state: &AppState, uuid: &str) -> Option<String> {
    refresh_player_cache(state, uuid, None)
        .await
        .as_ref()
        .and_then(format_display_name)
}

pub(crate) async fn stored_display_name(state: &AppState, uuid: &str) -> Option<String> {
    let name = cached_display_name(state, uuid).await;
    spawn_background_refresh(state, uuid);
    name
}

const DISPLAY_NAME_TTL_SECS: u64 = 600;
const NO_DISPLAY_NAME_TTL_SECS: u64 = 60;

pub(crate) fn display_name_key(uuid: &str) -> String {
    format!("cache:displayname:{uuid}")
}

pub(crate) async fn cached_display_name(state: &AppState, uuid: &str) -> Option<String> {
    use redis::AsyncCommands;
    let key = display_name_key(uuid);
    let mut redis = state.redis.connection();
    if let Ok(Some(cached)) = redis.get::<_, Option<String>>(&key).await {
        return (!cached.is_empty()).then_some(cached);
    }
    let name = CacheRepository::new(state.db.pool())
        .get_latest_snapshot(uuid)
        .await
        .ok()
        .flatten()
        .as_ref()
        .and_then(format_display_name);
    let ttl = if name.is_some() {
        DISPLAY_NAME_TTL_SECS
    } else {
        NO_DISPLAY_NAME_TTL_SECS
    };
    let _: Result<(), _> = redis
        .set_ex(&key, name.clone().unwrap_or_default(), ttl)
        .await;
    name
}

fn resolve_username(hint: Option<String>, player_data: &Option<Value>, uuid: &str) -> String {
    hint.unwrap_or_else(|| {
        player_data
            .as_ref()
            .and_then(|d| d["displayname"].as_str())
            .map(String::from)
            .unwrap_or_else(|| uuid.to_string())
    })
}

#[utoipa::path(
    get,
    path = "/v3/player/tags",
    description = "Returns the blacklist tags currently active on a player, plus their formatted Hypixel display name. Tags with `hide_username` set omit both `added_by` and `added_by_username`, unless the caller passes `reveal_hidden=true` with a key or session belonging to a member with the Helper rank or higher. Other callers get the hidden view whatever they pass.",
    params(
        ("player" = String, Query, description = "Player identifier: username, dashed UUID, or undashed UUID"),
        ("reveal_hidden" = Option<bool>, Query, description = "Include the author of tags with a hidden username. Ignored without the Helper rank."),
    ),
    responses(
        (status = 200, description = "Player tags retrieved", body = PlayerTagsResponse),
        (status = 400, description = "Invalid identifier", body = ErrorResponse),
        (status = 404, description = "Player not found", body = ErrorResponse),
        (status = 429, description = "Rate limited", body = ErrorResponse),
        (status = 502, description = "External API error", body = ErrorResponse),
    ),
    tag = "Player",
)]
pub async fn player_tags(
    State(state): State<AppState>,
    member: Option<Extension<AuthenticatedMember>>,
    Query(query): Query<PlayerTagsQuery>,
) -> Result<Json<PlayerTagsResponse>, ApiError> {
    let reveal_hidden = query.reveal_hidden
        && member.is_some_and(|Extension(AuthenticatedMember(m))| {
            database::AccessRank::from_level(m.access_level) >= database::AccessRank::Helper
        });

    let identifier = query.identifier()?;
    let (uuid, _) = resolve_identifier(&state, identifier).await?;
    let tags = async {
        let tags = BlacklistRepository::new(state.db.pool())
            .get_active_tags(&uuid)
            .await?;
        Ok::<_, ApiError>(
            tag_responses(&tags, &state.discord, &mut HashMap::new(), reveal_hidden).await,
        )
    };
    let (tags, displayname) = tokio::join!(tags, cached_display_name(&state, &uuid));
    let tags = tags?;
    spawn_background_refresh(&state, &uuid);
    Ok(Json(PlayerTagsResponse {
        uuid,
        displayname,
        tags,
    }))
}

#[utoipa::path(
    get,
    path = "/v3/player/profile",
    description = "Returns a player's full Hypixel profile, including their blacklist tags and skin metadata. Set `max_cache_age` (for example `5m`, `1h`, or a number of seconds) to serve a stored snapshot within that age instead of calling Hypixel, and to fall back to the latest snapshot when Hypixel is unreachable. Responses served from a snapshot are marked `stale`. Requires the `Player Data` permission or an Admin key. Tags with `hide_username` set omit both `added_by` and `added_by_username`.",
    params(
        ("player" = String, Query, description = "Player identifier: username, dashed UUID, or undashed UUID"),
        ("max_cache_age" = Option<String>, Query, description = "Accept a stored snapshot up to this age (e.g. `5m`, `1h`, `30s`)"),
    ),
    responses(
        (status = 200, description = "Player profile retrieved", body = PlayerStatsResponse),
        (status = 400, description = "Invalid identifier", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "Player not found", body = ErrorResponse),
        (status = 429, description = "Rate limited", body = ErrorResponse),
        (status = 502, description = "External API error", body = ErrorResponse),
    ),
    tag = "Internal",
    security(("api_key" = []))
)]
pub async fn player_stats(
    State(state): State<AppState>,
    dev_auth: Option<Extension<DeveloperKeyAuth>>,
    Query(query): Query<PlayerQuery>,
) -> Result<Json<PlayerStatsResponse>, ApiError> {
    if let Some(Extension(ref dev)) = dev_auth {
        dev.require(permissions::PLAYER_DATA)?;
    }
    let max_cache_age = query
        .max_cache_age
        .as_deref()
        .map(parse_cache_age)
        .transpose()?;
    let identifier = query.identifier()?;
    let (uuid, username_hint) = resolve_identifier(&state, identifier).await?;
    let repo = BlacklistRepository::new(state.db.pool());
    let (player_result, tags, profile) = tokio::join!(
        resolve_player_data(&state, &uuid, max_cache_age),
        repo.get_active_tags(&uuid),
        state.mojang.get_profile_metadata(&uuid),
    );
    let PlayerData {
        data: player_data,
        stale,
        fetched,
    } = player_result?;
    let tags = tags?;
    let profile = profile.ok();
    let (skin_url, slim) = profile
        .as_ref()
        .map_or((None, false), |p| (p.skin_url.clone(), p.slim));
    let mojang_name = username_hint.or_else(|| profile.map(|p| p.username));

    let username = resolve_username(mojang_name.clone(), &player_data, &uuid);

    if !stale {
        if let Some(ref data) = player_data {
            spawn_snapshot_store(&state, &uuid, data, mojang_name, fetched);
        }
    }

    let displayname = player_data.as_ref().and_then(format_display_name);
    let tags = tag_responses(&tags, &state.discord, &mut HashMap::new(), false).await;
    Ok(Json(PlayerStatsResponse {
        uuid,
        username,
        displayname,
        hypixel: player_data,
        tags,
        skin_url,
        slim,
        stale,
    }))
}

#[utoipa::path(
    get,
    path = "/v3/player/skin",
    description = "Renders a player's full skin as a PNG. Requires the `Player Data` permission or an Admin key.",
    params(
        ("player" = String, Query, description = "Player identifier: username, dashed UUID, or undashed UUID"),
    ),
    responses(
        (status = 200, description = "Player skin PNG", content_type = "image/png"),
        (status = 400, description = "Invalid identifier", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "Skin not found", body = ErrorResponse),
        (status = 500, description = "Skin rendering unavailable", body = ErrorResponse),
    ),
    tag = "Internal",
    security(("api_key" = []))
)]
pub async fn player_skin(
    State(state): State<AppState>,
    dev_auth: Option<Extension<DeveloperKeyAuth>>,
    Query(query): Query<PlayerQuery>,
) -> Result<Response, ApiError> {
    if let Some(Extension(ref dev)) = dev_auth {
        dev.require(permissions::PLAYER_DATA)?;
    }
    let provider = state
        .skin_provider
        .as_ref()
        .ok_or_else(|| ApiError::Internal("skin rendering unavailable".into()))?;
    let identifier = query.identifier()?;
    let (uuid, _) = resolve_identifier(&state, identifier).await?;
    let skin = provider
        .fetch(&uuid, 400, 600)
        .await
        .ok_or_else(|| ApiError::NotFound("skin not found".into()))?;

    png_response(skin.data).await
}

#[utoipa::path(
    get,
    path = "/v3/player/face",
    description = "Renders a player's face as a PNG. Requires the `Player Data` permission or an Admin key.",
    params(
        ("player" = String, Query, description = "Player identifier: username, dashed UUID, or undashed UUID"),
        ("size" = Option<u32>, Query, description = "Face size in pixels (default 128, max 512)"),
    ),
    responses(
        (status = 200, description = "Rendered player face PNG", content_type = "image/png"),
        (status = 400, description = "Invalid identifier", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "Skin not found", body = ErrorResponse),
        (status = 500, description = "Skin rendering unavailable", body = ErrorResponse),
    ),
    tag = "Internal",
    security(("api_key" = []))
)]
pub async fn player_face(
    State(state): State<AppState>,
    dev_auth: Option<Extension<DeveloperKeyAuth>>,
    Query(query): Query<FaceQuery>,
) -> Result<Response, ApiError> {
    if let Some(Extension(ref dev)) = dev_auth {
        dev.require(permissions::PLAYER_DATA)?;
    }
    let provider = state
        .skin_provider
        .as_ref()
        .ok_or_else(|| ApiError::Internal("skin rendering unavailable".into()))?;
    let identifier = query.identifier()?;
    let (uuid, _) = resolve_identifier(&state, identifier).await?;
    let size = query.size.unwrap_or(128).clamp(8, 512);
    let png = provider
        .fetch_face(&uuid, size)
        .await
        .ok_or_else(|| ApiError::NotFound("skin not found".into()))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], Body::from(png)).into_response())
}

#[utoipa::path(
    get,
    path = "/v3/player/body",
    description = "Renders a player's full body as a PNG. Requires the `Player Data` permission or an Admin key.",
    params(
        ("player" = String, Query, description = "Player identifier: username, dashed UUID, or undashed UUID"),
        ("width" = Option<u32>, Query, description = "Output width (default 400)"),
        ("height" = Option<u32>, Query, description = "Output height (default 600)"),
    ),
    responses(
        (status = 200, description = "Rendered player body PNG", content_type = "image/png"),
        (status = 400, description = "Invalid identifier", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 404, description = "Skin not found", body = ErrorResponse),
        (status = 500, description = "Skin rendering unavailable", body = ErrorResponse),
    ),
    tag = "Internal",
    security(("api_key" = []))
)]
pub async fn player_body(
    State(state): State<AppState>,
    dev_auth: Option<Extension<DeveloperKeyAuth>>,
    Query(query): Query<BodyQuery>,
) -> Result<Response, ApiError> {
    if let Some(Extension(ref dev)) = dev_auth {
        dev.require(permissions::PLAYER_DATA)?;
    }
    let provider = state
        .skin_provider
        .as_ref()
        .ok_or_else(|| ApiError::Internal("skin rendering unavailable".into()))?;
    let identifier = query.identifier()?;
    let (uuid, _) = resolve_identifier(&state, identifier).await?;
    let w = query.width.unwrap_or(400).clamp(32, 2048);
    let h = query.height.unwrap_or(600).clamp(32, 2048);
    let image = provider
        .fetch(&uuid, w, h)
        .await
        .ok_or_else(|| ApiError::NotFound("skin not found".into()))?
        .data;

    png_response(image).await
}

async fn png_response(image: image::DynamicImage) -> Result<Response, ApiError> {
    let png = tokio::task::spawn_blocking(move || {
        let mut buf = Cursor::new(Vec::new());
        image
            .write_to(&mut buf, image::ImageFormat::Png)
            .map(|()| buf.into_inner())
    })
    .await
    .map_err(|e| ApiError::Internal(format!("png encoding failed: {e}")))?
    .map_err(|e| ApiError::Internal(format!("failed to encode png: {e}")))?;
    Ok(([(header::CONTENT_TYPE, "image/png")], Body::from(png)).into_response())
}
