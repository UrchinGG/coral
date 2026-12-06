use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use sqlx::PgConnection;

use crate::subjects::Form;

pub const PLAYER_VIEWS_INTERVAL: Duration = Duration::from_secs(600);
pub const PLAYER_VIEWS_WATERMARK: &str = "player_views";
pub const PLAYER_VIEWS_FEATURE: &str = "player_views";
pub const PLAYER_DAY_RETENTION_DAYS: i64 = 400;

const PLAYER_VIEWS_NOTE: &str = "the first complete day of per-player lookups";

pub fn day_start(day: NaiveDate) -> DateTime<Utc> {
    day.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc()
}

pub fn next_day(day: NaiveDate) -> NaiveDate {
    day.checked_add_days(Days::new(1)).unwrap_or(day)
}

pub async fn roll_player_day(conn: &mut PgConnection, day: NaiveDate) -> Result<u64, sqlx::Error> {
    sqlx::query("DELETE FROM api_player_day WHERE day = $1")
        .bind(day)
        .execute(&mut *conn)
        .await?;
    let written = sqlx::query(
        "INSERT INTO api_player_day (day, player, requests)
         SELECT $1, player, count(*)::int
         FROM api_request_subject
         WHERE ts >= $2 AND ts < $3 AND player IS NOT NULL AND form <> $4
         GROUP BY player",
    )
    .bind(day)
    .bind(day_start(day))
    .bind(day_start(next_day(day)))
    .bind(Form::Body.code())
    .execute(conn)
    .await?;
    Ok(written.rows_affected())
}

pub async fn record_player_views_coverage(
    conn: &mut PgConnection,
    since: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO api_coverage (feature, since, note) VALUES ($1, $2, $3)
         ON CONFLICT (feature) DO NOTHING",
    )
    .bind(PLAYER_VIEWS_FEATURE)
    .bind(since)
    .bind(PLAYER_VIEWS_NOTE)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn prune_player_days(
    conn: &mut PgConnection,
    now: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let cutoff = (now - TimeDelta::days(PLAYER_DAY_RETENTION_DAYS)).date_naive();
    let removed = sqlx::query("DELETE FROM api_player_day WHERE day < $1")
        .bind(cutoff)
        .execute(conn)
        .await?;
    Ok(removed.rows_affected())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use uuid::Uuid;

    use super::*;
    use crate::test_support::{create_day_partitions, test_pool};

    const DAY: (i32, u32, u32) = (2020, 4, 17);

    async fn subject(pool: &sqlx::PgPool, ts: DateTime<Utc>, player: Option<Uuid>, form: Form) {
        sqlx::query(
            "INSERT INTO api_request_subject
               (ts, request_id, key_kind, service, status, form, player)
             VALUES ($1, $2, 1, 1, 200, $3, $4)",
        )
        .bind(ts)
        .bind(Uuid::new_v4())
        .bind(form.code())
        .bind(player)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn rolls_a_day_of_lookups_per_player_and_rerolls_idempotently() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let day = NaiveDate::from_ymd_opt(DAY.0, DAY.1, DAY.2).unwrap();
        create_day_partitions(&pool, day).await;
        create_day_partitions(&pool, next_day(day)).await;
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let at = |h: u32| Utc.from_utc_datetime(&day.and_hms_opt(h, 0, 0).unwrap());
        for hour in [1, 5, 23] {
            subject(&pool, at(hour), Some(a), Form::Undashed).await;
        }
        subject(&pool, at(2), Some(a), Form::Body).await;
        subject(&pool, at(3), Some(b), Form::Name).await;
        subject(&pool, at(4), None, Form::Name).await;
        subject(&pool, at(23) + TimeDelta::hours(2), Some(b), Form::Name).await;

        let counts = |pool: sqlx::PgPool| async move {
            let rows: Vec<(Uuid, i32)> = sqlx::query_as(
                "SELECT player, requests FROM api_player_day
                 WHERE day = $1 AND player = ANY($2) ORDER BY requests DESC",
            )
            .bind(day)
            .bind(vec![a, b])
            .fetch_all(&pool)
            .await
            .unwrap();
            rows
        };
        let mut conn = pool.acquire().await.unwrap();
        roll_player_day(&mut conn, day).await.unwrap();
        assert_eq!(counts(pool.clone()).await, vec![(a, 3), (b, 1)]);
        roll_player_day(&mut conn, day).await.unwrap();
        assert_eq!(counts(pool.clone()).await, vec![(a, 3), (b, 1)]);
    }

    #[tokio::test]
    async fn prunes_days_past_retention() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let old = NaiveDate::from_ymd_opt(2001, 1, 2).unwrap();
        let player = Uuid::new_v4();
        sqlx::query("INSERT INTO api_player_day (day, player, requests) VALUES ($1, $2, 1)")
            .bind(old)
            .bind(player)
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        prune_player_days(
            &mut conn,
            Utc.with_ymd_and_hms(2002, 6, 1, 0, 0, 0).unwrap(),
        )
        .await
        .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM api_player_day WHERE player = $1")
            .bind(player)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }
}
