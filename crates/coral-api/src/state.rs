use std::sync::Arc;

use clients::{HypixelClient, MojangClient, SkinProvider};
use coral_redis::{EventPublisher, RateLimiter, RedisPool, SyncEventPublisher};
use database::Database;

use crate::discord::DiscordResolver;
use crate::error::ApiError;
use crate::waste::{BlockedKeys, blocked_keys};

pub struct StarfishConfig {
    pub hmac_secret: [u8; 32],
    pub signing_key: ed25519_dalek::SigningKey,
    pub discord_client_id: String,
    pub discord_client_secret: String,
    pub github_token: String,
    pub github_repo: String,
    pub paynow: Option<PayNowConfig>,
}

pub struct PayNowConfig {
    pub store_id: String,
    pub product_id: String,
    pub api_key: String,
    pub webhook_secret: String,
}

#[derive(Clone)]
pub struct HealthProbe {
    pub pool: sqlx::PgPool,
    pub redis: redis::aio::ConnectionManager,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub hypixel: Option<Arc<HypixelClient>>,
    pub mojang: Arc<MojangClient>,
    pub skin_provider: Option<Arc<dyn SkinProvider>>,
    pub internal_api_key: Option<String>,
    pub redis: RedisPool,
    pub event_publisher: EventPublisher,
    pub sync_events: SyncEventPublisher,
    pub rate_limiter: RateLimiter,
    pub discord: Arc<DiscordResolver>,
    pub starfish: Option<Arc<StarfishConfig>>,
    pub home_guild_id: Option<u64>,
    pub blocked_keys: BlockedKeys,
    pub health: HealthProbe,
}

impl AppState {
    pub fn new(
        db: Database,
        hypixel: Option<HypixelClient>,
        mojang: MojangClient,
        skin_provider: Option<Arc<dyn SkinProvider>>,
        internal_api_key: Option<String>,
        redis: RedisPool,
        discord_token: Option<String>,
        starfish: Option<StarfishConfig>,
        home_guild_id: Option<u64>,
    ) -> Self {
        let health = HealthProbe {
            pool: db.pool().clone(),
            redis: redis.connection(),
        };
        Self {
            health,
            event_publisher: EventPublisher::new(redis.clone()),
            sync_events: SyncEventPublisher::new(redis.clone()),
            rate_limiter: RateLimiter::new(redis.clone()),
            discord: Arc::new(DiscordResolver::new(
                discord_token.unwrap_or_default(),
                redis.connection(),
            )),
            db: Arc::new(db),
            hypixel: hypixel.map(Arc::new),
            mojang: Arc::new(mojang),
            skin_provider,
            internal_api_key,
            redis,
            starfish: starfish.map(Arc::new),
            home_guild_id,
            blocked_keys: blocked_keys(),
        }
    }

    pub fn with_health_probe(mut self, health: HealthProbe) -> Self {
        self.health = health;
        self
    }

    pub fn require_hypixel(&self) -> Result<&HypixelClient, ApiError> {
        self.hypixel
            .as_deref()
            .ok_or_else(|| ApiError::ServiceUnavailable("Hypixel API not configured".into()))
    }
}
