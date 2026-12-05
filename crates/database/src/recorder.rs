use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

const ACCOUNT_COLUMNS: &str = "id, added_by, minecraft_uuid, minecraft_name, hypixel_rank, \
     network_level, enabled, state, state_detail, state_since, sign_in_code, sign_in_url, \
     sign_in_expires_at, created_at";
const PROXY_COLUMNS: &str = "id, address, credentials, enabled, account_id, note, created_at";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecorderState {
    SignInRequested,
    AwaitingApproval,
    Connecting,
    Ready,
    Busy,
    Reconnecting,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, FromRow)]
pub struct RecorderAccount {
    pub id: i64,
    pub added_by: i64,
    pub minecraft_uuid: Option<Uuid>,
    pub minecraft_name: Option<String>,
    pub hypixel_rank: Option<String>,
    pub network_level: Option<f32>,
    pub enabled: bool,
    pub state: String,
    pub state_detail: String,
    pub state_since: DateTime<Utc>,
    pub sign_in_code: Option<String>,
    pub sign_in_url: Option<String>,
    pub sign_in_expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct RecorderProxy {
    pub id: i64,
    pub address: String,
    pub credentials: Option<Vec<u8>>,
    pub enabled: bool,
    pub account_id: Option<i64>,
    pub note: String,
    pub created_at: DateTime<Utc>,
}

pub struct RecorderRepository<'a> {
    pool: &'a PgPool,
}

impl RecorderState {
    pub fn as_str(self) -> &'static str {
        match self {
            RecorderState::SignInRequested => "sign_in_requested",
            RecorderState::AwaitingApproval => "awaiting_approval",
            RecorderState::Connecting => "connecting",
            RecorderState::Ready => "ready",
            RecorderState::Busy => "busy",
            RecorderState::Reconnecting => "reconnecting",
            RecorderState::Stopped => "stopped",
        }
    }
}

impl<'a> RecorderRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn request_account(&self, added_by: i64) -> Result<RecorderAccount, sqlx::Error> {
        sqlx::query_as(&format!(
            "INSERT INTO recorder_accounts (added_by) VALUES ($1) RETURNING {ACCOUNT_COLUMNS}"
        ))
        .bind(added_by)
        .fetch_one(self.pool)
        .await
    }

    pub async fn account(&self, id: i64) -> Result<Option<RecorderAccount>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM recorder_accounts WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn accounts(&self) -> Result<Vec<RecorderAccount>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM recorder_accounts ORDER BY id"
        ))
        .fetch_all(self.pool)
        .await
    }

    pub async fn accounts_added_by(
        &self,
        added_by: i64,
    ) -> Result<Vec<RecorderAccount>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {ACCOUNT_COLUMNS} FROM recorder_accounts WHERE added_by = $1 ORDER BY id"
        ))
        .bind(added_by)
        .fetch_all(self.pool)
        .await
    }

    pub async fn set_enabled(&self, id: i64, enabled: bool) -> Result<bool, sqlx::Error> {
        let updated = sqlx::query("UPDATE recorder_accounts SET enabled = $2 WHERE id = $1")
            .bind(id)
            .bind(enabled)
            .execute(self.pool)
            .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn remove_account(&self, id: i64) -> Result<bool, sqlx::Error> {
        let deleted = sqlx::query("DELETE FROM recorder_accounts WHERE id = $1")
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(deleted.rows_affected() == 1)
    }

    pub async fn set_state(
        &self,
        id: i64,
        state: RecorderState,
        detail: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE recorder_accounts SET state = $2, state_detail = $3, state_since = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .bind(state.as_str())
        .bind(detail)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_state_detail(&self, id: i64, detail: &str) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE recorder_accounts SET state_detail = $2 WHERE id = $1")
            .bind(id)
            .bind(detail)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    pub async fn offer_sign_in(
        &self,
        id: i64,
        code: &str,
        url: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE recorder_accounts
             SET sign_in_code = $2, sign_in_url = $3, sign_in_expires_at = $4,
                 state = 'awaiting_approval', state_detail = '', state_since = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .bind(code)
        .bind(url)
        .bind(expires_at)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn complete_sign_in(
        &self,
        id: i64,
        uuid: Uuid,
        name: &str,
        refresh_token: &[u8],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE recorder_accounts
             SET minecraft_uuid = $2, minecraft_name = $3, refresh_token = $4,
                 sign_in_code = NULL, sign_in_url = NULL, sign_in_expires_at = NULL,
                 state = 'connecting', state_detail = '', state_since = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .bind(uuid)
        .bind(name)
        .bind(refresh_token)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn refresh_token(&self, id: i64) -> Result<Option<Vec<u8>>, sqlx::Error> {
        let token: Option<Option<Vec<u8>>> =
            sqlx::query_scalar("SELECT refresh_token FROM recorder_accounts WHERE id = $1")
                .bind(id)
                .fetch_optional(self.pool)
                .await?;
        Ok(token.flatten())
    }

    pub async fn store_refresh_token(
        &self,
        id: i64,
        refresh_token: &[u8],
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE recorder_accounts SET refresh_token = $2
             WHERE id = $1 AND minecraft_uuid IS NOT NULL",
        )
        .bind(id)
        .bind(refresh_token)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_profile(
        &self,
        id: i64,
        hypixel_rank: &str,
        network_level: f32,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE recorder_accounts SET hypixel_rank = $2, network_level = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(hypixel_rank)
        .bind(network_level)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn reject(&self, id: i64, reason: &str) -> Result<(), sqlx::Error> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "UPDATE recorder_accounts
             SET minecraft_uuid = NULL, refresh_token = NULL,
                 sign_in_code = NULL, sign_in_url = NULL, sign_in_expires_at = NULL,
                 state = 'stopped', state_detail = $2, state_since = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .bind(reason)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("UPDATE recorder_proxies SET account_id = NULL WHERE account_id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }

    pub async fn request_sign_in(&self, id: i64) -> Result<bool, sqlx::Error> {
        let updated = sqlx::query(
            "UPDATE recorder_accounts
             SET state = 'sign_in_requested', state_detail = '', state_since = NOW()
             WHERE id = $1",
        )
        .bind(id)
        .execute(self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn add_proxy(
        &self,
        address: &str,
        credentials: Option<&[u8]>,
        note: &str,
    ) -> Result<Option<RecorderProxy>, sqlx::Error> {
        sqlx::query_as(&format!(
            "INSERT INTO recorder_proxies (address, credentials, note) VALUES ($1, $2, $3)
             ON CONFLICT (address) DO NOTHING RETURNING {PROXY_COLUMNS}"
        ))
        .bind(address)
        .bind(credentials)
        .bind(note)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn proxies(&self) -> Result<Vec<RecorderProxy>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {PROXY_COLUMNS} FROM recorder_proxies ORDER BY id"
        ))
        .fetch_all(self.pool)
        .await
    }

    pub async fn set_proxy_enabled(&self, id: i64, enabled: bool) -> Result<bool, sqlx::Error> {
        let updated = sqlx::query("UPDATE recorder_proxies SET enabled = $2 WHERE id = $1")
            .bind(id)
            .bind(enabled)
            .execute(self.pool)
            .await?;
        Ok(updated.rows_affected() == 1)
    }

    pub async fn remove_proxy(&self, id: i64) -> Result<bool, sqlx::Error> {
        let deleted = sqlx::query("DELETE FROM recorder_proxies WHERE id = $1")
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(deleted.rows_affected() == 1)
    }

    pub async fn proxy_of(&self, account_id: i64) -> Result<Option<RecorderProxy>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT {PROXY_COLUMNS} FROM recorder_proxies WHERE account_id = $1 AND enabled"
        ))
        .bind(account_id)
        .fetch_optional(self.pool)
        .await
    }

    pub async fn claim_proxy(&self, account_id: i64) -> Result<Option<RecorderProxy>, sqlx::Error> {
        if let Some(held) = self.proxy_of(account_id).await? {
            return Ok(Some(held));
        }
        let mut transaction = self.pool.begin().await?;
        sqlx::query("UPDATE recorder_proxies SET account_id = NULL WHERE account_id = $1")
            .bind(account_id)
            .execute(&mut *transaction)
            .await?;
        let claimed = sqlx::query_as(&format!(
            "UPDATE recorder_proxies SET account_id = $1
             WHERE id = (
                 SELECT id FROM recorder_proxies
                 WHERE account_id IS NULL AND enabled
                 ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED
             )
             RETURNING {PROXY_COLUMNS}"
        ))
        .bind(account_id)
        .fetch_optional(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(claimed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    fn unique_address(label: &str) -> String {
        format!("{label}-{}.test:1080", Uuid::new_v4())
    }

    #[tokio::test]
    async fn a_sign_in_fills_the_account_and_a_rejection_empties_it() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = RecorderRepository::new(&pool);
        let account = repo.request_account(42).await.unwrap();
        assert_eq!(account.state, RecorderState::SignInRequested.as_str());
        assert_eq!(repo.refresh_token(account.id).await.unwrap(), None);

        let expires_at = Utc::now() + chrono::Duration::minutes(15);
        repo.offer_sign_in(
            account.id,
            "ABCD1234",
            "https://example.test/link",
            expires_at,
        )
        .await
        .unwrap();
        let uuid = Uuid::new_v4();
        repo.complete_sign_in(account.id, uuid, "Recorder", b"sealed")
            .await
            .unwrap();
        repo.set_profile(account.id, "mvp_plus", 87.5)
            .await
            .unwrap();
        let signed_in = repo.account(account.id).await.unwrap().unwrap();
        assert_eq!(signed_in.minecraft_uuid, Some(uuid));
        assert_eq!(signed_in.sign_in_code, None);
        assert_eq!(signed_in.hypixel_rank.as_deref(), Some("mvp_plus"));
        assert_eq!(
            repo.refresh_token(account.id).await.unwrap().as_deref(),
            Some(b"sealed".as_slice())
        );

        repo.reject(account.id, "Network level 3 is below 25")
            .await
            .unwrap();
        let rejected = repo.account(account.id).await.unwrap().unwrap();
        assert_eq!(rejected.state, RecorderState::Stopped.as_str());
        assert_eq!(rejected.minecraft_uuid, None);
        assert_eq!(repo.refresh_token(account.id).await.unwrap(), None);
        assert!(repo.remove_account(account.id).await.unwrap());
    }

    #[tokio::test]
    async fn an_exit_serves_one_account_at_a_time() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = RecorderRepository::new(&pool);
        let proxy = repo
            .add_proxy(&unique_address("exit"), None, "")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            repo.add_proxy(&proxy.address, None, "").await.unwrap(),
            None
        );
        let first = repo.request_account(42).await.unwrap();
        let second = repo.request_account(42).await.unwrap();

        let claimed = repo.claim_proxy(first.id).await.unwrap().unwrap();
        assert_eq!(claimed.id, proxy.id);
        assert_eq!(
            repo.claim_proxy(first.id).await.unwrap().unwrap().id,
            proxy.id
        );
        assert_eq!(repo.claim_proxy(second.id).await.unwrap(), None);

        assert!(repo.remove_account(first.id).await.unwrap());
        assert_eq!(
            repo.claim_proxy(second.id).await.unwrap().unwrap().id,
            proxy.id
        );
        assert!(repo.remove_account(second.id).await.unwrap());
        assert!(repo.remove_proxy(proxy.id).await.unwrap());
    }
}
