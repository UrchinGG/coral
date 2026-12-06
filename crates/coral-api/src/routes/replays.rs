use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use database::{ReplayRecording, ReplayRecordingRepository, permissions};

use crate::auth::{AuthenticatedMember, DeveloperKeyAuth, InternalAuth};
use crate::error::{ApiError, ErrorResponse};
use crate::state::AppState;

const RECORDINGS_DIRECTORY: &str = "RECORDINGS_DIR";
const DEFAULT_RECORDINGS_DIRECTORY: &str = "/recordings";
const RECORDING_EXTENSION: &str = "mcpr";
const RECORDING_CONTENT_TYPE: &str = "application/zip";
const READY: &str = "ready";
const CORAL_SERVICES: i64 = 0;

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
    if recording.state != READY {
        return Err(ApiError::NotFound(format!(
            "replay {replay_id} is {}, not recorded yet",
            recording.state
        )));
    }
    let file_name = format!("{replay_id}.{RECORDING_EXTENSION}");
    let archive = tokio::fs::read(recordings_directory().join(&file_name))
        .await
        .map_err(|error| {
            ApiError::Internal(format!("recording {file_name} is unreadable: {error}"))
        })?;
    let headers = [
        (header::CONTENT_TYPE, RECORDING_CONTENT_TYPE.to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file_name}\""),
        ),
    ];
    Ok((headers, Body::from(archive)).into_response())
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
    use coral_redis::web_session::{self, WebUser};
    use database::{BlacklistRepository, Database, MemberRepository};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    use super::*;

    const INTERNAL_KEY: &str = "replays-test-internal-key";
    const ARCHIVE: &[u8] = b"PK recorded packets";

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

        async fn site_tags(&self, cookie: &str, uuids: Value) -> (u16, Value) {
            let request = Request::builder()
                .method(Method::POST)
                .uri("/me/replays/tags")
                .header("Cookie", cookie)
                .header("Content-Type", "application/json")
                .body(Body::from(json!({ "uuids": uuids }).to_string()))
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

    #[tokio::test]
    async fn tags_are_shown_to_signed_in_viewers_without_their_authors() {
        let Some(api) = api().await else {
            return;
        };
        let viewer = WebUser {
            discord_id: 880_000_000_000_000_001,
            name: "Viewer".into(),
            username: "viewer".into(),
            avatar: String::new(),
        };
        let token = web_session::start(&api.state.redis, &viewer).await.unwrap();
        let cookie = format!("{}={token}", web_session::COOKIE);
        let tagged = Uuid::new_v4();
        let untagged = Uuid::new_v4();
        let blacklist = BlacklistRepository::new(api.state.db.pool());
        blacklist
            .add_event(
                &tagged.simple().to_string(),
                "sniper",
                "queue sniped twice",
                true,
                None,
                None,
                Some(viewer.discord_id),
                &[],
            )
            .await
            .unwrap();
        let asked = json!([
            tagged.hyphenated().to_string(),
            untagged.simple().to_string()
        ]);

        assert_eq!(api.site_tags("", asked.clone()).await.0, 401);
        let crowd = vec![untagged.simple().to_string(); 101];
        assert_eq!(api.site_tags(&cookie, json!(crowd)).await.0, 400);
        assert_eq!(api.site_tags(&cookie, json!(["steve"])).await.0, 400);

        let (status, players) = api.site_tags(&cookie, asked).await;
        assert_eq!(status, 200);
        let added_on = players[tagged.simple().to_string()][0]["added_on"].clone();
        assert!(added_on.is_i64());
        assert_eq!(
            players,
            json!({ tagged.simple().to_string(): [{
                "tag_type": "sniper",
                "name": "Sniper",
                "reason": "queue sniped twice",
                "added_on": added_on,
            }] })
        );

        sqlx::query("DELETE FROM player_events WHERE uuid = $1")
            .bind(tagged.simple().to_string())
            .execute(api.state.db.pool())
            .await
            .unwrap();
    }
}
