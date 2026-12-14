use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

pub const SIGN_IN_ROUTE: &str = "/v3/auth/minecraft";
pub const CHALLENGE_ROUTE: &str = "/v3/auth/minecraft/challenge";
pub const CLIENT_RETENTION_DAYS: u64 = 14;

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct MinecraftClient {
    pub user_agent: Option<String>,
    pub sign_ins: i64,
    pub requests: i64,
    pub players: i64,
    pub last_seen: DateTime<Utc>,
    pub agents: i64,
}

pub struct MinecraftClientRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> MinecraftClientRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn user_agents(
        &self,
        since: DateTime<Utc>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<MinecraftClient>, sqlx::Error> {
        sqlx::query_as(
            "SELECT user_agent,
                count(*) FILTER (WHERE route = $2 AND status = 200) AS sign_ins,
                count(*) FILTER (WHERE actor_uuid IS NOT NULL) AS requests,
                count(DISTINCT actor_uuid) AS players,
                max(ts) AS last_seen,
                count(*) OVER () AS agents
             FROM api_request_log
             WHERE ts >= $1 AND (actor_uuid IS NOT NULL OR route = $2 OR route = $3)
             GROUP BY user_agent
             ORDER BY players DESC, requests DESC, sign_ins DESC, user_agent
             LIMIT $4 OFFSET $5",
        )
        .bind(since)
        .bind(SIGN_IN_ROUTE)
        .bind(CHALLENGE_ROUTE)
        .bind(limit)
        .bind(offset)
        .fetch_all(self.pool)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_matches_how_long_requests_are_kept() {
        assert_eq!(CLIENT_RETENTION_DAYS, reqlog::LOG_RETENTION_DAYS);
    }
}
