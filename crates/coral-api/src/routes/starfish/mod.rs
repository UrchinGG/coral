pub mod auth;
mod docs;
mod download;
mod license;
pub mod plugins;
mod purchase;
pub mod session_auth;
mod users;

use std::sync::Arc;

use crate::{
    error::ApiError,
    state::{AppState, StarfishConfig},
};
use axum::Router;

pub(crate) use download::latest_version;
pub(crate) use purchase::create_checkout;

pub const MOUNT_PREFIX: &str = "/api/v1";
/// Released Starfish builds call this path for licensing and updates.
pub const LEGACY_MOUNT_PREFIX: &str = "/api/v1/starfish";

pub(crate) fn require_starfish(state: &AppState) -> Result<Arc<StarfishConfig>, ApiError> {
    state
        .starfish
        .clone()
        .ok_or_else(|| ApiError::ServiceUnavailable("Starfish not configured".into()))
}

pub(crate) async fn rate_limit(state: &AppState, key: &str, limit: i64) -> Result<(), ApiError> {
    let key = bounded_key(key);
    match state.rate_limiter.check_and_record(&key, limit).await {
        Ok(result) if crate::rate_limit_headers::admit(result) => Ok(()),
        Ok(_) => Err(ApiError::RateLimited),
        Err(e) => {
            // Failing open keeps sign-in working through a Redis outage.
            tracing::warn!("Starfish rate limit {key} skipped, Redis failed: {e}");
            Ok(())
        }
    }
}

fn bounded_key(key: &str) -> std::borrow::Cow<'_, str> {
    use sha2::{Digest, Sha256};
    const MAX_KEY_LEN: usize = 128;
    if key.len() <= MAX_KEY_LEN {
        return key.into();
    }
    format!("sf:hashed:{}", hex::encode(Sha256::digest(key.as_bytes()))).into()
}

pub(crate) fn is_session_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn is_owner(discord_id: i64) -> bool {
    static OWNERS: std::sync::OnceLock<std::collections::HashSet<i64>> = std::sync::OnceLock::new();
    OWNERS
        .get_or_init(|| {
            std::env::var("OWNER_IDS")
                .unwrap_or_default()
                .split(',')
                .filter_map(|s| s.trim().parse::<i64>().ok())
                .collect()
        })
        .contains(&discord_id)
}

pub(crate) fn require_owner(
    caller: &session_auth::AuthenticatedStarfishUser,
) -> Result<(), ApiError> {
    if is_owner(caller.user.discord_id) {
        Ok(())
    } else {
        Err(ApiError::Forbidden("owner_only".into()))
    }
}

pub(crate) async fn resolve_discord_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    bearer_token: &str,
) -> Result<Option<database::starfish::StarfishUser>, ApiError> {
    let discord_id = bearer_discord_id(state, headers, bearer_token).await?;

    database::StarfishRepository::new(state.db.pool())
        .get_user_by_discord_id(discord_id)
        .await
        .map_err(Into::into)
}

const BEARER_CACHE_TTL_SECS: u64 = 300;
const INVALID_BEARER: &str = "invalid";

async fn bearer_discord_id(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    bearer_token: &str,
) -> Result<i64, ApiError> {
    use redis::AsyncCommands;
    use sha2::{Digest, Sha256};

    let invalid = || ApiError::Unauthorized("Invalid Discord token".into());
    let cache_key = format!(
        "sf:bearer:{}",
        hex::encode(Sha256::digest(bearer_token.as_bytes()))
    );
    let mut redis = state.redis.connection();
    if let Ok(Some(cached)) = redis.get::<_, Option<String>>(&cache_key).await {
        return cached.parse().map_err(|_| invalid());
    }

    let ip = crate::reqlog::limit_key(crate::reqlog::client_ip(headers));
    rate_limit(state, &format!("sf:bearer-lookup:{ip}"), 30).await?;
    rate_limit(state, "sf:bearer-lookup:all", BEARER_LOOKUPS_PER_WINDOW).await?;

    let discord_id = match auth::fetch_discord_user(bearer_token).await {
        Ok(user) => user.id.parse::<i64>().ok(),
        Err(ApiError::Unauthorized(_)) => None,
        Err(e) => return Err(e),
    };
    let cached = discord_id.map_or_else(|| INVALID_BEARER.to_string(), |id| id.to_string());
    let _: Result<(), _> = redis
        .set_ex(&cache_key, cached, BEARER_CACHE_TTL_SECS)
        .await;
    discord_id.ok_or_else(invalid)
}

/// Discord bans an address after 10,000 invalid requests in 10 minutes, so unknown
/// bearer tokens are checked well below that across every caller together.
const BEARER_LOOKUPS_PER_WINDOW: i64 = 2_000;

pub fn router(state: AppState) -> Router<AppState> {
    if state.starfish.is_none() {
        tracing::info!("Starfish routes disabled (no config)");
        return Router::new();
    }

    Router::new()
        .merge(auth::router(state.clone()))
        .merge(license::router())
        .merge(purchase::router())
        .merge(docs::router())
        .merge(download::router())
        .merge(users::router(state.clone()))
        .merge(plugins::router(state))
}
