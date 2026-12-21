use std::collections::HashMap;

use axum::extract::State;
use axum::routing::post;
use axum::{Extension, Json, Router};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use database::BlacklistRepository;
use reqlog::MAX_BATCH_UUIDS;

use crate::{
    auth::{
        AuthenticatedMember, DeveloperKeyAuth, KEY_DISTINCT_UUID_BUDGET, MinecraftAuth,
        SESSION_UUID_BUDGET, SessionAuth,
    },
    cache::spawn_background_refresh,
    error::ApiError,
    player_uuid::player_uuids,
    responses::{TagResponse, tag_responses},
    routes::player::{cached_display_name, display_name_key},
    state::AppState,
};

#[derive(Deserialize, ToSchema)]
pub(crate) struct BatchRequest {
    pub uuids: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BatchResponse {
    pub players: HashMap<String, Vec<TagResponse>>,
    pub displaynames: HashMap<String, String>,
}

pub fn router() -> Router<AppState> {
    Router::new().route("/players", post(batch_lookup))
}

const DEVELOPER_REFRESH_BUDGET: i64 = 1000;

async fn enforce_uuid_budget(state: &AppState, budget: &str, count: usize) -> Result<(), ApiError> {
    match state
        .rate_limiter
        .check_and_record_weighted(budget, SESSION_UUID_BUDGET, count as i64)
        .await
    {
        Ok(result) if crate::rate_limit_headers::admit(result) => Ok(()),
        Ok(_) => Err(ApiError::RateLimited),
        Err(_) => Ok(()),
    }
}

async fn within_developer_refresh_budget(
    state: &AppState,
    discord_id: i64,
    uuids: &[String],
) -> bool {
    !matches!(
        state
            .rate_limiter
            .admit_distinct(
                &format!("devrefresh:{discord_id}"),
                uuids,
                DEVELOPER_REFRESH_BUDGET,
            )
            .await,
        Ok(coral_redis::RateLimitResult::Exceeded { .. })
    )
}

async fn enforce_distinct_uuid_budget(
    state: &AppState,
    discord_id: i64,
    uuids: &[String],
) -> Result<(), ApiError> {
    match state
        .rate_limiter
        .admit_distinct(
            &format!("keyuuids:{discord_id}"),
            uuids,
            KEY_DISTINCT_UUID_BUDGET,
        )
        .await
    {
        Ok(result) if crate::rate_limit_headers::admit(result) => Ok(()),
        Ok(_) => Err(ApiError::RateLimited),
        Err(e) => Err(ApiError::Internal(format!("uuid budget check failed: {e}"))),
    }
}

#[utoipa::path(
    post,
    path = "/v3/players",
    description = "Looks up blacklist tags for up to 100 players in a single request. Only player UUIDs are accepted; usernames are not resolved, and a batch containing anything else (a malformed entry, or an NPC or nicked player's version 1 or 2 UUID) is rejected with a 400 naming those entries. Personal API keys may query up to 1000 distinct players per 5 minutes; repeat lookups of the same players do not count again. Tagged players' formatted Hypixel display names are listed under `displaynames` when coral has a stored profile for them. Queried players may also be refreshed in the background. Tags with `hide_username` set omit both `added_by` and `added_by_username`.",
    request_body = BatchRequest,
    responses(
        (status = 200, description = "Batch lookup completed", body = BatchResponse),
        (status = 400, description = "Invalid request", body = crate::error::ErrorResponse),
        (status = 401, description = "Unauthorized", body = crate::error::ErrorResponse),
    ),
    tag = "Player",
)]
pub async fn batch_lookup(
    State(state): State<AppState>,
    session: Option<Extension<SessionAuth>>,
    minecraft: Option<Extension<MinecraftAuth>>,
    member: Option<Extension<AuthenticatedMember>>,
    developer: Option<Extension<DeveloperKeyAuth>>,
    Json(req): Json<BatchRequest>,
) -> Result<Json<BatchResponse>, ApiError> {
    if req.uuids.is_empty() {
        return Err(ApiError::BadRequest("uuids array is empty".into()));
    }
    if req.uuids.len() > MAX_BATCH_UUIDS {
        return Err(ApiError::BadRequest(format!(
            "batch size exceeds maximum of {MAX_BATCH_UUIDS}"
        )));
    }

    let uuids = player_uuids(&req.uuids)?;

    match (&session, &minecraft) {
        (Some(Extension(session)), _) => {
            enforce_uuid_budget(
                &state,
                &format!("sfuuids:{}", session.discord_id),
                uuids.len(),
            )
            .await?
        }
        (_, Some(Extension(minecraft))) => {
            enforce_uuid_budget(
                &state,
                &format!("mcuuids:{}", minecraft.uuid.simple()),
                uuids.len(),
            )
            .await?
        }
        _ => {
            let refresh = match (&member, &developer) {
                (Some(Extension(member)), None) => {
                    enforce_distinct_uuid_budget(&state, member.0.discord_id, &uuids).await?;
                    true
                }
                (Some(Extension(member)), Some(_)) => {
                    within_developer_refresh_budget(&state, member.0.discord_id, &uuids).await
                }
                _ => true,
            };
            if refresh {
                for uuid in &uuids {
                    spawn_background_refresh(&state, uuid);
                }
            }
        }
    }

    let batch = BlacklistRepository::new(state.db.pool())
        .get_players_batch(&uuids)
        .await
        .map_err(|e| ApiError::Internal(format!("batch lookup failed: {e}")))?;

    let tagged: Vec<&String> = batch
        .iter()
        .filter(|(_, tags)| !tags.is_empty())
        .map(|(uuid, _)| uuid)
        .collect();
    let keys: Vec<String> = tagged.iter().map(|uuid| display_name_key(uuid)).collect();
    let cached: Vec<Option<String>> = if keys.is_empty() {
        Vec::new()
    } else {
        state
            .redis
            .connection()
            .mget(&keys)
            .await
            .unwrap_or_else(|_| vec![None; keys.len()])
    };
    let mut displaynames = HashMap::new();
    for (uuid, cached) in tagged.into_iter().zip(cached) {
        let displayname = match cached {
            Some(cached) => (!cached.is_empty()).then_some(cached),
            // One at a time: a miss rebuilds the player's latest snapshot.
            None => cached_display_name(&state, uuid).await,
        };
        if let Some(displayname) = displayname {
            displaynames.insert(uuid.clone(), displayname);
        }
    }

    let mut names = HashMap::new();
    let mut players = HashMap::new();
    for (uuid, tags) in batch {
        players.insert(
            uuid,
            tag_responses(&tags, &state.discord, &mut names, false).await,
        );
    }

    Ok(Json(BatchResponse {
        players,
        displaynames,
    }))
}
