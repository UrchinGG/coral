mod budget;
mod error;
mod extension;
mod hypixel;
mod mojang;
mod mojang_calls;
mod ratelimit;
mod serde_ts;
mod skin;
pub mod view;

pub use budget::{
    BUDGET_TTL_SECS, BudgetError, HYPIXEL_BUDGET_KEY, HypixelBudget, hypixel_budget,
    publish_hypixel_budget,
};
pub use error::ClientError;
pub use extension::{
    ActionOutcome, Extension, ExtensionContext, ExtensionError, ExtensionFlag, FlagLevel,
    extensions,
};
pub use hypixel::{BACKGROUND_FILL, Fetched, HypixelClient};
pub use mojang::{
    MojangClient, NAME_LOOKUP_BUDGET_PREFIX, NAME_LOOKUP_WINDOW_SECS, NAME_LOOKUPS_PER_WINDOW,
    PlayerIdentity, PlayerProfile, has_joined, is_uuid, normalize_uuid,
};
pub use mojang_calls::{
    MOJANG_BUDGET_REFUSED_PREFIX, MOJANG_CALL_TTL_SECS, MOJANG_LAST_LIMITED_TTL_SECS,
    MOJANG_UPSTREAM_PREFIX, MojangEndpoint, MojangOutcome, mojang_call_key,
    mojang_last_limited_key, mojang_refused_key, unix_minute,
};
pub use ratelimit::{PENALTY_KEY_PATTERN, RateBudget};
pub use skin::{LocalSkinProvider, SkinImage, SkinProvider};
