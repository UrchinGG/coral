use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeDelta, Utc};
use redis::RedisResult;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::store::Store;

pub const ACCESS_TTL: Duration = Duration::from_secs(60 * 60);
const GRANT_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const NEW_CLIENT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const USED_CLIENT_TTL: Duration = Duration::from_secs(90 * 24 * 60 * 60);
const REQUEST_TTL: Duration = Duration::from_secs(10 * 60);
const REPEAT_GRACE: TimeDelta = TimeDelta::seconds(15);
const CODE_TTL: Duration = Duration::from_secs(5 * 60);

/// An app that registered itself. Its name is whatever it claims to be.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Client {
    pub name: String,
    pub redirect_uris: Vec<String>,
}

/// A sign-in waiting for a staff member to allow or deny it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub client_id: String,
    pub client_name: String,
    pub redirect_uri: String,
    pub challenge: String,
    pub state: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Code {
    pub discord_id: i64,
    pub request: Pending,
}

/// One app connected to one staff account. Every token points here, so deleting it ends them all.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Grant {
    pub discord_id: i64,
    pub client_id: String,
    pub client_name: String,
    pub created_at: DateTime<Utc>,
    pub renewed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Refresh {
    pub grant_id: String,
    spent_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
}

#[derive(Clone)]
pub struct Grants {
    store: Arc<dyn Store>,
}

impl Grants {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    pub async fn count(&self, what: &str, window: Duration) -> RedisResult<u64> {
        self.store.count(&format!("count:{what}"), window).await
    }

    pub async fn register(&self, client: &Client) -> RedisResult<String> {
        let id = Uuid::new_v4().simple().to_string();
        self.write(&client_key(&id), client, NEW_CLIENT_TTL).await?;
        Ok(id)
    }

    pub async fn client(&self, id: &str) -> RedisResult<Option<Client>> {
        self.read(&client_key(id)).await
    }

    pub async fn ask(&self, pending: &Pending) -> RedisResult<String> {
        let id = secret();
        self.write(&request_key(&id), pending, REQUEST_TTL).await?;
        Ok(id)
    }

    pub async fn pending(&self, id: &str) -> RedisResult<Option<Pending>> {
        self.read(&request_key(id)).await
    }

    pub async fn answer(&self, id: &str) -> RedisResult<Option<Pending>> {
        Ok(parse(self.store.take(&request_key(id)).await?))
    }

    pub async fn issue_code(&self, discord_id: i64, request: Pending) -> RedisResult<String> {
        let code = secret();
        let entry = Code {
            discord_id,
            request,
        };
        self.write(&code_key(&code), &entry, CODE_TTL).await?;
        Ok(code)
    }

    pub async fn redeem_code(&self, code: &str) -> RedisResult<Option<Code>> {
        Ok(parse(self.store.take(&code_key(code)).await?))
    }

    pub async fn connect(&self, code: Code) -> RedisResult<Tokens> {
        let id = Uuid::new_v4().simple().to_string();
        let now = Utc::now();
        let grant = Grant {
            discord_id: code.discord_id,
            client_id: code.request.client_id,
            client_name: code.request.client_name,
            created_at: now,
            renewed_at: now,
        };
        self.write(&grant_key(&id), &grant, GRANT_TTL).await?;
        self.store
            .add_member(&owner_key(grant.discord_id), &id)
            .await?;
        self.issue_tokens(&id, &grant).await
    }

    pub async fn by_refresh(&self, token: &str) -> RedisResult<Option<(Refresh, Grant)>> {
        let Some(refresh) = self.read::<Refresh>(&refresh_key(token)).await? else {
            return Ok(None);
        };
        let grant = self.grant(&refresh.grant_id).await?;
        Ok(grant.map(|grant| (refresh, grant)))
    }

    /// Spends a refresh token, false when it was spent before. An app may repeat itself briefly,
    /// since an answer can get lost on the way; later than that a copy leaked, so the grant ends.
    /// The time is kept in the token's own record, so Redis cannot evict one without the other.
    pub async fn spend(&self, token: &str, refresh: &Refresh, grant: &Grant) -> RedisResult<bool> {
        let now = Utc::now();
        if let Some(spent_at) = refresh.spent_at {
            if now - spent_at <= REPEAT_GRACE {
                return Ok(true);
            }
            tracing::warn!(
                discord_id = grant.discord_id,
                "a spent MCP refresh token came back; its app is disconnected"
            );
            self.end(&refresh.grant_id, grant.discord_id).await?;
            return Ok(false);
        }
        let spent = Refresh {
            spent_at: Some(now),
            ..refresh.clone()
        };
        self.store
            .replace(&refresh_key(token), to_json(&spent), GRANT_TTL)
            .await
    }

    #[cfg(test)]
    pub async fn forget_grace(&self, token: &str) {
        let (refresh, _) = self.by_refresh(token).await.unwrap().unwrap();
        let spent = Refresh {
            spent_at: Some(DateTime::UNIX_EPOCH),
            ..refresh
        };
        self.write(&refresh_key(token), &spent, GRANT_TTL)
            .await
            .unwrap();
    }

    /// Fresh tokens for the grant, or none when it ended in the meantime.
    pub async fn renew(&self, id: &str, grant: Grant) -> RedisResult<Option<Tokens>> {
        let grant = Grant {
            renewed_at: Utc::now(),
            ..grant
        };
        let value = to_json(&grant);
        if !self.store.replace(&grant_key(id), value, GRANT_TTL).await? {
            return Ok(None);
        }
        // Redis may have evicted the list, and an app missing from it could not be disconnected.
        self.store
            .add_member(&owner_key(grant.discord_id), id)
            .await?;
        self.issue_tokens(id, &grant).await.map(Some)
    }

    pub async fn by_access(&self, token: &str) -> RedisResult<Option<Grant>> {
        match self.store.get(&access_key(token)).await? {
            Some(id) => self.grant(&id).await,
            None => Ok(None),
        }
    }

    /// Ends the grant either kind of token belongs to.
    pub async fn revoke_token(&self, token: &str, client_id: &str) -> RedisResult<()> {
        let access = self.store.get(&access_key(token)).await?;
        let refresh = self.read::<Refresh>(&refresh_key(token)).await?;
        if let Some(id) = access.or(refresh.map(|refresh| refresh.grant_id))
            && let Some(grant) = self.grant(&id).await?
            && grant.client_id == client_id
        {
            self.end(&id, grant.discord_id).await?;
        }
        Ok(())
    }

    pub async fn of(&self, discord_id: i64) -> RedisResult<Vec<(String, Grant)>> {
        let mut grants = Vec::new();
        for id in self.store.members(&owner_key(discord_id)).await? {
            match self.grant(&id).await? {
                Some(grant) => grants.push((id, grant)),
                None => {
                    self.store
                        .remove_member(&owner_key(discord_id), &id)
                        .await?
                }
            }
        }
        grants.sort_by_key(|(_, grant)| std::cmp::Reverse(grant.renewed_at));
        Ok(grants)
    }

    pub async fn owned(&self, id: &str, discord_id: i64) -> RedisResult<Option<Grant>> {
        let grant = self.grant(id).await?;
        Ok(grant.filter(|grant| grant.discord_id == discord_id))
    }

    pub async fn end(&self, id: &str, discord_id: i64) -> RedisResult<()> {
        self.store.take(&grant_key(id)).await?;
        self.store.remove_member(&owner_key(discord_id), id).await
    }

    async fn grant(&self, id: &str) -> RedisResult<Option<Grant>> {
        self.read(&grant_key(id)).await
    }

    async fn issue_tokens(&self, id: &str, grant: &Grant) -> RedisResult<Tokens> {
        let tokens = Tokens {
            access: secret(),
            refresh: secret(),
        };
        self.store
            .put(&access_key(&tokens.access), id.into(), ACCESS_TTL)
            .await?;
        let refresh = Refresh {
            grant_id: id.into(),
            spent_at: None,
        };
        self.write(&refresh_key(&tokens.refresh), &refresh, GRANT_TTL)
            .await?;
        if let Some(client) = self.client(&grant.client_id).await? {
            self.write(&client_key(&grant.client_id), &client, USED_CLIENT_TTL)
                .await?;
        }
        Ok(tokens)
    }

    async fn write<T: Serialize>(&self, key: &str, value: &T, ttl: Duration) -> RedisResult<()> {
        self.store.put(key, to_json(value), ttl).await
    }

    async fn read<T: DeserializeOwned>(&self, key: &str) -> RedisResult<Option<T>> {
        Ok(parse(self.store.get(key).await?))
    }
}

fn to_json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("MCP sign-in records always serialize")
}

/// Unreadable records count as missing, so a changed format only means signing in again.
fn parse<T: DeserializeOwned>(raw: Option<String>) -> Option<T> {
    serde_json::from_str(&raw?).ok()
}

fn secret() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn hashed(secret: &str) -> String {
    hex::encode(Sha256::digest(secret))
}

pub fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)) == challenge
}

fn client_key(id: &str) -> String {
    format!("client:{id}")
}

fn request_key(id: &str) -> String {
    format!("request:{}", hashed(id))
}

fn code_key(code: &str) -> String {
    format!("code:{}", hashed(code))
}

fn grant_key(id: &str) -> String {
    format!("grant:{id}")
}

fn owner_key(discord_id: i64) -> String {
    format!("grants:{discord_id}")
}

fn access_key(token: &str) -> String {
    format!("access:{}", hashed(token))
}

fn refresh_key(token: &str) -> String {
    format!("refresh:{}", hashed(token))
}
