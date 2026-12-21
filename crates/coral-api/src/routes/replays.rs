use std::io::ErrorKind;
use std::path::{Path as FilePath, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use utoipa::ToSchema;
use uuid::Uuid;

use database::{ReplayRecording, ReplayRecordingRepository, permissions};

use crate::auth::{AuthenticatedMember, DeveloperKeyAuth, InternalAuth};
use crate::error::{ApiError, ErrorResponse};
use crate::state::AppState;

const RECORDINGS_DIRECTORY: &str = "RECORDINGS_DIR";
const DEFAULT_RECORDINGS_DIRECTORY: &str = "/recordings";
const RECORDING_EXTENSION: &str = "urp";
const DOWNLOAD_EXTENSION: &str = "mcpr";
const RECORDING_CONTENT_TYPE: &str = "application/zip";
const READY: &str = "ready";
const CORAL_SERVICES: i64 = 0;

const CONCURRENT_MCPR_REBUILDS: usize = 2;
const REBUILD_QUEUE_TIMEOUT: Duration = Duration::from_secs(10);
const CACHED_MCPR_BYTES: u64 = 256 * 1024 * 1024;
const CACHE_MCPR_FOR: Duration = Duration::from_secs(60 * 60);

// Rebuilding a long recording takes seconds of CPU and hundreds of MB, so each .mcpr is
// rebuilt once and cached, few rebuilds run at once, and a download that can't start one
// in time gets a 503 instead of waiting.
static MCPR_REBUILDS: Semaphore = Semaphore::const_new(CONCURRENT_MCPR_REBUILDS);
static REBUILT_MCPRS: LazyLock<Cache<Uuid, Bytes>> = LazyLock::new(|| {
    Cache::builder()
        .weigher(|_, archive: &Bytes| u32::try_from(archive.len()).unwrap_or(u32::MAX))
        .max_capacity(CACHED_MCPR_BYTES)
        .time_to_idle(CACHE_MCPR_FOR)
        .build()
});

#[derive(Deserialize, ToSchema)]
pub struct ReplayRequest {
    /// A Hypixel replay ID, or the `/replay <id>` command it came in.
    pub replay: String,
    /// Lets anyone watch the recording on urchin.gg. Only applies to a replay not submitted before.
    #[serde(default)]
    pub public: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct ReplayAccessRequest {
    /// Whether anyone may watch the recording on urchin.gg without the key in its link.
    pub public: Option<bool>,
    /// Replaces the key in a private recording's `watch_url`, so links handed out before stop working.
    #[serde(default)]
    pub reset_watch_link: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ReplayRecordingResponse {
    pub replay_id: String,
    /// Whether anyone may watch the recording on urchin.gg.
    pub public: bool,
    /// Opens the recording in the Urchin viewer. A private recording's link carries a key: anyone holding the link can watch.
    pub watch_url: String,
    /// `queued`, `recording`, `ready` or `failed`.
    pub state: String,
    /// Why a recording failed or is waiting; empty otherwise.
    pub detail: String,
    /// The game's length, once recorded.
    pub duration_ms: Option<i32>,
    /// Size of the stored archive, which can be smaller than the .mcpr download.
    pub size_bytes: Option<i64>,
    pub queued_at: String,
    pub finished_at: Option<String>,
}

pub struct ReplayCaller {
    requested_by: i64,
}

impl<S: Send + Sync> FromRequestParts<S> for ReplayCaller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        if parts.extensions.get::<InternalAuth>().is_some() {
            return Ok(Self {
                requested_by: CORAL_SERVICES,
            });
        }
        match (
            parts.extensions.get::<DeveloperKeyAuth>(),
            parts.extensions.get::<AuthenticatedMember>(),
        ) {
            (Some(key), Some(AuthenticatedMember(member))) if key.has(permissions::REPLAYS) => {
                Ok(Self {
                    requested_by: member.discord_id,
                })
            }
            _ => Err(ApiError::Forbidden(
                "requires the Replays permission".into(),
            )),
        }
    }
}

impl ReplayCaller {
    fn manages(&self, recording: &ReplayRecording) -> bool {
        self.requested_by == CORAL_SERVICES || self.requested_by == recording.requested_by
    }
}

impl From<ReplayRecording> for ReplayRecordingResponse {
    fn from(recording: ReplayRecording) -> Self {
        ReplayRecordingResponse {
            replay_id: recording.replay_id.to_string(),
            public: recording.public,
            watch_url: recording.watch_url(),
            state: recording.state,
            detail: recording.state_detail,
            duration_ms: recording.duration_ms,
            size_bytes: recording.size_bytes,
            queued_at: recording.queued_at.to_rfc3339(),
            finished_at: recording.finished_at.map(|at| at.to_rfc3339()),
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/replays", post(submit_replay))
        .route(
            "/replays/{replay_id}",
            get(replay_status).patch(set_replay_access),
        )
        .route("/replays/{replay_id}/download", get(download_replay))
}

#[utoipa::path(
    post,
    path = "/v3/replays",
    description = "Queues a Hypixel replay for recording by Urchin's bots and returns its recording. A replay is recorded once: submitting one that is already queued, recording or recorded returns that recording unchanged. Poll `/v3/replays/{replay_id}` until `state` is `ready` or `failed`. Requires the `Replays` permission.",
    request_body = ReplayRequest,
    responses(
        (status = 200, description = "The replay's recording", body = ReplayRecordingResponse),
        (status = 400, description = "Not a replay ID", body = ErrorResponse),
        (status = 403, description = "Missing the Replays permission", body = ErrorResponse),
    ),
    tag = "Replays",
    security(("api_key" = []))
)]
pub async fn submit_replay(
    State(state): State<AppState>,
    caller: ReplayCaller,
    Json(request): Json<ReplayRequest>,
) -> Result<Json<ReplayRecordingResponse>, ApiError> {
    let replay_id = blacklist::parse_replay(&request.replay)
        .and_then(|replay| Uuid::parse_str(&replay.id).ok())
        .ok_or_else(|| ApiError::BadRequest("replay must be a Hypixel replay ID".into()))?;
    let recordings = ReplayRecordingRepository::new(state.db.pool());
    recordings
        .enqueue(replay_id, caller.requested_by, request.public)
        .await?;
    Ok(Json(recording(&state, replay_id).await?.into()))
}

#[utoipa::path(
    get,
    path = "/v3/replays/{replay_id}",
    description = "Returns the recording of a replay that was submitted here or cited in a tag review. Requires the `Replays` permission.",
    params(("replay_id" = String, Path, description = "Hypixel replay ID")),
    responses(
        (status = 200, description = "The replay's recording", body = ReplayRecordingResponse),
        (status = 403, description = "Missing the Replays permission", body = ErrorResponse),
        (status = 404, description = "Never submitted", body = ErrorResponse),
    ),
    tag = "Replays",
    security(("api_key" = []))
)]
pub async fn replay_status(
    State(state): State<AppState>,
    _caller: ReplayCaller,
    Path(replay_id): Path<Uuid>,
) -> Result<Json<ReplayRecordingResponse>, ApiError> {
    Ok(Json(recording(&state, replay_id).await?.into()))
}

#[utoipa::path(
    patch,
    path = "/v3/replays/{replay_id}",
    description = "Changes who may watch a recording you submitted on urchin.gg: make it public or private, or replace the key in its private `watch_url`. A replay cited in a published tag review is always made public. Requires the `Replays` permission.",
    params(("replay_id" = String, Path, description = "Hypixel replay ID")),
    request_body = ReplayAccessRequest,
    responses(
        (status = 200, description = "The replay's recording", body = ReplayRecordingResponse),
        (status = 403, description = "Missing the Replays permission, or submitted by someone else", body = ErrorResponse),
        (status = 404, description = "Never submitted", body = ErrorResponse),
    ),
    tag = "Replays",
    security(("api_key" = []))
)]
pub async fn set_replay_access(
    State(state): State<AppState>,
    caller: ReplayCaller,
    Path(replay_id): Path<Uuid>,
    Json(request): Json<ReplayAccessRequest>,
) -> Result<Json<ReplayRecordingResponse>, ApiError> {
    if !caller.manages(&recording(&state, replay_id).await?) {
        return Err(ApiError::Forbidden(
            "only the key that submitted a replay may change its access".into(),
        ));
    }
    let recordings = ReplayRecordingRepository::new(state.db.pool());
    if let Some(public) = request.public {
        recordings.set_public(replay_id, public).await?;
    }
    if request.reset_watch_link {
        recordings.reset_share_key(replay_id).await?;
    }
    Ok(Json(recording(&state, replay_id).await?.into()))
}

#[utoipa::path(
    get,
    path = "/v3/replays/{replay_id}/download",
    description = "Downloads a recorded replay as a ReplayMod `.mcpr` archive: the full Minecraft 1.8.9 (protocol 47) packet stream Hypixel's replay viewer sent, from the start of the game to its end. Available once the recording's `state` is `ready`. Requires the `Replays` permission.",
    params(("replay_id" = String, Path, description = "Hypixel replay ID")),
    responses(
        (status = 200, description = "The `.mcpr` archive", content_type = "application/zip"),
        (status = 403, description = "Missing the Replays permission", body = ErrorResponse),
        (status = 404, description = "Never submitted, or not recorded yet", body = ErrorResponse),
        (status = 503, description = "Too many downloads are being prepared; retry shortly", body = ErrorResponse),
    ),
    tag = "Replays",
    security(("api_key" = []))
)]
pub async fn download_replay(
    State(state): State<AppState>,
    _caller: ReplayCaller,
    Path(replay_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    archive(&recording(&state, replay_id).await?).await
}

pub(crate) async fn recording(
    state: &AppState,
    replay_id: Uuid,
) -> Result<ReplayRecording, ApiError> {
    ReplayRecordingRepository::new(state.db.pool())
        .get(replay_id)
        .await?
        .ok_or_else(|| ApiError::NotFound(format!("replay {replay_id} was never submitted")))
}

pub(crate) async fn archive(recording: &ReplayRecording) -> Result<Response, ApiError> {
    let replay_id = recording.replay_id;
    require_ready(recording)?;
    let (body, length) = read_mcpr(&recordings_directory(), replay_id).await?;
    Ok(attachment(
        format!("{replay_id}.{DOWNLOAD_EXTENSION}"),
        RECORDING_CONTENT_TYPE,
        body,
        length,
    ))
}

/// The recording exactly as stored, for the web viewer, which reads both formats. Streaming it
/// means a page view never pays for a .mcpr rebuild.
pub(crate) async fn stored_archive(recording: &ReplayRecording) -> Result<Response, ApiError> {
    let replay_id = recording.replay_id;
    require_ready(recording)?;
    let urp = recordings_directory().join(format!("{replay_id}.{RECORDING_EXTENSION}"));
    let (path, content_type) = match tokio::fs::try_exists(&urp).await {
        Ok(true) => (urp, "application/octet-stream"),
        Ok(false) => (
            urp.with_extension(DOWNLOAD_EXTENSION),
            RECORDING_CONTENT_TYPE,
        ),
        Err(error) => return Err(unreadable(replay_id, error)),
    };
    let (body, length) = stream_file(&path)
        .await
        .map_err(|error| unreadable(replay_id, error))?;
    let file_name = path.file_name().unwrap_or_default().to_string_lossy();
    Ok(attachment(
        file_name.into_owned(),
        content_type,
        body,
        length,
    ))
}

fn require_ready(recording: &ReplayRecording) -> Result<(), ApiError> {
    if recording.state == READY {
        return Ok(());
    }
    Err(ApiError::NotFound(format!(
        "replay {} is {}, not recorded yet",
        recording.replay_id, recording.state
    )))
}

fn attachment(file_name: String, content_type: &str, body: Body, length: u64) -> Response {
    let headers = [
        (header::CONTENT_TYPE, content_type.to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file_name}\""),
        ),
        (header::CONTENT_LENGTH, length.to_string()),
    ];
    (headers, body).into_response()
}

async fn stream_file(path: &std::path::Path) -> std::io::Result<(Body, u64)> {
    let file = tokio::fs::File::open(path).await?;
    let length = file.metadata().await?.len();
    Ok((
        Body::from_stream(tokio_util::io::ReaderStream::new(file)),
        length,
    ))
}

// The recorder stores URP1 archives, rebuilt into .mcpr on first download; recordings from
// before it are still .mcpr files and stream straight from disk.
async fn read_mcpr(directory: &FilePath, replay_id: Uuid) -> Result<(Body, u64), ApiError> {
    let stored = directory.join(format!("{replay_id}.{RECORDING_EXTENSION}"));
    match tokio::fs::metadata(&stored).await {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return stream_file(&stored.with_extension(DOWNLOAD_EXTENSION))
                .await
                .map_err(|error| unreadable(replay_id, error));
        }
        Err(error) => return Err(unreadable(replay_id, error)),
    }
    let archive = REBUILT_MCPRS
        .try_get_with(replay_id, rebuild_mcpr(&stored, replay_id))
        .await
        .map_err(Arc::unwrap_or_clone)?;
    let length = archive.len() as u64;
    Ok((Body::from(archive), length))
}

async fn rebuild_mcpr(stored: &FilePath, replay_id: Uuid) -> Result<Bytes, ApiError> {
    // Taken before reading so queued requests don't each hold a whole archive in memory.
    let permit = tokio::time::timeout(REBUILD_QUEUE_TIMEOUT, MCPR_REBUILDS.acquire())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            ApiError::ServiceUnavailable(
                "too many replay downloads are being prepared; retry shortly".into(),
            )
        })?;
    let urp = tokio::fs::read(stored)
        .await
        .map_err(|error| unreadable(replay_id, error))?;
    tokio::task::spawn_blocking(move || {
        // Held here so a dropped request can't free the slot while its rebuild still runs.
        let _permit = permit;
        replay_file::Recording::open(&urp)?.to_mcpr()
    })
    .await
    .map_err(|error| unreadable(replay_id, error))?
    .map(Bytes::from)
    .map_err(|error| unreadable(replay_id, error))
}

fn unreadable(replay_id: Uuid, error: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(format!("recording {replay_id} is unreadable: {error}"))
}

fn recordings_directory() -> PathBuf {
    std::env::var(RECORDINGS_DIRECTORY)
        .unwrap_or_else(|_| DEFAULT_RECORDINGS_DIRECTORY.to_owned())
        .into()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use clients::MojangClient;
    use coral_redis::RedisPool;
    use database::{BlacklistRepository, Database, MemberRepository};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    const INTERNAL_KEY: &str = "replays-test-internal-key";
    const ARCHIVE: &[u8] = b"PK recorded packets";
    const TAGGER: i64 = 880_000_000_000_000_001;

    struct Api {
        router: Router,
        state: AppState,
        _log: reqlog::LogReceiver,
    }

    async fn api() -> Option<Api> {
        dotenvy::dotenv().ok();
        let db = Database::connect(&std::env::var("DATABASE_URL").ok()?)
            .await
            .ok()?;
        let redis = RedisPool::connect(&std::env::var("REDIS_URL").ok()?)
            .await
            .ok()?;
        let state = AppState::new(
            db,
            None,
            MojangClient::new(redis.connection()),
            None,
            Some(INTERNAL_KEY.into()),
            redis,
            None,
            None,
            None,
        );
        let (request_log, log) = reqlog::channel();
        Some(Api {
            router: crate::build_router(state.clone(), request_log),
            state,
            _log: log,
        })
    }

    impl Api {
        async fn call(&self, method: Method, uri: &str, key: &str, body: Value) -> (u16, Vec<u8>) {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .header("X-API-Key", key)
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = self.router.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, bytes.to_vec())
        }

        async fn developer(&self, permissions: i64) -> String {
            let discord_id = 880_000_000_000_000_000 + i64::from(Uuid::new_v4().as_fields().1);
            let member = MemberRepository::new(self.state.db.pool())
                .create(discord_id)
                .await
                .unwrap();
            let api_key = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO developer_keys (member_id, api_key, permissions) VALUES ($1, $2, $3)",
            )
            .bind(member.id)
            .bind(&api_key)
            .bind(permissions)
            .execute(self.state.db.pool())
            .await
            .unwrap();
            api_key
        }

        async fn site_tags(&self, replay_id: Uuid) -> (u16, Value) {
            let request = Request::builder()
                .uri(format!("/me/replays/{replay_id}/tags"))
                .body(Body::empty())
                .unwrap();
            let response = self.router.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }
    }

    fn state_of(body: &[u8]) -> String {
        let recording: Value = serde_json::from_slice(body).unwrap();
        recording["state"].as_str().unwrap_or_default().to_owned()
    }

    fn watch_url_of(body: &[u8]) -> String {
        let recording: Value = serde_json::from_slice(body).unwrap();
        recording["watch_url"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    #[tokio::test]
    async fn a_replay_is_submitted_once_and_downloads_when_recorded() {
        let Some(api) = api().await else {
            return;
        };
        let directory = std::env::temp_dir().join(format!("recordings-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        unsafe { std::env::set_var(RECORDINGS_DIRECTORY, &directory) };
        let without = api.developer(permissions::HYPIXEL).await;
        let key = api.developer(permissions::REPLAYS).await;
        let replay_id = Uuid::new_v4();
        let command = json!({ "replay": format!("/replay {replay_id} #12:30") });
        let status_uri = format!("/v3/replays/{replay_id}");
        let download_uri = format!("{status_uri}/download");

        let refused = api.call(Method::POST, "/v3/replays", &without, command.clone());
        assert_eq!(refused.await.0, 403);
        let garbage = api.call(Method::POST, "/v3/replays", &key, json!({ "replay": "gg" }));
        assert_eq!(garbage.await.0, 400);
        assert_eq!(
            api.call(Method::GET, &status_uri, &key, Value::Null)
                .await
                .0,
            404
        );

        for _ in 0..2 {
            let (status, body) = api
                .call(Method::POST, "/v3/replays", &key, command.clone())
                .await;
            assert_eq!((status, state_of(&body).as_str()), (200, "queued"));
        }
        assert_eq!(
            api.call(Method::GET, &download_uri, &key, Value::Null)
                .await
                .0,
            404
        );

        let other = api.developer(permissions::REPLAYS).await;
        let open = json!({ "public": true, "reset_watch_link": true });
        assert_eq!(
            api.call(Method::PATCH, &status_uri, &other, open.clone())
                .await
                .0,
            403
        );
        let private_link = watch_url_of(
            &api.call(Method::GET, &status_uri, &key, Value::Null)
                .await
                .1,
        );
        assert!(private_link.contains("&key="));
        let site_uri = format!("/me/replays/{replay_id}");
        let key_query = private_link.split_once('&').unwrap().1;
        let api = &api;
        let site =
            |uri: String| async move { api.call(Method::GET, &uri, "", Value::Null).await.0 };
        assert_eq!(site(site_uri.clone()).await, 401);
        assert_eq!(site(format!("{site_uri}?key=wrong")).await, 401);
        assert_eq!(site(format!("{site_uri}?{key_query}")).await, 200);
        let (status, body) = api.call(Method::PATCH, &status_uri, &key, open).await;
        assert_eq!(status, 200);
        assert!(!watch_url_of(&body).contains("key="));
        assert_eq!(site(site_uri.clone()).await, 200);

        std::fs::write(directory.join(format!("{replay_id}.mcpr")), ARCHIVE).unwrap();
        ReplayRecordingRepository::new(api.state.db.pool())
            .mark_ready(replay_id, 714_000, ARCHIVE.len() as i64)
            .await
            .unwrap();
        let (status, body) = api
            .call(Method::GET, &status_uri, INTERNAL_KEY, Value::Null)
            .await;
        assert_eq!((status, state_of(&body).as_str()), (200, "ready"));
        let (status, archive) = api
            .call(Method::GET, &download_uri, &key, Value::Null)
            .await;
        assert_eq!((status, archive.as_slice()), (200, ARCHIVE));

        std::fs::remove_dir_all(&directory).unwrap();
        sqlx::query("DELETE FROM replay_recordings WHERE replay_id = $1")
            .bind(replay_id)
            .execute(api.state.db.pool())
            .await
            .unwrap();
    }

    async fn mcpr_bytes(read: Result<(Body, u64), ApiError>) -> Vec<u8> {
        let (body, length) = read.unwrap();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        assert_eq!(bytes.len() as u64, length);
        bytes.to_vec()
    }

    #[tokio::test(start_paused = true)]
    async fn a_urp_recording_downloads_as_the_mcpr_it_replaces() {
        let directory = std::env::temp_dir().join(format!("recordings-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let (stored, queued, legacy) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let packets = [(0, &[0x02, 1][..]), (50, &[0x03, 2, 3][..])];
        let urp = replay_file::encode_urp(packets, "mc.hypixel.net").unwrap();
        std::fs::write(directory.join(format!("{stored}.urp")), &urp).unwrap();
        std::fs::write(directory.join(format!("{queued}.urp")), &urp).unwrap();
        std::fs::write(directory.join(format!("{legacy}.mcpr")), ARCHIVE).unwrap();

        let mcpr = replay_file::Recording::from_packets(packets, "mc.hypixel.net")
            .to_mcpr()
            .unwrap();
        assert_eq!(mcpr_bytes(read_mcpr(&directory, stored).await).await, mcpr);
        assert_eq!(
            mcpr_bytes(read_mcpr(&directory, legacy).await).await,
            ARCHIVE
        );
        assert!(read_mcpr(&directory, Uuid::new_v4()).await.is_err());

        let busy = MCPR_REBUILDS
            .acquire_many(CONCURRENT_MCPR_REBUILDS as u32)
            .await
            .unwrap();
        assert_eq!(mcpr_bytes(read_mcpr(&directory, stored).await).await, mcpr);
        assert_eq!(
            mcpr_bytes(read_mcpr(&directory, legacy).await).await,
            ARCHIVE
        );
        assert!(matches!(
            read_mcpr(&directory, queued).await,
            Err(ApiError::ServiceUnavailable(_))
        ));
        let waiting = tokio::spawn({
            let directory = directory.clone();
            async move { read_mcpr(&directory, queued).await }
        });
        tokio::time::sleep(REBUILD_QUEUE_TIMEOUT / 2).await;
        assert!(!waiting.is_finished());
        drop(busy);
        assert_eq!(mcpr_bytes(waiting.await.unwrap()).await, mcpr);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[tokio::test]
    async fn a_watchable_recording_shows_its_players_tags() {
        let Some(api) = api().await else {
            return;
        };
        let recordings = ReplayRecordingRepository::new(api.state.db.pool());
        let (public, private) = (Uuid::new_v4(), Uuid::new_v4());
        let (named, hidden, untagged) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let players = [named, hidden, untagged].map(|player| player.simple().to_string());
        recordings.enqueue(public, TAGGER, true).await.unwrap();
        recordings.enqueue(private, TAGGER, false).await.unwrap();
        recordings.set_players(public, &players).await.unwrap();
        let blacklist = BlacklistRepository::new(api.state.db.pool());
        for (player, hide_author) in [(&players[0], false), (&players[1], true)] {
            blacklist
                .add_event(
                    player,
                    "sniper",
                    "queue sniped twice",
                    hide_author,
                    None,
                    None,
                    Some(TAGGER),
                    &[],
                )
                .await
                .unwrap();
        }

        assert_eq!(api.site_tags(private).await.0, 401);
        let (status, tags) = api.site_tags(public).await;
        assert_eq!(status, 200);
        assert_eq!(tags.as_object().unwrap().len(), 2);
        assert_eq!(tags[&players[0]][0]["tag_type"], "sniper");
        assert_eq!(tags[&players[0]][0]["added_by"], TAGGER);
        assert_eq!(tags[&players[1]][0]["added_by"], Value::Null);

        sqlx::query("DELETE FROM player_events WHERE uuid = ANY($1)")
            .bind(&players[..2])
            .execute(api.state.db.pool())
            .await
            .unwrap();
    }
}
