use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use database::{
    RecorderAccount, RecorderProxy, RecorderRepository, RecorderState, ReplayRecording,
    ReplayRecordingRepository,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::audit;
use crate::auth::AdminActor;
use crate::error::AdminError;
use crate::permissions::Permission;
use crate::state::AppState;
use crate::{serde_id, serde_ts};

const ADD_ACTION: &str = "recorder_account_add";
const REMOVE_ACTION: &str = "recorder_account_remove";
const ENABLE_ACTION: &str = "recorder_account_enable";
const SIGN_IN_ACTION: &str = "recorder_account_sign_in";
const PROXY_ADD_ACTION: &str = "recorder_proxy_add";
const PROXY_REMOVE_ACTION: &str = "recorder_proxy_remove";
const RECORD_ACTION: &str = "replay_recording_request";
const RETRY_ACTION: &str = "replay_recording_retry";
const ACCESS_ACTION: &str = "replay_recording_access";
const RECORDINGS_SHOWN_AT_LEAST: i64 = 10;
const ONLINE_STATES: [RecorderState; 2] = [RecorderState::Ready, RecorderState::Busy];
const MAX_ADDRESS_CHARS: usize = 255;
const MAX_NOTE_CHARS: usize = 200;

#[derive(Serialize)]
struct AccountList {
    accounts: Vec<AccountView>,
    online: usize,
    total: usize,
}

#[derive(Serialize)]
struct AccountView {
    id: i64,
    #[serde(serialize_with = "serde_id::discord_id")]
    added_by: i64,
    minecraft_uuid: Option<Uuid>,
    minecraft_name: Option<String>,
    hypixel_rank: Option<String>,
    network_level: Option<f32>,
    enabled: bool,
    state: String,
    state_detail: String,
    #[serde(serialize_with = "serde_ts::micros")]
    state_since: DateTime<Utc>,
    sign_in: Option<SignInView>,
}

#[derive(Serialize)]
struct SignInView {
    code: String,
    url: String,
    #[serde(serialize_with = "serde_ts::micros")]
    expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct ProxyView {
    id: i64,
    address: String,
    enabled: bool,
    account_id: Option<i64>,
    note: String,
}

#[derive(Serialize)]
struct RecordingView {
    replay_id: Uuid,
    #[serde(serialize_with = "serde_id::discord_id")]
    requested_by: i64,
    public: bool,
    watch_url: String,
    state: String,
    state_detail: String,
    duration_ms: Option<i32>,
    recorded_ms: Vec<i32>,
    #[serde(serialize_with = "serde_ts::micros")]
    queued_at: DateTime<Utc>,
    #[serde(serialize_with = "serde_ts::micros_opt")]
    finished_at: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct NewRecordingBody {
    replay: String,
}

#[derive(Deserialize)]
struct RecordingAccessBody {
    public: Option<bool>,
    #[serde(default)]
    reset_link: bool,
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

#[derive(Deserialize)]
struct NewProxyBody {
    address: String,
    #[serde(default)]
    note: String,
}

impl From<RecorderAccount> for AccountView {
    fn from(account: RecorderAccount) -> Self {
        let awaiting = account.state == RecorderState::AwaitingApproval.as_str();
        let sign_in = match (
            account.sign_in_code,
            account.sign_in_url,
            account.sign_in_expires_at,
        ) {
            (Some(code), Some(url), Some(expires_at)) if awaiting => Some(SignInView {
                code,
                url,
                expires_at,
            }),
            _ => None,
        };
        AccountView {
            id: account.id,
            added_by: account.added_by,
            minecraft_uuid: account.minecraft_uuid,
            minecraft_name: account.minecraft_name,
            hypixel_rank: account.hypixel_rank,
            network_level: account.network_level,
            enabled: account.enabled,
            state: account.state,
            state_detail: account.state_detail,
            state_since: account.state_since,
            sign_in,
        }
    }
}

impl From<RecorderProxy> for ProxyView {
    fn from(proxy: RecorderProxy) -> Self {
        ProxyView {
            id: proxy.id,
            address: proxy.address,
            enabled: proxy.enabled,
            account_id: proxy.account_id,
            note: proxy.note,
        }
    }
}

impl From<ReplayRecording> for RecordingView {
    fn from(recording: ReplayRecording) -> Self {
        RecordingView {
            replay_id: recording.replay_id,
            requested_by: recording.requested_by,
            public: recording.public,
            watch_url: recording.watch_url(),
            state: recording.state,
            state_detail: recording.state_detail,
            duration_ms: recording.duration_ms,
            recorded_ms: recording.recorded_ms,
            queued_at: recording.queued_at,
            finished_at: recording.finished_at,
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/accounts", get(list_accounts).post(add_account))
        .route("/accounts/{id}", delete(remove_account))
        .route("/accounts/{id}/enabled", post(set_enabled))
        .route("/accounts/{id}/sign-in", post(request_sign_in))
        .route("/proxies", get(list_proxies).post(add_proxy))
        .route("/proxies/{id}", delete(remove_proxy))
        .route("/recordings", get(list_recordings).post(request_recording))
        .route("/recordings/{replay_id}/access", post(set_recording_access))
        .route("/recordings/{replay_id}/retry", post(retry_recording))
        .nest("/replays", super::replays::router())
}

async fn list_accounts(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
) -> Result<Json<AccountList>, AdminError> {
    let all = RecorderRepository::new(state.db.pool()).accounts().await?;
    let online = all
        .iter()
        .filter(|account| {
            ONLINE_STATES
                .iter()
                .any(|online| account.state == online.as_str())
        })
        .count();
    let total = all.len();
    let accounts = all
        .into_iter()
        .filter(|account| may_manage(&actor, account))
        .map(AccountView::from)
        .collect();
    Ok(Json(AccountList {
        accounts,
        online,
        total,
    }))
}

async fn add_account(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
) -> Result<Json<AccountView>, AdminError> {
    let repo = RecorderRepository::new(state.db.pool());
    let unfinished = repo
        .accounts_added_by(actor.discord_id)
        .await?
        .into_iter()
        .find(is_unfinished_sign_in);
    if let Some(account) = unfinished {
        return Ok(Json(account.into()));
    }
    let account = repo.request_account(actor.discord_id).await?;
    audit::log(
        &state,
        actor.discord_id,
        ADD_ACTION,
        &account.id.to_string(),
        json!({}),
    )
    .await;
    Ok(Json(account.into()))
}

async fn remove_account(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<i64>,
) -> Result<Json<()>, AdminError> {
    let account = managed_account(&state, &actor, id).await?;
    RecorderRepository::new(state.db.pool())
        .remove_account(id)
        .await?;
    let details = json!({ "minecraft_name": account.minecraft_name, "added_by": account.added_by.to_string() });
    audit::log(
        &state,
        actor.discord_id,
        REMOVE_ACTION,
        &id.to_string(),
        details,
    )
    .await;
    Ok(Json(()))
}

async fn set_enabled(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<i64>,
    Json(body): Json<EnabledBody>,
) -> Result<Json<()>, AdminError> {
    managed_account(&state, &actor, id).await?;
    RecorderRepository::new(state.db.pool())
        .set_enabled(id, body.enabled)
        .await?;
    let details = json!({ "enabled": body.enabled });
    audit::log(
        &state,
        actor.discord_id,
        ENABLE_ACTION,
        &id.to_string(),
        details,
    )
    .await;
    Ok(Json(()))
}

async fn request_sign_in(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<i64>,
) -> Result<Json<()>, AdminError> {
    managed_account(&state, &actor, id).await?;
    RecorderRepository::new(state.db.pool())
        .request_sign_in(id)
        .await?;
    audit::log(
        &state,
        actor.discord_id,
        SIGN_IN_ACTION,
        &id.to_string(),
        json!({}),
    )
    .await;
    Ok(Json(()))
}

async fn list_proxies(State(state): State<AppState>) -> Result<Json<Vec<ProxyView>>, AdminError> {
    let proxies = RecorderRepository::new(state.db.pool()).proxies().await?;
    Ok(Json(proxies.into_iter().map(ProxyView::from).collect()))
}

async fn add_proxy(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Json(body): Json<NewProxyBody>,
) -> Result<Json<ProxyView>, AdminError> {
    let address = body.address.trim();
    let note = body.note.trim();
    if !is_proxy_address(address) || note.chars().count() > MAX_NOTE_CHARS {
        return Err(AdminError::BadRequest(
            "A proxy is a host and a port, such as us-nyc-wg-socks5-301.relays.mullvad.net:1080."
                .to_owned(),
        ));
    }
    let proxy = RecorderRepository::new(state.db.pool())
        .add_proxy(address, None, note)
        .await?
        .ok_or_else(|| AdminError::Rejected(format!("{address} is already in the pool.")))?;
    audit::log(
        &state,
        actor.discord_id,
        PROXY_ADD_ACTION,
        address,
        json!({}),
    )
    .await;
    Ok(Json(proxy.into()))
}

async fn remove_proxy(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(id): Path<i64>,
) -> Result<Json<()>, AdminError> {
    let removed = RecorderRepository::new(state.db.pool())
        .remove_proxy(id)
        .await?;
    if !removed {
        return Err(AdminError::NotFound(format!("No recorder proxy {id}.")));
    }
    audit::log(
        &state,
        actor.discord_id,
        PROXY_REMOVE_ACTION,
        &id.to_string(),
        json!({}),
    )
    .await;
    Ok(Json(()))
}

async fn list_recordings(
    State(state): State<AppState>,
) -> Result<Json<Vec<RecordingView>>, AdminError> {
    let recordings = ReplayRecordingRepository::new(state.db.pool())
        .queue_and_latest(RECORDINGS_SHOWN_AT_LEAST)
        .await?;
    Ok(Json(
        recordings.into_iter().map(RecordingView::from).collect(),
    ))
}

async fn request_recording(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Json(body): Json<NewRecordingBody>,
) -> Result<Json<RecordingView>, AdminError> {
    let replay_id = blacklist::parse_replay(&body.replay)
        .and_then(|replay| Uuid::parse_str(&replay.id).ok())
        .ok_or_else(|| {
            AdminError::BadRequest("Paste a /replay command or a replay ID.".to_owned())
        })?;
    let repo = ReplayRecordingRepository::new(state.db.pool());
    if repo.enqueue(replay_id, actor.discord_id, false).await? {
        let target = replay_id.to_string();
        audit::log(&state, actor.discord_id, RECORD_ACTION, &target, json!({})).await;
    }
    let recording = repo
        .get(replay_id)
        .await?
        .ok_or_else(|| AdminError::Internal(format!("recording {replay_id} vanished")))?;
    Ok(Json(recording.into()))
}

async fn retry_recording(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(replay_id): Path<Uuid>,
) -> Result<Json<()>, AdminError> {
    let repo = ReplayRecordingRepository::new(state.db.pool());
    if !repo.retry_failed(replay_id).await? {
        return Err(AdminError::BadRequest(
            "Only a failed recording can be recorded again.".to_owned(),
        ));
    }
    let target = replay_id.to_string();
    audit::log(&state, actor.discord_id, RETRY_ACTION, &target, json!({})).await;
    Ok(Json(()))
}

/// Staff change any recording's access; whoever requested one may make it public.
async fn set_recording_access(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    Path(replay_id): Path<Uuid>,
    Json(body): Json<RecordingAccessBody>,
) -> Result<Json<RecordingView>, AdminError> {
    let repo = ReplayRecordingRepository::new(state.db.pool());
    let recording = repo
        .get(replay_id)
        .await?
        .filter(|recording| recording.requested_by == actor.discord_id || is_staff(&actor))
        .ok_or_else(|| no_recording(replay_id))?;
    if !is_staff(&actor) && !only_opens(&body) {
        return Err(AdminError::Forbidden(
            "Only staff can make a replay private or replace its link.".into(),
        ));
    }
    if let Some(public) = body.public {
        repo.set_public(replay_id, public).await?;
    }
    if body.reset_link {
        repo.reset_share_key(replay_id).await?;
    }
    let recording = repo.get(replay_id).await?.unwrap_or(recording);
    let change = json!({ "public": body.public, "reset_link": body.reset_link });
    let target = replay_id.to_string();
    audit::log(&state, actor.discord_id, ACCESS_ACTION, &target, change).await;
    Ok(Json(recording.into()))
}

fn no_recording(replay_id: Uuid) -> AdminError {
    AdminError::NotFound(format!("No recording of {replay_id}."))
}

fn is_staff(actor: &AdminActor) -> bool {
    actor.can(Permission::Staff)
}

/// The one change members may make to a replay they requested.
fn only_opens(change: &RecordingAccessBody) -> bool {
    change.public == Some(true) && !change.reset_link
}

async fn managed_account(
    state: &AppState,
    actor: &AdminActor,
    id: i64,
) -> Result<RecorderAccount, AdminError> {
    RecorderRepository::new(state.db.pool())
        .account(id)
        .await?
        .filter(|account| may_manage(actor, account))
        .ok_or_else(|| AdminError::NotFound(format!("No recorder account {id}.")))
}

fn may_manage(actor: &AdminActor, account: &RecorderAccount) -> bool {
    account.added_by == actor.discord_id || actor.can(Permission::Owner)
}

fn is_unfinished_sign_in(account: &RecorderAccount) -> bool {
    account.minecraft_uuid.is_none() && account.state != RecorderState::Stopped.as_str()
}

fn is_proxy_address(address: &str) -> bool {
    let well_formed = |(host, port): (&str, &str)| {
        !host.is_empty()
            && port.parse::<u16>().is_ok()
            && host
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || ".-".contains(character))
    };
    address.len() <= MAX_ADDRESS_CHARS && address.rsplit_once(':').is_some_and(well_formed)
}

#[cfg(test)]
mod tests {
    use database::AccessRank;

    use super::*;

    fn account(added_by: i64) -> RecorderAccount {
        RecorderAccount {
            id: 1,
            added_by,
            minecraft_uuid: None,
            minecraft_name: None,
            hypixel_rank: None,
            network_level: None,
            enabled: true,
            state: RecorderState::AwaitingApproval.as_str().to_owned(),
            state_detail: String::new(),
            state_since: Utc::now(),
            sign_in_code: Some("ABCD1234".to_owned()),
            sign_in_url: Some("https://www.microsoft.com/link".to_owned()),
            sign_in_expires_at: Some(Utc::now()),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn staff_manage_their_own_accounts_and_owners_manage_all() {
        let helper = AdminActor {
            discord_id: 7,
            rank: AccessRank::Helper,
        };
        let owner = AdminActor {
            discord_id: 8,
            rank: AccessRank::Owner,
        };
        assert!(may_manage(&helper, &account(7)));
        assert!(!may_manage(&helper, &account(9)));
        assert!(may_manage(&owner, &account(9)));
    }

    #[test]
    fn members_may_only_make_a_replay_public() {
        let change = |public, reset_link| RecordingAccessBody { public, reset_link };
        assert!(only_opens(&change(Some(true), false)));
        for refused in [
            change(Some(false), false),
            change(Some(true), true),
            change(None, true),
            change(None, false),
        ] {
            assert!(!only_opens(&refused));
        }
    }

    #[test]
    fn the_sign_in_code_shows_only_while_awaiting_approval() {
        assert!(AccountView::from(account(7)).sign_in.is_some());
        let mut stopped = account(7);
        stopped.state = RecorderState::Stopped.as_str().to_owned();
        assert!(AccountView::from(stopped).sign_in.is_none());
    }

    #[test]
    fn proxy_addresses_are_a_host_and_a_port() {
        assert!(is_proxy_address(
            "us-nyc-wg-socks5-301.relays.mullvad.net:1080"
        ));
        assert!(is_proxy_address("10.64.0.1:1080"));
        assert!(!is_proxy_address("relays.mullvad.net"));
        assert!(!is_proxy_address("user:pass@host:1080"));
        assert!(!is_proxy_address("host:99999"));
    }
}
