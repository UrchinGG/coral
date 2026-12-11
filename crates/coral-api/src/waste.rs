use std::time::Duration;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use coral_redis::waste::{self, Charge};
use moka::future::Cache;
use reqlog::{KeyKind, current_caller};

use crate::error::ErrorResponse;
use crate::state::AppState;

pub const BLOCKED_MESSAGE: &str = "Key blocked for wasting Hypixel requests. If you believe this is a mistake, open a ticket in the Urchin Discord server: discord.gg/urchin";

const REMEMBER_BLOCKED_FOR: Duration = Duration::from_secs(60);
const REMEMBER_BLOCKED_KEYS: u64 = 10_000;

pub type BlockedKeys = Cache<String, i64>;

pub fn blocked_keys() -> BlockedKeys {
    Cache::builder()
        .max_capacity(REMEMBER_BLOCKED_KEYS)
        .time_to_live(REMEMBER_BLOCKED_FOR)
        .build()
}

pub async fn remembered_block(state: &AppState, api_key: &str) -> Option<i64> {
    state.blocked_keys.get(api_key).await
}

pub fn calling_personal_key() -> Option<i64> {
    let caller = current_caller()?;
    match caller.key_kind {
        KeyKind::Personal => caller.member_id,
        _ => None,
    }
}

pub async fn charge_wasted_call(state: &AppState, personal_key: Option<i64>) {
    let Some(member) = personal_key else {
        return;
    };
    match waste::charge(&mut state.redis.connection(), member, Utc::now()).await {
        Ok(Charge::Blocked) => {
            tracing::warn!("blocked member {member}'s personal key for wasting Hypixel calls")
        }
        Ok(Charge::Within) => {}
        Err(e) => tracing::warn!("failed to charge a wasted Hypixel call to member {member}: {e}"),
    }
}

pub async fn is_blocked(state: &AppState, api_key: &str, member: i64) -> bool {
    let blocked = waste::is_blocked(&mut state.redis.connection(), member)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                "failed to check whether member {member}'s personal key is blocked: {e}"
            );
            false
        });
    if blocked {
        state.blocked_keys.insert(api_key.to_owned(), member).await;
    }
    blocked
}

pub fn blocked_response() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse {
            error: BLOCKED_MESSAGE.to_owned(),
        }),
    )
        .into_response()
}
