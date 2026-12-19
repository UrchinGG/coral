use std::env;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;
use utoipa::OpenApi;

use clients::{HypixelClient, LocalSkinProvider, MojangClient, SkinProvider};
use coral_redis::RedisPool;
use database::{Database, PoolSettings};

const DOCS_URL: &str = "https://urchin.gg/docs";

mod auth;
mod cache;
mod discord;
mod error;
mod heavy;
mod http;
mod openapi;
mod player_uuid;
mod rate_limit_headers;
mod reqlog;
mod responses;
mod routes;
mod state;
mod waste;

use state::{AppState, HealthProbe, PayNowConfig, StarfishConfig};

const API_POOL: PoolSettings = PoolSettings {
    max_connections: 50,
    acquire_timeout: std::time::Duration::from_secs(10),
    statement_timeout: std::time::Duration::from_secs(30),
    application_name: "coral-api",
};
const HEALTH_POOL: PoolSettings = PoolSettings {
    max_connections: 2,
    acquire_timeout: std::time::Duration::from_secs(1),
    statement_timeout: std::time::Duration::from_secs(1),
    application_name: "coral-api-health",
};
const HEALTH_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

#[tokio::main]
async fn main() -> Result<()> {
    init_logging();
    let state = init_state().await?;
    spawn_legacy_snapshot_conversion(state.db.clone());
    spawn_player_stats_backfill(state.db.clone());
    if state.starfish.is_some() {
        spawn_starfish_cleanup(state.db.clone());
        tokio::spawn(routes::starfish::plugins::backfill_release_content_hashes(
            state.db.clone(),
        ));
    }
    let (request_log, writer) = reqlog::start(&state)?;
    serve(build_router(state, request_log)).await?;
    reqlog::drain(writer).await;
    Ok(())
}

fn spawn_legacy_snapshot_conversion(db: std::sync::Arc<database::Database>) {
    tokio::spawn(async move {
        match database::convert_legacy_snapshots(db.pool()).await {
            Ok(0) => {}
            Ok(converted) => {
                tracing::info!("moved {converted} players to the new snapshot history")
            }
            Err(e) => tracing::warn!("moving players to the new snapshot history failed: {e}"),
        }
    });
}

fn spawn_player_stats_backfill(db: std::sync::Arc<database::Database>) {
    tokio::spawn(async move {
        match database::backfill_player_stats(db.pool()).await {
            Ok(0) => {}
            Ok(batches) => tracing::info!("backfilled player stats in {batches} batches"),
            Err(e) => tracing::warn!("backfilling player stats failed: {e}"),
        }
    });
}

fn spawn_starfish_cleanup(db: std::sync::Arc<database::Database>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            let repo = database::StarfishRepository::new(db.pool());
            if let Err(e) = repo.cleanup_expired().await {
                tracing::warn!("Starfish cleanup failed: {e}");
            }
        }
    });
}

fn init_logging() {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .init();
}

async fn init_state() -> Result<AppState> {
    let database_url = env::var("DATABASE_URL").expect("DATABASE_URL required");
    let redis_url = env::var("REDIS_URL").expect("REDIS_URL required");
    let db = Database::connect_with(&database_url, API_POOL).await?;
    db.migrate_tolerating_newer_schema().await?;
    let redis = RedisPool::connect(&redis_url).await?;
    let health = HealthProbe {
        pool: Database::connect_with(&database_url, HEALTH_POOL)
            .await?
            .pool()
            .clone(),
        redis: RedisPool::connect(&redis_url).await?.connection(),
    };
    let hypixel = env::var("HYPIXEL_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
        .and_then(|key| match HypixelClient::new(key, redis.connection()) {
            Ok(client) => Some(client),
            Err(e) => {
                tracing::error!("Hypixel client init failed: {e}");
                None
            }
        });
    if hypixel.is_none() {
        tracing::warn!("HYPIXEL_API_KEY unset - Hypixel-backed endpoints will return 503");
    }
    let mojang = MojangClient::new(redis.connection());
    let skin_provider = match LocalSkinProvider::new(mojang.clone(), redis.connection()) {
        Some(p) => {
            tracing::info!("Skin renderer initialized");
            Some(Arc::new(p) as Arc<dyn SkinProvider>)
        }
        None => {
            tracing::warn!("Skin renderer unavailable (no GPU) - /player/*/skin endpoint disabled");
            None
        }
    };
    let starfish = parse_starfish_config();
    let home_guild_id = env::var("HOME_GUILD_ID").ok().and_then(|v| v.parse().ok());
    Ok(AppState::new(
        db,
        hypixel,
        mojang,
        skin_provider,
        env::var("INTERNAL_API_KEY").ok(),
        redis,
        env::var("DISCORD_TOKEN").ok(),
        starfish,
        home_guild_id,
    )
    .with_health_probe(health))
}

fn parse_starfish_config() -> Option<StarfishConfig> {
    let hmac_secret: [u8; 32] = hex::decode(env::var("STARFISH_HMAC_SECRET").ok()?)
        .ok()?
        .try_into()
        .ok()?;

    let signing_key_bytes: [u8; 32] = hex::decode(
        env::var("STARFISH_ED25519_PRIVATE_KEY")
            .expect("STARFISH_ED25519_PRIVATE_KEY required when Starfish is enabled"),
    )
    .expect("STARFISH_ED25519_PRIVATE_KEY must be valid hex")
    .try_into()
    .expect("STARFISH_ED25519_PRIVATE_KEY must be 32 bytes");
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&signing_key_bytes);

    let config = StarfishConfig {
        hmac_secret,
        signing_key,
        discord_client_id: env::var("STARFISH_DISCORD_CLIENT_ID")
            .expect("STARFISH_DISCORD_CLIENT_ID required when Starfish is enabled"),
        discord_client_secret: env::var("STARFISH_DISCORD_CLIENT_SECRET")
            .expect("STARFISH_DISCORD_CLIENT_SECRET required when Starfish is enabled"),
        github_token: env::var("STARFISH_GITHUB_TOKEN")
            .expect("STARFISH_GITHUB_TOKEN required when Starfish is enabled"),
        github_repo: env::var("STARFISH_GITHUB_REPO")
            .expect("STARFISH_GITHUB_REPO required when Starfish is enabled"),
        paynow: parse_paynow_config(),
    };
    tracing::info!("Starfish licensing enabled");
    Some(config)
}

fn parse_paynow_config() -> Option<PayNowConfig> {
    // Compose passes unset variables through as empty strings.
    let var = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let config = PayNowConfig {
        store_id: var("PAYNOW_STORE_ID")?,
        product_id: var("PAYNOW_PRODUCT_ID")?,
        api_key: var("PAYNOW_API_KEY")?,
        webhook_secret: var("PAYNOW_WEBHOOK_SECRET")?,
    };
    tracing::info!("Starfish purchases enabled");
    Some(config)
}

fn build_router(state: AppState, request_log: reqlog::RequestLog) -> Router {
    let api = openapi::ApiDoc::openapi();
    Router::new()
        .route("/health", get(health_check))
        .route(
            "/openapi.json",
            get({
                let api = api.clone();
                move || async move { axum::Json(api) }
            }),
        )
        .route(
            "/llms.txt",
            get({
                let body = openapi::llms_txt(&api);
                move || async move { ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body) }
            }),
        )
        .route("/", get(|| async { Redirect::permanent(DOCS_URL) }))
        .nest("/v3", routes::router(state.clone()))
        .nest(
            routes::starfish::MOUNT_PREFIX,
            routes::starfish::router(state.clone()),
        )
        .nest(
            routes::starfish::LEGACY_MOUNT_PREFIX,
            routes::starfish::router(state.clone()),
        )
        .merge(routes::web::router())
        .layer(tower_http::catch_panic::CatchPanicLayer::new())
        .layer(axum::middleware::from_fn_with_state(
            request_log,
            reqlog::log_requests,
        ))
        .layer(axum::middleware::from_fn(rate_limit_headers::add_headers))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            REQUEST_TIMEOUT,
        ))
        .with_state(state)
}

#[utoipa::path(
    get,
    path = "/health",
    responses(
        (status = 200, description = "Service is healthy", body = serde_json::Value),
        (status = 503, description = "Service is degraded", body = serde_json::Value),
    ),
    tag = "Internal",
)]
pub async fn health_check(State(state): State<AppState>) -> Response {
    let mut redis = state.health.redis.clone();
    let ping = redis::cmd("PING");
    let (db_ok, redis_ok) = tokio::join!(
        tokio::time::timeout(
            HEALTH_PROBE_TIMEOUT,
            sqlx::query("SELECT 1").execute(&state.health.pool)
        ),
        tokio::time::timeout(HEALTH_PROBE_TIMEOUT, ping.query_async::<String>(&mut redis)),
    );
    let db_ok = matches!(db_ok, Ok(Ok(_)));
    let redis_ok = matches!(redis_ok, Ok(Ok(_)));
    let status = if db_ok && redis_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = serde_json::json!({
        "status": if db_ok && redis_ok { "healthy" } else { "degraded" },
        "postgres": db_ok,
        "redis": redis_ok,
    });
    (status, axum::Json(body)).into_response()
}

async fn serve(app: Router) -> Result<()> {
    let port: u16 = env::var("PORT")
        .unwrap_or_else(|_| "8000".into())
        .parse()
        .expect("PORT must be a number");
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("Coral API listening on {addr}");
    let listener = TcpListener::bind(addr).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
            tracing::info!("Shutdown signal received; draining requests");
        })
        .await?;
    Ok(())
}
