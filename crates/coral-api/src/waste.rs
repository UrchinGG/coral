use std::time::Duration;

use chrono::Utc;
use coral_redis::waste::{self, Charge, Reason, Waste};
use moka::future::Cache;
use reqlog::{KeyKind, Origin, current_caller, current_origin};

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

#[derive(Debug, Clone)]
pub struct PersonalCaller {
    member_id: i64,
    origin: Origin,
}

pub fn calling_personal_key() -> Option<PersonalCaller> {
    let caller = current_caller()?;
    match caller.key_kind {
        KeyKind::Personal => Some(PersonalCaller {
            member_id: caller.member_id?,
            origin: current_origin().unwrap_or_default(),
        }),
        _ => None,
    }
}

pub async fn charge_wasted_call(
    state: &AppState,
    caller: Option<PersonalCaller>,
    reason: Reason,
    player: &str,
) {
    let Some(caller) = caller else {
        return;
    };
    let member = caller.member_id;
    let waste = Waste {
        member_id: member,
        reason,
        player,
        route: caller.origin.route.as_deref(),
        user_agent: caller.origin.user_agent.as_deref(),
    };
    match waste::charge(&mut state.redis.connection(), &waste, Utc::now()).await {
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
