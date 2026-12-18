use std::collections::HashMap;

use axum::{
    Json, Router,
    body::Body,
    extract::{Query, State},
    http::{StatusCode, header},
    response::Response,
    routing::get,
};
use database::starfish::StarfishUser;
use serde::{Deserialize, Serialize};

use crate::{
    error::ApiError,
    routes::web,
    state::{AppState, StarfishConfig},
};

use super::{require_starfish, session_auth};

pub(super) const GITHUB_API_URL: &str = "https://api.github.com";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/download/info", get(get_release_info))
        .route("/download/releases", get(list_releases))
        .route("/download/latest", get(download_latest))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Windows,
    Linux,
    Macos,
}

impl Platform {
    fn binary_filenames(&self) -> &'static [&'static str] {
        match self {
            Self::Windows => &["starfish-windows.exe"],
            Self::Linux => &["starfish-linux"],
            Self::Macos => &["starfish-macos.zip", "starfish-macos"],
        }
    }

    fn matches_binary(&self, filename: &str) -> bool {
        self.binary_filenames().contains(&filename)
    }

    fn matches_signature(&self, binary_name: &str, filename: &str) -> bool {
        filename == format!("{binary_name}.sig")
    }
}

#[derive(Serialize)]
pub struct PlatformAsset {
    pub filename: String,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature_filename: Option<String>,
}

#[derive(Serialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub name: String,
    pub published_at: String,
    pub release_notes: Option<String>,
    pub prerelease: bool,
    pub platforms: HashMap<String, PlatformAsset>,
}

#[derive(Clone, Deserialize)]
pub(super) struct GitHubRelease {
    pub(super) tag_name: String,
    name: Option<String>,
    published_at: Option<String>,
    body: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Clone, Deserialize)]
struct GitHubAsset {
    name: String,
    size: u64,
    url: String,
}

async fn get_release_info(State(state): State<AppState>) -> Result<Json<ReleaseInfo>, ApiError> {
    let config = require_starfish(&state)?;
    let release = fetch_latest_release(&config).await?;
    Ok(Json(to_release_info(release)))
}

async fn list_releases(State(state): State<AppState>) -> Result<Json<Vec<ReleaseInfo>>, ApiError> {
    let config = require_starfish(&state)?;
    let releases = fetch_releases(&config)
        .await?
        .into_iter()
        .filter(is_public_release)
        .map(to_release_info)
        .collect();
    Ok(Json(releases))
}

fn to_release_info(release: GitHubRelease) -> ReleaseInfo {
    let mut platforms = HashMap::new();
    for (platform, key) in [
        (Platform::Windows, "windows"),
        (Platform::Linux, "linux"),
        (Platform::Macos, "macos"),
    ] {
        if let Some(asset) = release
            .assets
            .iter()
            .find(|a| platform.matches_binary(&a.name))
        {
            let signature_filename = release
                .assets
                .iter()
                .find(|a| platform.matches_signature(&asset.name, &a.name))
                .map(|a| a.name.clone());
            platforms.insert(
                key.to_string(),
                PlatformAsset {
                    filename: asset.name.clone(),
                    size: asset.size,
                    signature_filename,
                },
            );
        }
    }

    ReleaseInfo {
        version: release.tag_name,
        name: release.name.unwrap_or_default(),
        published_at: release.published_at.unwrap_or_default(),
        release_notes: release.body,
        prerelease: release.prerelease,
        platforms,
    }
}

fn is_public_release(release: &GitHubRelease) -> bool {
    !release.draft && has_all_platform_assets(release)
}

fn has_all_platform_assets(release: &GitHubRelease) -> bool {
    [Platform::Windows, Platform::Linux, Platform::Macos]
        .into_iter()
        .all(|platform| {
            let Some(binary) = release
                .assets
                .iter()
                .find(|a| platform.matches_binary(&a.name))
            else {
                return false;
            };
            release
                .assets
                .iter()
                .any(|a| platform.matches_signature(&binary.name, &a.name))
        })
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    pub token: Option<String>,
    pub platform: Option<Platform>,
    pub asset: Option<String>,
}

async fn download_latest(
    State(state): State<AppState>,
    Query(query): Query<DownloadQuery>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    let config = require_starfish(&state)?;
    authorize_download(&state, &headers, &query).await?;

    let platform = query.platform.unwrap_or(Platform::Windows);
    let release = fetch_latest_release(&config).await?;

    let requested_signature = query.asset.as_deref() == Some("signature");

    let asset = if requested_signature {
        let binary = release
            .assets
            .iter()
            .find(|a| platform.matches_binary(&a.name))
            .ok_or_else(|| ApiError::NotFound(format!("No {platform:?} asset in release")))?;
        release
            .assets
            .iter()
            .find(|a| platform.matches_signature(&binary.name, &a.name))
            .ok_or_else(|| ApiError::NotFound(format!("No {platform:?} signature in release")))?
    } else {
        release
            .assets
            .iter()
            .find(|a| platform.matches_binary(&a.name))
            .ok_or_else(|| ApiError::NotFound(format!("No {platform:?} asset in release")))?
    };

    let response = crate::http::streaming_client()
        .get(&asset.url)
        .bearer_auth(&config.github_token)
        .header("Accept", "application/octet-stream")
        .header("User-Agent", "coral-api")
        .send()
        .await
        .map_err(|e| ApiError::Upstream(format!("GitHub API error: {e}")))?;

    if !response.status().is_success() && response.status() != reqwest::StatusCode::FOUND {
        return Err(ApiError::Upstream(
            "Failed to fetch release from GitHub".into(),
        ));
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", asset.name),
        );
    if let Some(length) = response.content_length() {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    builder
        .body(Body::from_stream(response.bytes_stream()))
        .map_err(|e| ApiError::Internal(format!("Failed to build response: {e}")))
}

/// The desktop app authenticates with its starfish session headers, the Urchin sites with
/// their sign-in cookie, and older clients with a Discord OAuth bearer token. Every path
/// requires an active license.
async fn authorize_download(
    state: &AppState,
    headers: &axum::http::HeaderMap,
    query: &DownloadQuery,
) -> Result<(), ApiError> {
    if let Some((token, hwid, signature)) = starfish_session_headers(headers) {
        super::auth::validate_hwid(&hwid)?;
        let ip = crate::reqlog::client_ip(headers);
        session_auth::resolve_verified_session(state, ip, &token, &hwid, &signature).await?;
        return Ok(());
    }

    let repo = database::StarfishRepository::new(state.db.pool());

    if let Some(signed_in) = web::session::current_user(state, headers).await {
        return require_license(repo.get_user_by_discord_id(signed_in.discord_id).await?);
    }

    let discord_token = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .or(query.token.as_deref())
        .ok_or_else(|| ApiError::Unauthorized("Missing authorization".into()))?;

    require_license(super::resolve_discord_user(state, headers, discord_token).await?)
}

fn require_license(user: Option<StarfishUser>) -> Result<(), ApiError> {
    match user.as_ref().map(|u| u.license_status.as_str()) {
        Some("active") => Ok(()),
        Some(_) => Err(ApiError::Unauthorized("License required".into())),
        None => Err(ApiError::Unauthorized("User not registered".into())),
    }
}

fn starfish_session_headers(headers: &axum::http::HeaderMap) -> Option<(String, String, String)> {
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    };
    Some((
        get("X-Starfish-Session")?,
        get("X-Starfish-HWID")?,
        get("X-Starfish-Signature")?,
    ))
}

/// The latest public release's tag, or None when Starfish or GitHub can't answer.
pub(crate) async fn latest_version(state: &AppState) -> Option<String> {
    let config = require_starfish(state).ok()?;
    match fetch_latest_release(&config).await {
        Ok(release) => Some(release.tag_name),
        Err(error) => {
            tracing::warn!("could not read the latest Starfish release: {error:?}");
            None
        }
    }
}

pub(super) async fn fetch_latest_release(
    config: &StarfishConfig,
) -> Result<GitHubRelease, ApiError> {
    fetch_releases(config)
        .await?
        .into_iter()
        .find(is_public_release)
        .ok_or_else(|| ApiError::NotFound("No releases found".into()))
}

const RELEASES_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

type CachedReleases = Option<(std::time::Instant, Vec<GitHubRelease>)>;

static RELEASES: tokio::sync::Mutex<CachedReleases> = tokio::sync::Mutex::const_new(None);

async fn fetch_releases(config: &StarfishConfig) -> Result<Vec<GitHubRelease>, ApiError> {
    let mut cached = RELEASES.lock().await;
    if let Some((fetched_at, releases)) = cached.as_ref()
        && fetched_at.elapsed() < RELEASES_CACHE_TTL
    {
        return Ok(releases.clone());
    }
    let stale = cached.as_ref().map(|(_, releases)| releases.clone());
    let mut failed_at = RELEASES_FAILED_AT.lock().await;
    if failed_at.is_some_and(|at| at.elapsed() < RELEASES_RETRY_AFTER_FAILURE) {
        return stale.ok_or_else(|| ApiError::Upstream("GitHub releases are unavailable".into()));
    }
    match fetch_releases_uncached(config).await {
        Ok(releases) => {
            *failed_at = None;
            *cached = Some((std::time::Instant::now(), releases.clone()));
            Ok(releases)
        }
        Err(e) => {
            *failed_at = Some(std::time::Instant::now());
            stale.ok_or(e)
        }
    }
}

static RELEASES_FAILED_AT: tokio::sync::Mutex<Option<std::time::Instant>> =
    tokio::sync::Mutex::const_new(None);
const RELEASES_RETRY_AFTER_FAILURE: std::time::Duration = std::time::Duration::from_secs(15);

async fn fetch_releases_uncached(config: &StarfishConfig) -> Result<Vec<GitHubRelease>, ApiError> {
    let url = format!("{GITHUB_API_URL}/repos/{}/releases", config.github_repo);

    let response = crate::http::client()
        .get(&url)
        .bearer_auth(&config.github_token)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "coral-api")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| ApiError::Upstream(format!("GitHub API error: {e}")))?;

    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(ApiError::Upstream(format!(
            "GitHub API returned {status}: {body}"
        )));
    }

    let mut releases: Vec<GitHubRelease> = response
        .json()
        .await
        .map_err(|e| ApiError::Upstream(format!("Failed to parse GitHub response: {e}")))?;

    releases.sort_by_key(|r| std::cmp::Reverse(release_version(r)));
    Ok(releases)
}

fn release_version(release: &GitHubRelease) -> Option<semver::Version> {
    semver::Version::parse(release.tag_name.trim_start_matches('v')).ok()
}
