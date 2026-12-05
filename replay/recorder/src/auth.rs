use std::time::{Duration, Instant};

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use sha1::{Digest, Sha1};
use ureq::http::Response;
use ureq::{Agent, Body};

use crate::{Error, Proxy};

const CLIENT_ID: &str = "00000000441cc96b";
const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const APPROVAL_PENDING: &str = "authorization_pending";
const DEVICE_CODE_URL: &str = "https://login.live.com/oauth20_connect.srf";
const TOKEN_URL: &str = "https://login.live.com/oauth20_token.srf";
const XBOX_USER_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MINECRAFT_LOGIN_URL: &str =
    "https://api.minecraftservices.com/authentication/login_with_xbox";
const PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";
const JOIN_URL: &str = "https://sessionserver.mojang.com/session/minecraft/join";
const MICROSOFT: &str = "Microsoft";
const XBOX_LIVE: &str = "Xbox Live";
const MINECRAFT: &str = "Minecraft";
const SESSION_SERVER: &str = "the Mojang session server";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DETAIL_CHARS: usize = 300;
const SIGN_BIT: u8 = 0x80;

#[derive(Clone)]
pub struct Http {
    agent: Agent,
}

#[derive(Debug, Deserialize)]
pub struct DeviceCode {
    pub user_code: String,
    pub verification_uri: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}

pub struct Identity {
    pub name: String,
    pub uuid: String,
    pub access_token: String,
}

pub struct Session {
    pub identity: Identity,
    pub refresh_token: String,
}

#[derive(Deserialize)]
struct Grant {
    refresh_token: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Deserialize)]
struct MicrosoftToken {
    access_token: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct XboxToken {
    #[serde(rename = "Token")]
    token: String,
    #[serde(rename = "DisplayClaims")]
    display_claims: DisplayClaims,
}

#[derive(Deserialize)]
struct DisplayClaims {
    xui: Vec<UserHash>,
}

#[derive(Deserialize)]
struct UserHash {
    uhs: String,
}

#[derive(Deserialize)]
struct MinecraftToken {
    access_token: String,
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    name: String,
}

impl DeviceCode {
    pub fn lifetime(&self) -> Duration {
        Duration::from_secs(self.expires_in)
    }
}

impl Http {
    pub fn new(proxy: Option<&Proxy>) -> Result<Self, Error> {
        let proxy = proxy
            .map(|proxy| ureq::Proxy::new(&proxy.url()))
            .transpose()?;
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .proxy(proxy)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build();
        Ok(Http {
            agent: config.into(),
        })
    }

    async fn blocking<T: Send + 'static>(
        &self,
        call: impl FnOnce(&Agent) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let agent = self.agent.clone();
        tokio::task::spawn_blocking(move || call(&agent)).await?
    }
}

pub async fn request_device_code(http: &Http) -> Result<DeviceCode, Error> {
    http.blocking(|agent| {
        let form = [
            ("scope", SCOPE),
            ("client_id", CLIENT_ID),
            ("response_type", "device_code"),
        ];
        parse(MICROSOFT, agent.post(DEVICE_CODE_URL).send_form(form)?)
    })
    .await
}

pub async fn await_approval(http: &Http, code: &DeviceCode) -> Result<String, Error> {
    let deadline = Instant::now() + Duration::from_secs(code.expires_in);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(code.interval)).await;
        let device_code = code.device_code.clone();
        let grant = http
            .blocking(move |agent| poll_grant(agent, &device_code))
            .await?;
        match grant {
            Grant {
                refresh_token: Some(refresh_token),
                ..
            } => return Ok(refresh_token),
            Grant {
                error: Some(error),
                error_description,
                ..
            } if error != APPROVAL_PENDING => {
                return Err(Error::SignIn {
                    service: MICROSOFT,
                    status: 400,
                    detail: error_description.unwrap_or(error),
                });
            }
            _ => {}
        }
    }
    Err(Error::SignInExpired)
}

pub async fn sign_in(http: &Http, refresh_token: &str) -> Result<Session, Error> {
    let refresh_token = refresh_token.to_owned();
    http.blocking(move |agent| {
        let microsoft = refresh_microsoft(agent, &refresh_token)?;
        let user = xbox_user_token(agent, &microsoft.access_token)?;
        let user_hash = user
            .display_claims
            .xui
            .first()
            .map(|claim| claim.uhs.as_str())
            .ok_or(Error::Malformed("Xbox Live token"))?;
        let xsts = xsts_token(agent, &user.token)?;
        let minecraft = minecraft_token(agent, user_hash, &xsts.token)?;
        let profile = profile(agent, &minecraft.access_token)?;
        Ok(Session {
            identity: Identity {
                name: profile.name,
                uuid: profile.id,
                access_token: minecraft.access_token,
            },
            refresh_token: microsoft.refresh_token,
        })
    })
    .await
}

pub(crate) async fn join_server(
    http: &Http,
    identity: &Identity,
    server_hash: String,
) -> Result<(), Error> {
    let body = json!({
        "accessToken": identity.access_token,
        "selectedProfile": identity.uuid,
        "serverId": server_hash,
    });
    http.blocking(move |agent| {
        accepted(SESSION_SERVER, agent.post(JOIN_URL).send_json(body)?).map(drop)
    })
    .await
}

pub(crate) fn server_hash(server_id: &str, secret: &[u8], public_key: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(server_id.as_bytes());
    hasher.update(secret);
    hasher.update(public_key);
    let mut digest: [u8; 20] = hasher.finalize().into();
    let negative = digest[0] & SIGN_BIT != 0;
    if negative {
        negate(&mut digest);
    }
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let sign = if negative { "-" } else { "" };
    format!("{sign}{}", hex.trim_start_matches('0'))
}

fn poll_grant(agent: &Agent, device_code: &str) -> Result<Grant, Error> {
    let form = [
        ("client_id", CLIENT_ID),
        ("device_code", device_code),
        ("grant_type", DEVICE_GRANT),
    ];
    let mut response = agent.post(TOKEN_URL).send_form(form)?;
    Ok(response.body_mut().read_json()?)
}

fn refresh_microsoft(agent: &Agent, refresh_token: &str) -> Result<MicrosoftToken, Error> {
    let form = [
        ("scope", SCOPE),
        ("client_id", CLIENT_ID),
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
    ];
    parse(MICROSOFT, agent.post(TOKEN_URL).send_form(form)?)
}

fn xbox_user_token(agent: &Agent, microsoft_token: &str) -> Result<XboxToken, Error> {
    let body = json!({
        "Properties": {
            "AuthMethod": "RPS",
            "SiteName": "user.auth.xboxlive.com",
            "RpsTicket": microsoft_token,
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT",
    });
    let request = agent
        .post(XBOX_USER_URL)
        .header("Accept", "application/json")
        .header("x-xbl-contract-version", "1");
    parse(XBOX_LIVE, request.send_json(body)?)
}

fn xsts_token(agent: &Agent, user_token: &str) -> Result<XboxToken, Error> {
    let body = json!({
        "Properties": {
            "SandboxId": "RETAIL",
            "UserTokens": [user_token],
        },
        "RelyingParty": "rp://api.minecraftservices.com/",
        "TokenType": "JWT",
    });
    let request = agent.post(XSTS_URL).header("Accept", "application/json");
    parse(XBOX_LIVE, request.send_json(body)?)
}

fn minecraft_token(
    agent: &Agent,
    user_hash: &str,
    xsts_token: &str,
) -> Result<MinecraftToken, Error> {
    let body = json!({ "identityToken": format!("XBL3.0 x={user_hash};{xsts_token}") });
    parse(MINECRAFT, agent.post(MINECRAFT_LOGIN_URL).send_json(body)?)
}

fn profile(agent: &Agent, access_token: &str) -> Result<Profile, Error> {
    let request = agent
        .get(PROFILE_URL)
        .header("Authorization", format!("Bearer {access_token}"));
    parse(MINECRAFT, request.call()?)
}

fn parse<T: DeserializeOwned>(service: &'static str, response: Response<Body>) -> Result<T, Error> {
    Ok(accepted(service, response)?.body_mut().read_json()?)
}

fn accepted(service: &'static str, mut response: Response<Body>) -> Result<Response<Body>, Error> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let detail = response.body_mut().read_to_string().unwrap_or_default();
    Err(Error::SignIn {
        service,
        status: status.as_u16(),
        detail: detail.chars().take(MAX_DETAIL_CHARS).collect(),
    })
}

fn negate(digest: &mut [u8]) {
    let mut carry = true;
    for byte in digest.iter_mut().rev() {
        let (negated, overflowed) = (!*byte).overflowing_add(u8::from(carry));
        *byte = negated;
        carry = overflowed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_hash_matches_the_published_vectors() {
        let hash = |name| server_hash(name, &[], &[]);
        assert_eq!(hash("Notch"), "4ed1f46bbe04bc756bcb17c0c7ce3e4632f06a48");
        assert_eq!(hash("jeb_"), "-7c9d5b0044c130109a5d7b5fb5c317c02b4e28c1");
        assert_eq!(hash("simon"), "88e16a1019277b15d58faf0541e11910eb756f6");
    }
}
