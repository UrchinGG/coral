use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};

const CACHE_TTL_SECS: u64 = 900;
const MISSING_TTL_SECS: u64 = 900;
const NOT_MEMBER_TTL_SECS: u64 = 60;
const BACKOFF_PREFIX: &str = "cache:discord:backoff:";
const GLOBAL_SCOPE: &str = "global";
const DEFAULT_BACKOFF_SECS: u64 = 5;
const MAX_BACKOFF_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscordProfile {
    pub username: String,
    pub global_name: Option<String>,
    pub avatar: Option<String>,
    pub discriminator: String,
}

pub struct DiscordResolver {
    http: Client,
    token: String,
    redis: ConnectionManager,
}

impl DiscordResolver {
    pub fn new(token: String, redis: ConnectionManager) -> Self {
        Self {
            http: crate::http::client().clone(),
            token,
            redis,
        }
    }

    pub async fn is_guild_member(&self, guild_id: u64, user_id: u64) -> Option<bool> {
        let not_member_key = not_member_cache_key(guild_id, user_id);
        if self
            .redis
            .clone()
            .exists(&not_member_key)
            .await
            .unwrap_or(false)
        {
            return Some(false);
        }
        let response = self
            .get(
                "guild_member",
                &format!("https://discord.com/api/v10/guilds/{guild_id}/members/{user_id}"),
            )
            .await?;

        match response.status() {
            StatusCode::OK => Some(true),
            StatusCode::NOT_FOUND => {
                let _: Result<(), _> = self
                    .redis
                    .clone()
                    .set_ex(&not_member_key, 1, NOT_MEMBER_TTL_SECS)
                    .await;
                Some(false)
            }
            _ => None,
        }
    }

    async fn get(&self, route: &str, url: &str) -> Option<reqwest::Response> {
        let keys = [backoff_key(GLOBAL_SCOPE), backoff_key(route)];
        if self
            .redis
            .clone()
            .exists::<_, u32>(&keys)
            .await
            .is_ok_and(|backing_off| backing_off > 0)
        {
            return None;
        }
        let response = self
            .http
            .get(url)
            .header("Authorization", format!("Bot {}", self.token))
            .send()
            .await
            .ok()?;
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            let secs = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .map_or(DEFAULT_BACKOFF_SECS, |v| v.ceil() as u64)
                .clamp(1, MAX_BACKOFF_SECS);
            let global = response.headers().get("x-ratelimit-global").is_some()
                || response
                    .headers()
                    .get("x-ratelimit-scope")
                    .is_some_and(|scope| scope == "global");
            let key = backoff_key(if global { GLOBAL_SCOPE } else { route });
            let _: Result<(), _> = self.redis.clone().set_ex(key, 1, secs).await;
            return None;
        }
        Some(response)
    }

    pub async fn is_recent_guild_member(&self, guild_id: u64, user_id: u64) -> Option<bool> {
        let cache_key = guild_member_cache_key(guild_id, user_id);
        if self.redis.clone().exists(&cache_key).await.unwrap_or(false) {
            return Some(true);
        }
        let member = self.is_guild_member(guild_id, user_id).await;
        if member == Some(true) {
            let _: Result<(), _> = self
                .redis
                .clone()
                .set_ex(&cache_key, 1, CACHE_TTL_SECS)
                .await;
        }
        member
    }

    pub async fn resolve_username(&self, user_id: u64) -> Option<String> {
        self.resolve_profile(user_id)
            .await
            .map(|profile| profile.username)
    }

    /// Skips the cache: a link proof must match the name the user holds now, not
    /// one they gave up minutes ago.
    pub async fn current_username(&self, user_id: u64) -> Option<String> {
        self.fetch_profile(user_id)
            .await
            .map(|profile| profile.username)
    }

    pub async fn resolve_profile(&self, user_id: u64) -> Option<DiscordProfile> {
        if let Some(cached) = self.cached_profile(&profile_cache_key(user_id)).await {
            return Some(cached);
        }
        let missing_key = missing_profile_cache_key(user_id);
        if self
            .redis
            .clone()
            .exists(&missing_key)
            .await
            .unwrap_or(false)
        {
            return None;
        }
        self.fetch_profile(user_id).await
    }

    async fn fetch_profile(&self, user_id: u64) -> Option<DiscordProfile> {
        let cache_key = profile_cache_key(user_id);
        let response = self
            .get(
                "user",
                &format!("https://discord.com/api/v10/users/{user_id}"),
            )
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            let _: Result<(), _> = self
                .redis
                .clone()
                .set_ex(missing_profile_cache_key(user_id), 1, MISSING_TTL_SECS)
                .await;
            return None;
        }
        if !response.status().is_success() {
            return None;
        }
        let profile = response.json::<DiscordProfile>().await.ok()?;

        if let Ok(json) = serde_json::to_string(&profile) {
            let _: Result<(), _> = self
                .redis
                .clone()
                .set_ex(&cache_key, json, CACHE_TTL_SECS)
                .await;
        }

        Some(profile)
    }

    async fn cached_profile(&self, cache_key: &str) -> Option<DiscordProfile> {
        let json = self.redis.clone().get::<_, String>(cache_key).await.ok()?;
        serde_json::from_str(&json).ok()
    }
}

fn profile_cache_key(user_id: u64) -> String {
    format!("cache:discord:profile:{user_id}")
}

fn backoff_key(scope: &str) -> String {
    format!("{BACKOFF_PREFIX}{scope}")
}

fn not_member_cache_key(guild_id: u64, user_id: u64) -> String {
    format!("cache:discord:not_member:{guild_id}:{user_id}")
}

fn missing_profile_cache_key(user_id: u64) -> String {
    format!("cache:discord:profile_missing:{user_id}")
}

fn guild_member_cache_key(guild_id: u64, user_id: u64) -> String {
    format!("cache:discord:guild_member:{guild_id}:{user_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> serde_json::Result<DiscordProfile> {
        serde_json::from_str(json)
    }

    #[test]
    fn profile_from_discord_user_object() {
        let profile = parse(
            r#"{"id":"80351110224678912","username":"nelly","global_name":"Nelly","avatar":"8342729096ea3675442027381ff50dfe","discriminator":"0","public_flags":64}"#,
        )
        .unwrap();

        assert_eq!(
            profile,
            DiscordProfile {
                username: "nelly".into(),
                global_name: Some("Nelly".into()),
                avatar: Some("8342729096ea3675442027381ff50dfe".into()),
                discriminator: "0".into(),
            }
        );
    }

    #[test]
    fn profile_keeps_legacy_discriminator() {
        let profile = parse(
            r#"{"id":"1","username":"legacy","global_name":null,"avatar":null,"discriminator":"1337"}"#,
        )
        .unwrap();

        assert_eq!(profile.discriminator, "1337");
        assert_eq!(profile.global_name, None);
        assert_eq!(profile.avatar, None);
    }

    #[test]
    fn profile_requires_discriminator() {
        assert!(
            parse(r#"{"id":"1","username":"plain","global_name":null,"avatar":null}"#).is_err()
        );
    }

    #[test]
    fn error_body_is_not_a_profile() {
        assert!(parse(r#"{"message":"401: Unauthorized","code":0}"#).is_err());
    }

    #[test]
    fn profile_survives_cache_round_trip() {
        let profile = DiscordProfile {
            username: "nelly".into(),
            global_name: None,
            avatar: Some("a_8342729096ea3675442027381ff50dfe".into()),
            discriminator: "0".into(),
        };

        assert_eq!(
            parse(&serde_json::to_string(&profile).unwrap()).unwrap(),
            profile
        );
    }
}
