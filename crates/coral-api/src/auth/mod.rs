use axum::Json;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use tokio::sync::Semaphore;

use coral_redis::minecraft_session;
use database::{
    AccessRank, DeveloperKeyRepository, Member, MemberRepository, MinecraftBlockRepository,
    PluginRegistryRepository, StarfishRepository,
};
use reqlog::{Caller, Cause, KeyKind, Outcome, record_caller, record_cause, record_outcome};
use uuid::Uuid;

use crate::error::{ApiError, ErrorResponse, report_server_error};
use crate::routes::starfish::auth::validate_hwid;
use crate::routes::starfish::session_auth::resolve_verified_session;
use crate::routes::starfish::{is_owner, require_starfish};
use crate::state::AppState;
use crate::waste::{BLOCKED_MESSAGE, is_blocked, remembered_block};

pub const LOCKED_MESSAGE: &str = "Your key has been locked. If you believe this is a mistake, open a ticket in the Urchin Discord server: discord.gg/urchin";

const ELEVATED_CANONICAL_PATH: &str = "/v3/hypixel/player";
const ELEVATED_STRIPPED_PATH: &str = "/hypixel/player";
const ATTEST_MAX_SKEW_SECS: i64 = 120;
const ACTOR_HEADER: &str = "X-Coral-Actor";
const BEARER_PREFIX: &str = "Bearer ";
const WASTING_HYPIXEL_CALLS: Outcome = Outcome {
    status: StatusCode::FORBIDDEN.as_u16(),
    cause: Cause::Auth,
    reason: "wasting_hypixel_calls",
};

#[derive(Clone)]
pub struct AuthenticatedMember(pub Member);

#[derive(Clone)]
pub struct SessionAuth {
    pub discord_id: i64,
}

#[derive(Clone)]
pub struct MinecraftAuth {
    pub uuid: Uuid,
}

#[derive(Clone)]
pub struct InternalAuth;

#[derive(Clone)]
pub struct DeveloperKeyAuth {
    pub permissions: i64,
}

impl DeveloperKeyAuth {
    pub fn has(&self, perm: i64) -> bool {
        self.permissions & perm != 0
    }

    pub fn require(&self, perm: i64) -> Result<(), ApiError> {
        if self.has(perm) {
            Ok(())
        } else {
            Err(ApiError::Forbidden("insufficient permissions".into()))
        }
    }
}

enum AuthResult {
    Personal(Member),
    Developer(Member, i64),
}

pub enum KeyRefusal {
    Status(StatusCode),
    Wasting,
    Locked,
}

impl From<StatusCode> for KeyRefusal {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}

impl IntoResponse for KeyRefusal {
    fn into_response(self) -> Response {
        match self {
            Self::Status(status) => status.into_response(),
            Self::Wasting => forbidden(BLOCKED_MESSAGE),
            Self::Locked => forbidden(LOCKED_MESSAGE),
        }
    }
}

fn forbidden(message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(ErrorResponse {
            error: message.to_owned(),
        }),
    )
        .into_response()
}

pub async fn require_internal_or_developer(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, Response> {
    let attested = PluginAttestation::from_request(&request).is_some();
    match extract_api_key(&request) {
        Some(api_key) if !attested => {
            authorize_developer_or_internal(&state, &api_key, &mut request)
                .await
                .map_err(IntoResponse::into_response)?;
        }
        _ => {
            authorize_elevated_session(&state, &mut request)
                .await
                .map_err(IntoResponse::into_response)?;
        }
    }
    Ok(next.run(request).await)
}

async fn authorize_developer_or_internal(
    state: &AppState,
    api_key: &str,
    request: &mut Request,
) -> Result<(), KeyRefusal> {
    if is_internal_key(state, api_key) {
        grant_internal(request);
        return Ok(());
    }

    match authenticate_key(state, api_key, crate::reqlog::client_ip(request.headers())).await? {
        AuthResult::Personal(_) => Err(StatusCode::FORBIDDEN.into()),
        AuthResult::Developer(member, permissions) => {
            request.extensions_mut().insert(AuthenticatedMember(member));
            request
                .extensions_mut()
                .insert(DeveloperKeyAuth { permissions });
            Ok(())
        }
    }
}

async fn authorize_elevated_session(
    state: &AppState,
    request: &mut Request,
) -> Result<(), ApiError> {
    let triad = SessionTriad::from_request(request)
        .ok_or_else(|| ApiError::Unauthorized("missing credentials".into()))?;

    let (discord_id, member) = resolve_session_member(state, &triad).await?;
    let owner = is_owner(discord_id);

    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    if !owner && !elevated_endpoint_allowed(&method, &path) {
        return Err(ApiError::Unauthorized(
            "endpoint not available for session auth".into(),
        ));
    }

    if !owner {
        let config = require_starfish(state)?;
        let attestation = PluginAttestation::from_request(request)
            .ok_or_else(|| ApiError::Forbidden("attestation required".into()))?;

        verify_attestation(&config.hmac_secret, &method, &triad.token, &attestation)?;
        verify_official_plugin(state, &attestation.slug, &attestation.plugin_hash).await?;
    }

    request.extensions_mut().insert(AuthenticatedMember(member));
    request.extensions_mut().insert(SessionAuth { discord_id });
    Ok(())
}

pub async fn require_moderator(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, KeyRefusal> {
    let api_key = extract_api_key(&request).ok_or(StatusCode::UNAUTHORIZED)?;
    let client = crate::reqlog::client_ip(request.headers());
    let member = match authenticate_key(&state, &api_key, client).await? {
        AuthResult::Personal(member) => member,
        AuthResult::Developer(member, permissions) => {
            require_tag_permission(permissions)?;
            member
        }
    };
    if AccessRank::from_level(member.access_level) < AccessRank::Moderator {
        return Err(StatusCode::FORBIDDEN.into());
    }
    request.extensions_mut().insert(AuthenticatedMember(member));
    Ok(next.run(request).await)
}

pub async fn allow_key_or_starfish_session(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, Response> {
    if let Some(api_key) = extract_api_key(&request) {
        authorize_with_key(&state, &api_key, &mut request)
            .await
            .map_err(IntoResponse::into_response)?;
    } else if let Some(token) = bearer_token(&request) {
        authorize_with_minecraft(&state, &token, &mut request)
            .await
            .map_err(IntoResponse::into_response)?;
    } else {
        authorize_with_session(&state, &mut request)
            .await
            .map_err(IntoResponse::into_response)?;
    }
    if is_tag_write(request.method(), request.uri().path())
        && let Some(discord_id) = tagger_to_verify(&request).map_err(IntoResponse::into_response)?
    {
        require_home_guild_membership(&state, discord_id)
            .await
            .map_err(IntoResponse::into_response)?;
    }
    Ok(next.run(request).await)
}

fn tagger_to_verify(request: &Request) -> Result<Option<i64>, ApiError> {
    let extensions = request.extensions();
    if extensions.get::<InternalAuth>().is_some() || extensions.get::<DeveloperKeyAuth>().is_some()
    {
        return Ok(None);
    }
    extensions
        .get::<AuthenticatedMember>()
        .filter(|AuthenticatedMember(member)| member.uuid.is_some())
        .map(|AuthenticatedMember(member)| Some(member.discord_id))
        .ok_or_else(|| ApiError::Forbidden("link your Minecraft account to Urchin to tag".into()))
}

async fn authorize_with_key(
    state: &AppState,
    api_key: &str,
    request: &mut Request,
) -> Result<(), KeyRefusal> {
    if is_internal_key(state, api_key) {
        grant_internal(request);
        return Ok(());
    }

    match authenticate_key(state, api_key, crate::reqlog::client_ip(request.headers())).await? {
        AuthResult::Personal(member) => {
            request.extensions_mut().insert(AuthenticatedMember(member));
        }
        AuthResult::Developer(member, permissions) => {
            if is_tag_write(request.method(), request.uri().path()) {
                require_tag_permission(permissions)?;
            }
            request.extensions_mut().insert(AuthenticatedMember(member));
            request
                .extensions_mut()
                .insert(DeveloperKeyAuth { permissions });
        }
    }
    Ok(())
}

fn require_tag_permission(permissions: i64) -> Result<(), StatusCode> {
    if permissions & database::permissions::TAGS == 0 {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

async fn authorize_with_session(state: &AppState, request: &mut Request) -> Result<(), ApiError> {
    let triad = SessionTriad::from_request(request)
        .ok_or_else(|| ApiError::Unauthorized("missing credentials".into()))?;

    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    if !session_endpoint_allowed(&method, &path) {
        return Err(ApiError::Unauthorized(
            "endpoint not available for session auth".into(),
        ));
    }

    let (discord_id, member) = resolve_session_member(state, &triad).await?;
    request.extensions_mut().insert(AuthenticatedMember(member));
    request.extensions_mut().insert(SessionAuth { discord_id });
    Ok(())
}

async fn authorize_with_minecraft(
    state: &AppState,
    token: &str,
    request: &mut Request,
) -> Result<(), ApiError> {
    let user = minecraft_session::user(&state.redis, token)
        .await
        .ok_or_else(|| ApiError::Unauthorized("invalid_session".into()))?;

    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    if !minecraft_endpoint_allowed(&method, &path) {
        return Err(ApiError::Unauthorized(
            "endpoint not available for minecraft auth".into(),
        ));
    }

    let (member, block) = tokio::try_join!(
        async {
            MemberRepository::new(state.db.pool())
                .get_sole_owner(&user.uuid.simple().to_string())
                .await
        },
        async {
            MinecraftBlockRepository::new(state.db.pool())
                .get(user.uuid)
                .await
        },
    )?;
    record_caller(Caller::minecraft(member.as_ref().map(|m| m.id), user.uuid));
    let (bucket, limit) = match &member {
        Some(member) => (personal_bucket(member.discord_id), PERSONAL_RATE_LIMIT),
        None => (
            format!("mc:{}", user.uuid.simple()),
            UNLINKED_MINECRAFT_RATE_LIMIT,
        ),
    };
    caller_rate_limit(state, &bucket, limit).await?;

    if block.is_some() {
        return Err(ApiError::Forbidden("minecraft account blocked".into()));
    }

    if member.as_ref().is_some_and(|m| m.key_locked) {
        return Err(ApiError::Forbidden("account locked".into()));
    }

    if let Some(member) = member {
        request.extensions_mut().insert(AuthenticatedMember(member));
    }
    request
        .extensions_mut()
        .insert(MinecraftAuth { uuid: user.uuid });
    Ok(())
}

const MEMBERSHIP_CHECKS_PER_WINDOW: i64 = 120;

async fn require_home_guild_membership(state: &AppState, discord_id: i64) -> Result<(), ApiError> {
    let guild_id = state
        .home_guild_id
        .ok_or_else(|| ApiError::ServiceUnavailable("home guild not configured".into()))?;
    crate::routes::starfish::rate_limit(
        state,
        &format!("tag:membership:{discord_id}"),
        MEMBERSHIP_CHECKS_PER_WINDOW,
    )
    .await?;
    match state
        .discord
        .is_guild_member(guild_id, discord_id as u64)
        .await
    {
        Some(true) => Ok(()),
        Some(false) => Err(ApiError::Forbidden(
            "must be in the Urchin server to tag".into(),
        )),
        None => Err(ApiError::ServiceUnavailable(
            "could not verify server membership".into(),
        )),
    }
}

async fn resolve_session_member(
    state: &AppState,
    triad: &SessionTriad,
) -> Result<(i64, Member), ApiError> {
    require_starfish(state)?;
    validate_hwid(&triad.hwid)?;

    let verified =
        resolve_verified_session(state, triad.ip, &triad.token, &triad.hwid, &triad.signature)
            .await?;
    let discord_id = verified.user.discord_id;

    let members = MemberRepository::new(state.db.pool());
    let existing = members.get_by_discord_id(discord_id).await?;
    record_caller(Caller::session(
        existing.as_ref().map(|member| member.id),
        discord_id,
    ));
    caller_rate_limit(state, &personal_bucket(discord_id), PERSONAL_RATE_LIMIT).await?;

    let member = match existing {
        Some(member) => member,
        None => members.create(discord_id).await?,
    };
    record_caller(Caller::session(Some(member.id), discord_id));

    if member.key_locked {
        return Err(ApiError::Forbidden("account locked".into()));
    }
    Ok((discord_id, member))
}

fn elevated_endpoint_allowed(method: &Method, path: &str) -> bool {
    method == Method::GET && path == ELEVATED_STRIPPED_PATH
}

fn verify_attestation(
    secret: &[u8; 32],
    method: &Method,
    session_token: &str,
    attestation: &PluginAttestation,
) -> Result<(), ApiError> {
    if Utc::now().timestamp().abs_diff(attestation.timestamp) > ATTEST_MAX_SKEW_SECS.unsigned_abs()
    {
        return Err(ApiError::Unauthorized("attestation expired".into()));
    }

    let payload = canonical_attestation_payload(
        method.as_str(),
        ELEVATED_CANONICAL_PATH,
        session_token,
        attestation.timestamp,
        &attestation.slug,
        &attestation.plugin_hash,
    );
    if starfish_crypto::verify_attestation_mac(
        secret,
        session_token,
        &payload,
        &attestation.signature,
    ) {
        Ok(())
    } else {
        Err(ApiError::Unauthorized(
            "attestation verification failed".into(),
        ))
    }
}

async fn verify_official_plugin(
    state: &AppState,
    slug: &str,
    plugin_hash: &str,
) -> Result<(), ApiError> {
    let plugins = PluginRegistryRepository::new(state.db.pool());
    let plugin = plugins
        .get_plugin_by_slug(slug)
        .await?
        .ok_or_else(|| ApiError::Forbidden("unknown plugin".into()))?;
    if !plugin.official {
        return Err(ApiError::Forbidden("plugin is not official".into()));
    }
    let release = plugins
        .get_latest_release(plugin.id)
        .await?
        .ok_or_else(|| ApiError::Forbidden("plugin has no release".into()))?;
    let content_sha256 = release
        .content_sha256
        .ok_or_else(|| ApiError::Forbidden("plugin has no content hash".into()))?;
    if hex::encode(&content_sha256) != plugin_hash {
        return Err(ApiError::Forbidden("plugin hash mismatch".into()));
    }
    Ok(())
}

fn canonical_attestation_payload(
    method: &str,
    path: &str,
    session_token: &str,
    timestamp: i64,
    slug: &str,
    plugin_hash: &str,
) -> Vec<u8> {
    format!("{method}\n{path}\n{session_token}\n{timestamp}\n{slug}\n{plugin_hash}").into_bytes()
}

struct PluginAttestation {
    slug: String,
    plugin_hash: String,
    timestamp: i64,
    signature: Vec<u8>,
}

impl PluginAttestation {
    fn from_request(request: &Request) -> Option<Self> {
        Some(Self {
            slug: session_header(request, "X-Starfish-Plugin")?,
            plugin_hash: session_header(request, "X-Starfish-Plugin-Hash")?,
            timestamp: session_header(request, "X-Starfish-Timestamp")?
                .parse()
                .ok()?,
            signature: hex::decode(session_header(request, "X-Starfish-Attest")?).ok()?,
        })
    }
}

pub(crate) async fn caller_rate_limit(
    state: &AppState,
    key: &str,
    limit: i64,
) -> Result<(), ApiError> {
    match state.rate_limiter.check_and_record(key, limit).await {
        Ok(result) if crate::rate_limit_headers::admit(result) => Ok(()),
        Ok(_) => Err(ApiError::RateLimited),
        Err(_) => Ok(()),
    }
}

fn session_endpoint_allowed(method: &Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("GET", "/player/tags")
            | ("POST", "/players")
            | ("GET", "/player/sessions/monthly")
            | ("GET", "/player/sessions/custom")
            | ("GET", "/player/winstreaks")
            | ("GET", "/access")
    ) || is_tag_write(method, path)
}

fn minecraft_endpoint_allowed(method: &Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("GET", "/player/tags") | ("POST", "/players") | ("GET", "/access")
    ) || is_tag_write(method, path)
}

fn is_tag_write(method: &Method, path: &str) -> bool {
    path == "/tags" && matches!(method.as_str(), "POST" | "PATCH" | "DELETE")
}

struct SessionTriad {
    token: String,
    hwid: String,
    signature: String,
    ip: Option<std::net::IpAddr>,
}

impl SessionTriad {
    fn from_request(request: &Request) -> Option<Self> {
        Some(Self {
            token: session_header(request, "X-Starfish-Session")?,
            hwid: session_header(request, "X-Starfish-HWID")?,
            signature: session_header(request, "X-Starfish-Signature")?,
            ip: crate::reqlog::client_ip(request.headers()),
        })
    }
}

fn bearer_token(request: &Request) -> Option<String> {
    request
        .headers()
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix(BEARER_PREFIX)
        .map(String::from)
}

fn session_header(request: &Request, name: &str) -> Option<String> {
    request.headers().get(name)?.to_str().ok().map(String::from)
}

const MAX_API_KEY_LEN: usize = 128;
const INVALID_KEY_PREFIX: &str = "auth:invalid:";
const INVALID_KEY_WINDOW_SECS: i64 = 300;
const INVALID_KEYS_PER_WINDOW: i64 = 60;

fn is_plausible_api_key(api_key: &str) -> bool {
    (1..=MAX_API_KEY_LEN).contains(&api_key.len()) && api_key.bytes().all(|b| b.is_ascii_graphic())
}

fn invalid_key_bucket(client: Option<std::net::IpAddr>) -> String {
    let client = crate::reqlog::limit_key(client);
    format!("{INVALID_KEY_PREFIX}{client}")
}

pub(crate) async fn too_many_invalid_keys(
    state: &AppState,
    client: Option<std::net::IpAddr>,
) -> bool {
    use redis::AsyncCommands;
    state
        .redis
        .connection()
        .get::<_, Option<i64>>(invalid_key_bucket(client))
        .await
        .ok()
        .flatten()
        .is_some_and(|count| count >= INVALID_KEYS_PER_WINDOW)
}

async fn refuse_invalid_key(state: &AppState, client: Option<std::net::IpAddr>) -> KeyRefusal {
    record_caller(Caller::anonymous(KeyKind::Invalid));
    count_invalid_key(state, client).await;
    StatusCode::UNAUTHORIZED.into()
}

pub(crate) async fn count_invalid_key(state: &AppState, client: Option<std::net::IpAddr>) {
    use redis::AsyncCommands;
    let bucket = invalid_key_bucket(client);
    let mut redis = state.redis.connection();
    if let Ok(1) = redis.incr::<_, _, i64>(&bucket, 1).await {
        let _: Result<(), _> = redis.expire(&bucket, INVALID_KEY_WINDOW_SECS).await;
    }
}

async fn authenticate_key(
    state: &AppState,
    api_key: &str,
    client: Option<std::net::IpAddr>,
) -> Result<AuthResult, KeyRefusal> {
    if too_many_invalid_keys(state, client).await {
        record_caller(Caller::anonymous(KeyKind::Invalid));
        record_cause(Cause::CallerLimit);
        return Err(StatusCode::TOO_MANY_REQUESTS.into());
    }
    if !is_plausible_api_key(api_key) {
        return Err(refuse_invalid_key(state, client).await);
    }
    if let Some(member) = remembered_block(state, api_key).await {
        record_caller(Caller::member(KeyKind::Personal, member));
        record_outcome(WASTING_HYPIXEL_CALLS);
        return Err(KeyRefusal::Wasting);
    }
    if let Some(member) = MemberRepository::new(state.db.pool())
        .get_by_api_key(api_key)
        .await
        .map_err(|e| internal_failure("member key lookup failed", e))?
    {
        record_caller(Caller::member(KeyKind::Personal, member.id));
        if member.key_locked {
            return Err(KeyRefusal::Locked);
        }
        refuse_wasteful_key(state, api_key, member.id).await?;
        check_rate_limit(
            state,
            &personal_bucket(member.discord_id),
            PERSONAL_RATE_LIMIT,
        )
        .await?;
        let (pool, api_key) = (state.db.pool().clone(), api_key.to_owned());
        count_request(async move {
            if let Err(e) = MemberRepository::new(&pool)
                .increment_request_count(&api_key)
                .await
            {
                tracing::warn!("Failed to increment request count for member key: {e}");
            }
        })
        .await;
        return Ok(AuthResult::Personal(member));
    }

    if let Some(dev_key) = DeveloperKeyRepository::new(state.db.pool())
        .get_by_api_key(api_key)
        .await
        .map_err(|e| internal_failure("developer key lookup failed", e))?
    {
        record_caller(Caller::member(KeyKind::Developer, dev_key.member_id));
        if dev_key.locked {
            return Err(KeyRefusal::Locked);
        }
        let member = MemberRepository::new(state.db.pool())
            .get_by_id(dev_key.member_id)
            .await
            .map_err(|e| internal_failure("developer key member lookup failed", e))?
            .ok_or_else(|| {
                internal_failure("developer key member lookup failed", "member row missing")
            })?;
        check_rate_limit(state, api_key, dev_key.rate_limit as i64).await?;
        let (pool, api_key) = (state.db.pool().clone(), api_key.to_owned());
        count_request(async move {
            if let Err(e) = DeveloperKeyRepository::new(&pool)
                .increment_request_count(&api_key)
                .await
            {
                tracing::warn!("Failed to increment request count for developer key: {e}");
            }
        })
        .await;
        return Ok(AuthResult::Developer(member, dev_key.permissions));
    }

    Err(refuse_invalid_key(state, client).await)
}

const BACKGROUND_COUNT_UPDATES: usize = 16;

static COUNT_UPDATES: Semaphore = Semaphore::const_new(BACKGROUND_COUNT_UPDATES);

/// Runs a request-count UPDATE in the background while few are in flight, and waits on it
/// once they back up, so a slow database slows callers down instead of piling up UPDATEs.
async fn count_request(update: impl Future<Output = ()> + Send + 'static) {
    match COUNT_UPDATES.try_acquire() {
        Ok(permit) => {
            tokio::spawn(async move {
                let _permit = permit;
                update.await;
            });
        }
        Err(_) => update.await,
    }
}

async fn refuse_wasteful_key(
    state: &AppState,
    api_key: &str,
    member: i64,
) -> Result<(), KeyRefusal> {
    if !is_blocked(state, api_key, member).await {
        return Ok(());
    }
    record_outcome(WASTING_HYPIXEL_CALLS);
    Err(KeyRefusal::Wasting)
}

async fn check_rate_limit(state: &AppState, api_key: &str, limit: i64) -> Result<(), StatusCode> {
    match state.rate_limiter.check_and_record(api_key, limit).await {
        Ok(result) if crate::rate_limit_headers::admit(result) => Ok(()),
        Ok(_) => {
            record_cause(Cause::CallerLimit);
            Err(StatusCode::TOO_MANY_REQUESTS)
        }
        Err(e) => Err(internal_failure("rate limit check failed", e)),
    }
}

fn internal_failure(context: &str, error: impl std::fmt::Display) -> StatusCode {
    report_server_error(&format!("{context}: {error}"));
    StatusCode::INTERNAL_SERVER_ERROR
}

pub use coral_redis::{
    KEY_DISTINCT_UUID_BUDGET, PERSONAL_RATE_LIMIT, SESSION_UUID_BUDGET,
    UNLINKED_MINECRAFT_RATE_LIMIT, personal_bucket,
};

fn is_internal_key(state: &AppState, api_key: &str) -> bool {
    state
        .internal_api_key
        .as_ref()
        .is_some_and(|k| k == api_key)
}

fn grant_internal(request: &mut Request) {
    let actor = request
        .headers()
        .get(ACTOR_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse().ok());
    record_caller(Caller::internal(actor));
    request.extensions_mut().insert(InternalAuth);
}

fn extract_api_key(request: &Request) -> Option<String> {
    if let Some(header) = request.headers().get("X-API-Key") {
        return header.to_str().ok().map(String::from);
    }
    request.uri().query().and_then(|q| {
        form_urlencoded::parse(q.as_bytes())
            .find(|(k, _)| k == "key")
            .map(|(_, v)| v.into_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SECRET: [u8; 32] = [9u8; 32];

    #[test]
    fn session_allowlist_matches_urchin_routes() {
        assert!(session_endpoint_allowed(&Method::GET, "/player/tags"));
        assert!(session_endpoint_allowed(&Method::POST, "/players"));
        assert!(session_endpoint_allowed(
            &Method::GET,
            "/player/sessions/monthly"
        ));
        assert!(session_endpoint_allowed(
            &Method::GET,
            "/player/sessions/custom"
        ));
        assert!(session_endpoint_allowed(&Method::GET, "/player/winstreaks"));
        assert!(session_endpoint_allowed(&Method::POST, "/tags"));
        assert!(session_endpoint_allowed(&Method::PATCH, "/tags"));
        assert!(session_endpoint_allowed(&Method::DELETE, "/tags"));
    }

    #[test]
    fn session_allowlist_rejects_other_routes() {
        assert!(!session_endpoint_allowed(
            &Method::GET,
            "/player/sessions/daily"
        ));
        assert!(!session_endpoint_allowed(
            &Method::GET,
            "/player/sessions/yearly"
        ));
        assert!(!session_endpoint_allowed(&Method::GET, "/guild"));
        assert!(!session_endpoint_allowed(&Method::GET, "/hypixel/player"));
        assert!(!session_endpoint_allowed(&Method::GET, "/tags"));
        assert!(!session_endpoint_allowed(&Method::POST, "/player/lock"));
    }

    #[test]
    fn minecraft_auth_reaches_only_tag_routes() {
        assert!(minecraft_endpoint_allowed(&Method::GET, "/player/tags"));
        assert!(minecraft_endpoint_allowed(&Method::POST, "/players"));
        assert!(minecraft_endpoint_allowed(&Method::POST, "/tags"));
        assert!(minecraft_endpoint_allowed(&Method::PATCH, "/tags"));
        assert!(minecraft_endpoint_allowed(&Method::DELETE, "/tags"));

        assert!(!minecraft_endpoint_allowed(
            &Method::GET,
            "/player/sessions/monthly"
        ));
        assert!(!minecraft_endpoint_allowed(
            &Method::GET,
            "/player/winstreaks"
        ));
        assert!(!minecraft_endpoint_allowed(&Method::GET, "/hypixel/player"));
        assert!(!minecraft_endpoint_allowed(&Method::GET, "/tags"));
    }

    #[test]
    fn bearer_token_requires_the_bearer_scheme() {
        let request = |value: &str| {
            Request::builder()
                .header(axum::http::header::AUTHORIZATION, value)
                .body(axum::body::Body::empty())
                .unwrap()
        };
        assert_eq!(bearer_token(&request("Bearer abc")).as_deref(), Some("abc"));
        assert_eq!(bearer_token(&request("Basic abc")), None);
        assert_eq!(bearer_token(&Request::new(axum::body::Body::empty())), None);
    }

    #[test]
    fn tag_write_detection() {
        assert!(is_tag_write(&Method::POST, "/tags"));
        assert!(is_tag_write(&Method::PATCH, "/tags"));
        assert!(is_tag_write(&Method::DELETE, "/tags"));
        assert!(!is_tag_write(&Method::GET, "/tags"));
        assert!(!is_tag_write(&Method::POST, "/players"));
    }

    #[test]
    fn elevated_endpoint_is_hypixel_proxy_only() {
        assert!(elevated_endpoint_allowed(&Method::GET, "/hypixel/player"));
        assert!(!elevated_endpoint_allowed(&Method::POST, "/hypixel/player"));
        assert!(!elevated_endpoint_allowed(&Method::GET, "/hypixel/guild"));
        assert!(!elevated_endpoint_allowed(&Method::GET, "/player/tags"));
    }

    fn signed_attestation(
        session_token: &str,
        timestamp: i64,
        slug: &str,
        plugin_hash: &str,
    ) -> PluginAttestation {
        let payload = canonical_attestation_payload(
            "GET",
            ELEVATED_CANONICAL_PATH,
            session_token,
            timestamp,
            slug,
            plugin_hash,
        );
        let session_key = starfish_crypto::derive_attestation_key(&TEST_SECRET, session_token);
        let signature = starfish_crypto::sign_attestation_mac(&session_key, &payload).to_vec();
        PluginAttestation {
            slug: slug.into(),
            plugin_hash: plugin_hash.into(),
            timestamp,
            signature,
        }
    }

    #[test]
    fn attestation_roundtrip_verifies() {
        let now = Utc::now().timestamp();
        let attestation = signed_attestation("session-abc", now, "bw", "deadbeef");
        assert!(
            verify_attestation(&TEST_SECRET, &Method::GET, "session-abc", &attestation).is_ok()
        );
    }

    #[test]
    fn attestation_rejects_tampered_fields() {
        let now = Utc::now().timestamp();
        let mut attestation = signed_attestation("session-abc", now, "bw", "deadbeef");
        attestation.slug = "urchin".into();
        assert!(
            verify_attestation(&TEST_SECRET, &Method::GET, "session-abc", &attestation).is_err()
        );

        let attestation = signed_attestation("session-abc", now, "bw", "deadbeef");
        assert!(
            verify_attestation(
                &TEST_SECRET,
                &Method::GET,
                "different-session",
                &attestation
            )
            .is_err()
        );
    }

    #[test]
    fn attestation_rejects_stale_timestamp() {
        let stale = Utc::now().timestamp() - ATTEST_MAX_SKEW_SECS - 5;
        let attestation = signed_attestation("session-abc", stale, "bw", "deadbeef");
        assert!(
            verify_attestation(&TEST_SECRET, &Method::GET, "session-abc", &attestation).is_err()
        );
    }
}
