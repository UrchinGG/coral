#[cfg(unix)]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use serenity::all::*;
use tokio::sync::mpsc;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{EnvFilter, fmt};

use clients::{LocalSkinProvider, MojangClient, SkinProvider};
use coral_redis::{EventPublisher, RedisPool, SyncEventPublisher};
use database::Database;

use coral_bot::api::CoralApiClient;
use coral_bot::failure_log::{self, Failure};
use coral_bot::framework::{Data, Handler};

#[tokio::main]
async fn main() -> Result<()> {
    let failures = init_logging();
    let data = init_data().await?;
    let mut client = build_client(data, failures).await?;
    tracing::info!("Starting Coral Bot");
    client.start_autosharded().await?;
    Ok(())
}

fn init_logging() -> mpsc::Receiver<Failure> {
    dotenvy::dotenv().ok();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("info,wgpu_core=error,wgpu_hal=error,naga=error,serenity=warn")
    });
    let (failure_layer, failures) = failure_log::channel();
    tracing_subscriber::registry()
        .with(fmt::layer().with_filter(filter))
        .with(failure_layer.with_filter(filter_fn(failure_log::is_reported)))
        .init();
    failures
}

async fn init_data() -> Result<Data> {
    render::init_canvas();
    tokio::task::spawn_blocking(coral_bot::commands::user::wrapped::cards::warm_backdrops);

    let database_url = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL required");
    let api_url = env::var("CORAL_API_URL").expect("CORAL_API_URL required");
    let api_key = env::var("INTERNAL_API_KEY").expect("INTERNAL_API_KEY required");

    let db = Database::connect_as(&database_url, "coral-bot").await?;
    if let Err(e) = db.migrate().await {
        tracing::warn!("Migration skipped: {e}");
    }
    let redis = RedisPool::connect(&redis_url).await?;
    let event_publisher = EventPublisher::new(redis.clone());
    let sync_event_publisher = SyncEventPublisher::new(redis.clone());
    let api = CoralApiClient::new(api_url, api_key);
    let mojang = MojangClient::new(redis.connection());
    let skin_provider: Arc<dyn SkinProvider> = Arc::new(
        LocalSkinProvider::new(mojang, redis.connection())
            .expect("Failed to initialize skin renderer"),
    );

    let review_forum_id = parse_channel_id("REVIEW_FORUM_ID");
    let evidence_forum_id = parse_channel_id("EVIDENCE_FORUM_ID");
    let blacklist_channel_id = parse_channel_id("BLACKLIST_CHANNEL_ID");
    let mod_channel_id = parse_channel_id("MOD_CHANNEL_ID");

    tracing::info!(
        "Channels: blacklist={:?} mod={:?} review={:?} evidence={:?}",
        blacklist_channel_id,
        mod_channel_id,
        review_forum_id,
        evidence_forum_id,
    );

    Ok(Data {
        db: Arc::new(db),
        api: Arc::new(api),
        skin_provider,
        owner_ids: parse_owner_ids(),
        home_guild_id: parse_guild_id("HOME_GUILD_ID"),
        guild_member_counts: Arc::new(Mutex::new(HashMap::new())),
        blacklist_channel_id,
        mod_channel_id,
        review_forum_id,
        evidence_forum_id,
        redis,
        redis_url,
        event_publisher,
        sync_event_publisher,
        bedwars_images: Arc::new(Mutex::new(HashMap::new())),
        duels_images: Arc::new(Mutex::new(HashMap::new())),
        session_images: Arc::new(Mutex::new(HashMap::new())),
        session_duels_images: Arc::new(Mutex::new(HashMap::new())),
        pending_overwrites: Arc::new(Mutex::new(HashMap::new())),
        guide_thread_id: Arc::new(RwLock::new(None)),
        sync_cooldowns: Arc::new(Mutex::new(HashMap::new())),
        active_interactions: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        started_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        info_cache: Arc::new(Mutex::new(Default::default())),
        leaderboard_cache: Arc::new(Mutex::new(Default::default())),
        wrapped: Arc::new(Default::default()),
    })
}

fn parse_owner_ids() -> Vec<u64> {
    env::var("OWNER_IDS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect()
}

fn parse_channel_id(name: &str) -> Option<ChannelId> {
    let raw = env::var(name).ok()?;
    let id = raw.trim().parse::<u64>().ok()?;
    Some(ChannelId::new(id))
}

fn parse_guild_id(name: &str) -> Option<GuildId> {
    let raw = env::var(name).ok()?;
    let id = raw.trim().parse::<u64>().ok()?;
    Some(GuildId::new(id))
}

async fn build_client(data: Data, failures: mpsc::Receiver<Failure>) -> Result<Client> {
    let token = Token::from_env("DISCORD_TOKEN").expect("Invalid DISCORD_TOKEN");
    let intents = GatewayIntents::GUILDS | GatewayIntents::GUILD_MESSAGES;

    let mut cache_settings = serenity::cache::Settings::default();
    cache_settings.cache_guilds = false;
    cache_settings.cache_users = false;
    cache_settings.cache_channels = false;

    Ok(Client::builder(token, intents)
        .cache_settings(cache_settings)
        .event_handler(Arc::new(Handler::new(data, failures)))
        .await?)
}
