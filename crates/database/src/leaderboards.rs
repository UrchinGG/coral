use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};

use crate::blacklist::{UNBOUNDED, tag_ends_sql};

pub(crate) const PERSONAL_KEY: i16 = 1;
pub(crate) const DEVELOPER_KEY: i16 = 2;
pub(crate) const CALLER_LIMIT: i16 = 1;
pub(crate) const AUTH: i16 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Leaderboard {
    Taggers,
    Requesters,
    Voters,
    VoteAccuracy,
    AcceptedReviews,
    StaffResolutions,
}

impl Leaderboard {
    pub const ALL: [Self; 6] = [
        Self::Taggers,
        Self::Requesters,
        Self::Voters,
        Self::VoteAccuracy,
        Self::AcceptedReviews,
        Self::StaffResolutions,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Taggers => "taggers",
            Self::Requesters => "requesters",
            Self::Voters => "voters",
            Self::VoteAccuracy => "accuracy",
            Self::AcceptedReviews => "accepted",
            Self::StaffResolutions => "staff",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|board| board.key() == key)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Taggers => "Top Taggers",
            Self::Requesters => "Top Requesters",
            Self::Voters => "Top Voters",
            Self::VoteAccuracy => "Vote Accuracy",
            Self::AcceptedReviews => "Most Accepted Reviews",
            Self::StaffResolutions => "Top Staff Reviewers",
        }
    }

    pub fn note(self) -> Option<&'static str> {
        match self {
            Self::Taggers => Some("Active tags only"),
            Self::VoteAccuracy => Some("Correct votes, weighted by votes cast"),
            Self::StaffResolutions => Some("Reviews resolved by staff"),
            _ => None,
        }
    }

    pub fn supports_periods(self) -> bool {
        self != Self::VoteAccuracy
    }

    pub fn supports_tag_filter(self) -> bool {
        self == Self::Taggers
    }

    fn ranking_sql(self, windowed: bool, until: &str) -> String {
        match self {
            Self::Taggers => format!(
                "{}
                 SELECT author, COUNT(*) FROM ends
                 WHERE state = 'active' AND ($3::text IS NULL OR tag_type = $3)
                 GROUP BY author",
                tag_ends_sql("e.author IS NOT NULL AND e.author <> 0", "$1", until)
            ),
            Self::Requesters if windowed => format!(
                "SELECT m.discord_id, SUM(c.requests)::bigint FROM api_caller_hour c
                 JOIN members m ON m.id = c.member_id
                 WHERE c.hour >= $1 AND c.hour < {until} AND c.key_kind IN ({PERSONAL_KEY}, {DEVELOPER_KEY})
                   AND c.cause NOT IN ({CALLER_LIMIT}, {AUTH})
                 GROUP BY m.discord_id"
            ),
            Self::Requesters => {
                "SELECT m.discord_id, m.request_count + COALESCE(d.request_count, 0)
                 FROM members m LEFT JOIN developer_keys d ON d.member_id = m.id
                 WHERE m.request_count + COALESCE(d.request_count, 0) > 0
                   AND $1::timestamptz IS NOT NULL"
                    .into()
            }
            Self::Voters if !windowed => {
                "SELECT discord_id, SUM(votes)::bigint FROM (
                     SELECT discord_id, accurate_verdicts + incorrect_verdicts AS votes
                     FROM members
                     UNION ALL
                     SELECT v.voter_id, COUNT(DISTINCT v.review_id) FROM review_vote v
                     JOIN review r ON r.id = v.review_id
                     WHERE v.disposition <> 'voided'
                       AND NOT (r.status IN ('accepted', 'rejected') AND EXISTS (
                           SELECT 1 FROM review_vote s
                           WHERE s.review_id = v.review_id AND s.voter_id = v.voter_id
                             AND s.disposition = 'active' AND s.kind IN ('accept', 'reject')
                             AND (COALESCE(s.first_kind, s.kind) = s.kind
                                  OR s.kind <> CASE r.status WHEN 'accepted' THEN 'accept'
                                                             ELSE 'reject' END)))
                     GROUP BY v.voter_id
                 ) cast_votes
                 WHERE $1::timestamptz IS NOT NULL
                 GROUP BY discord_id HAVING SUM(votes) > 0"
                    .into()
            }
            Self::Voters => format!(
                "SELECT voter_id, COUNT(DISTINCT review_id) FROM review_vote
                 WHERE disposition <> 'voided' AND cast_at >= $1 AND cast_at < {until}
                 GROUP BY voter_id"
            ),
            // Lower bound of the 95% Wilson interval, in tenths of a percent: with
            // a correct out of n votes, (a + z²/2 - z·√(a(n-a)/n + z²/4)) / (n + z²).
            Self::VoteAccuracy => "SELECT discord_id, ROUND(1000 * (
                     accurate_verdicts + 1.9208
                     - 1.96 * SQRT(accurate_verdicts::numeric * incorrect_verdicts
                                   / (accurate_verdicts + incorrect_verdicts) + 0.9604)
                 ) / (accurate_verdicts + incorrect_verdicts + 3.8416))::bigint
                 FROM members
                 WHERE accurate_verdicts > 0 AND $1::timestamptz IS NOT NULL"
                .into(),
            Self::AcceptedReviews => format!(
                "SELECT submitter_id, COUNT(*) FROM review
                 WHERE status = 'accepted' AND COALESCE(resolved_at, created_at) >= $1
                   AND COALESCE(resolved_at, created_at) < {until}
                 GROUP BY submitter_id"
            ),
            Self::StaffResolutions => format!(
                "SELECT resolved_by, COUNT(*) FROM review
                 WHERE staff_resolved AND resolved_by IS NOT NULL
                   AND status IN ('accepted', 'rejected') AND resolved_at >= $1
                   AND resolved_at < {until}
                 GROUP BY resolved_by"
            ),
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct LeaderboardRow {
    pub discord_id: i64,
    pub total: i64,
    pub username: Option<String>,
    pub correct_votes: Option<i64>,
    pub scored_votes: Option<i64>,
}

pub struct LeaderboardRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> LeaderboardRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn top(
        &self,
        board: Leaderboard,
        since: Option<DateTime<Utc>>,
        tag_type: Option<&str>,
        limit: i64,
    ) -> Result<Vec<LeaderboardRow>, sqlx::Error> {
        let sql = format!(
            "WITH ranked (discord_id, total) AS ({} ORDER BY 2 DESC, 1 LIMIT $2)
             SELECT r.discord_id, r.total, c.username, m.accurate_verdicts AS correct_votes,
                    m.accurate_verdicts + m.incorrect_verdicts AS scored_votes
             FROM ranked r LEFT JOIN discord_username_cache c USING (discord_id)
             LEFT JOIN members m USING (discord_id)
             ORDER BY r.total DESC, r.discord_id",
            board.ranking_sql(since.is_some(), UNBOUNDED)
        );
        let query = sqlx::query_as(&sql)
            .bind(since.unwrap_or(DateTime::UNIX_EPOCH))
            .bind(limit);
        let query = if board.supports_tag_filter() {
            query.bind(tag_type)
        } else {
            query
        };
        query.fetch_all(self.pool).await
    }

    pub async fn ranking(
        &self,
        board: Leaderboard,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<(i64, i64)>, sqlx::Error> {
        let sql = format!("{} ORDER BY 2 DESC, 1", board.ranking_sql(true, "$2"));
        let query = sqlx::query_as(&sql).bind(since).bind(until);
        let query = if board.supports_tag_filter() {
            query.bind(None::<&str>)
        } else {
            query
        };
        query.fetch_all(self.pool).await
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::BlacklistRepository;

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        PgPool::connect(&std::env::var("DATABASE_URL").ok()?)
            .await
            .ok()
    }

    #[tokio::test]
    async fn a_period_only_counts_tags_placed_inside_it() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = 930_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        for days_ago in [1, 2, 40] {
            sqlx::query(
                "INSERT INTO player_events (uuid, kind, tag_type, reason, author, ts)
                 VALUES ($1, 'tag_set', 'sniper', 'r', $2, NOW() - make_interval(days => $3))",
            )
            .bind(format!("lb{author:x}{days_ago}"))
            .bind(author)
            .bind(days_ago)
            .execute(&pool)
            .await
            .unwrap();
        }

        let repo = LeaderboardRepository::new(&pool);
        let count_for = |rows: Vec<LeaderboardRow>| {
            rows.into_iter()
                .find(|row| row.discord_id == author)
                .map(|row| row.total)
        };
        let weekly = repo
            .top(
                Leaderboard::Taggers,
                Some(Utc::now() - Duration::days(7)),
                None,
                1000,
            )
            .await
            .unwrap();
        let all_time = repo
            .top(Leaderboard::Taggers, None, None, 1000)
            .await
            .unwrap();

        assert_eq!(count_for(weekly), Some(2));
        assert_eq!(count_for(all_time), Some(3));
    }

    #[tokio::test]
    async fn taggers_count_only_tags_that_are_still_active() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = 940_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        let other = author + 1;
        let player = |name: &str| format!("lb{author:x}{name}");
        let tags = BlacklistRepository::new(&pool);
        let place = |uuid: String, days_ago: i32, expires_in_days: Option<i32>| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "INSERT INTO player_events (uuid, kind, tag_type, reason, author, ts, expires_at)
                     VALUES ($1, 'tag_set', 'sniper', 'r', $2, NOW() - make_interval(days => $3),
                             NOW() + make_interval(days => $4))",
                )
                .bind(uuid)
                .bind(author)
                .bind(days_ago)
                .bind(expires_in_days)
                .execute(&pool)
                .await
                .unwrap();
            }
        };
        let overwrite = |uuid: String, by: i64| {
            let tags = &tags;
            async move {
                tags.overwrite_event(
                    &uuid,
                    "sniper",
                    "replays_needed",
                    "r",
                    false,
                    None,
                    None,
                    None,
                    Some(by),
                    None,
                    &[],
                    None,
                )
                .await
                .unwrap();
            }
        };

        place(player("kept"), 1, None).await;
        place(player("expiring"), 1, Some(30)).await;
        place(player("edited"), 1, None).await;
        overwrite(player("edited"), author).await;
        place(player("oldedit"), 40, None).await;
        overwrite(player("oldedit"), author).await;
        place(player("taken"), 1, None).await;
        overwrite(player("taken"), other).await;
        place(player("expired"), 2, Some(-1)).await;
        place(player("removed"), 1, None).await;
        tags.remove_event(&player("removed"), "sniper", Some(author))
            .await
            .unwrap();

        let repo = LeaderboardRepository::new(&pool);
        let count_with_tag = async |who: i64, since: Option<DateTime<Utc>>, tag: Option<&str>| {
            repo.top(Leaderboard::Taggers, since, tag, 1000)
                .await
                .unwrap()
                .into_iter()
                .find(|row| row.discord_id == who)
                .map(|row| row.total)
        };
        let count =
            async |who: i64, since: Option<DateTime<Utc>>| count_with_tag(who, since, None).await;
        let week = Some(Utc::now() - Duration::days(7));

        assert_eq!(count(author, None).await, Some(4));
        assert_eq!(count(author, week).await, Some(3));
        assert_eq!(count(other, week).await, Some(1));
        assert_eq!(count_with_tag(author, None, Some("sniper")).await, Some(2));
        assert_eq!(
            count_with_tag(author, None, Some("replays_needed")).await,
            Some(2)
        );
        assert_eq!(count_with_tag(author, None, Some("caution")).await, None);
    }

    #[tokio::test]
    async fn a_requests_window_counts_only_requests_the_counters_would() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let discord_id = 950_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        let (member_id,): (i64,) =
            sqlx::query_as("INSERT INTO members (discord_id) VALUES ($1) RETURNING id")
                .bind(discord_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let rows = [
            (1, PERSONAL_KEY, 0, 5),
            (1, DEVELOPER_KEY, 0, 7),
            (1, PERSONAL_KEY, CALLER_LIMIT, 100),
            (1, PERSONAL_KEY, AUTH, 100),
            (40, PERSONAL_KEY, 0, 1000),
        ];
        for (days_ago, key_kind, cause, requests) in rows {
            sqlx::query(
                "INSERT INTO api_caller_hour (hour, key_kind, member_id, service, method,
                     status, cause, requests, latency_sum_ms, subjects)
                 VALUES (date_trunc('hour', NOW()) - make_interval(days => $1), $2, $3, 0,
                     'GET', 200, $4, $5, 0, 0)",
            )
            .bind(days_ago)
            .bind(key_kind)
            .bind(member_id)
            .bind(cause)
            .bind(requests)
            .execute(&pool)
            .await
            .unwrap();
        }

        let week = LeaderboardRepository::new(&pool)
            .top(
                Leaderboard::Requesters,
                Some(Utc::now() - Duration::days(7)),
                None,
                1000,
            )
            .await
            .unwrap();
        let total = week
            .into_iter()
            .find(|row| row.discord_id == discord_id)
            .map(|row| row.total);
        assert_eq!(total, Some(12));
    }

    #[tokio::test]
    async fn all_time_voters_include_scored_votes_from_before_the_vote_table() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let voter = 960_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        sqlx::query(
            "INSERT INTO members (discord_id, accurate_verdicts, incorrect_verdicts)
             VALUES ($1, 10, 2)",
        )
        .bind(voter)
        .execute(&pool)
        .await
        .unwrap();
        let votes = [
            ("accepted", "accept", "active", None),
            ("open", "accept", "active", None),
            ("accepted", "revise", "active", None),
            ("open", "reject", "voided", None),
            // A switch to the winning side is in neither counter; one to the losing side is.
            ("accepted", "accept", "active", Some("reject")),
            ("accepted", "reject", "active", Some("accept")),
        ];
        for (i, (status, kind, disposition, first)) in votes.into_iter().enumerate() {
            let (review_id,): (i64,) = sqlx::query_as(
                "INSERT INTO review (player_uuid, submitter_id, status)
                 VALUES ($1, 1, $2) RETURNING id",
            )
            .bind(format!("lbv{voter:x}{i}"))
            .bind(status)
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO review_vote
                     (review_id, voter_id, revision, kind, reason, disposition, first_kind)
                 VALUES ($1, $2, 1, $3, CASE WHEN $3 = 'revise' THEN 'r' END, $4, $5)",
            )
            .bind(review_id)
            .bind(voter)
            .bind(kind)
            .bind(disposition)
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        }

        let repo = LeaderboardRepository::new(&pool);
        let total = async |since: Option<DateTime<Utc>>| {
            repo.top(Leaderboard::Voters, since, None, 100_000)
                .await
                .unwrap()
                .into_iter()
                .find(|row| row.discord_id == voter)
                .map(|row| row.total)
        };

        assert_eq!(total(None).await, Some(15));
        assert_eq!(total(Some(Utc::now() - Duration::days(7))).await, Some(5));
    }

    #[tokio::test]
    async fn vote_accuracy_ranks_a_long_record_above_a_lucky_streak() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let lucky = 970_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        let steady = lucky + 1;
        for (voter, correct, wrong) in [(lucky, 2, 0), (steady, 180, 20)] {
            sqlx::query(
                "INSERT INTO members (discord_id, accurate_verdicts, incorrect_verdicts)
                 VALUES ($1, $2, $3)",
            )
            .bind(voter)
            .bind(correct)
            .bind(wrong)
            .execute(&pool)
            .await
            .unwrap();
        }

        let rows = LeaderboardRepository::new(&pool)
            .top(Leaderboard::VoteAccuracy, None, None, 100_000)
            .await
            .unwrap();
        let find = |voter: i64| rows.iter().position(|row| row.discord_id == voter);
        let steady_row = &rows[find(steady).unwrap()];

        assert!(find(steady) < find(lucky));
        assert_eq!(steady_row.total, 851);
        assert_eq!(steady_row.correct_votes, Some(180));
        assert_eq!(steady_row.scored_votes, Some(200));
    }

    #[tokio::test]
    async fn tied_totals_rank_the_lower_discord_id_first() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let first = 980_000_000_000_000_000 + Utc::now().timestamp_subsec_nanos() as i64;
        for voter in [first + 1, first] {
            sqlx::query(
                "INSERT INTO members (discord_id, accurate_verdicts, incorrect_verdicts)
                 VALUES ($1, 7, 3)",
            )
            .bind(voter)
            .execute(&pool)
            .await
            .unwrap();
        }

        let rows = LeaderboardRepository::new(&pool)
            .top(Leaderboard::VoteAccuracy, None, None, 100_000)
            .await
            .unwrap();
        let position = |voter: i64| rows.iter().position(|row| row.discord_id == voter);

        assert_eq!(position(first).map(|p| p + 1), position(first + 1));
    }

    #[test]
    fn request_codes_match_reqlog() {
        assert_eq!(PERSONAL_KEY, reqlog::KeyKind::Personal.code());
        assert_eq!(DEVELOPER_KEY, reqlog::KeyKind::Developer.code());
        assert_eq!(CALLER_LIMIT, reqlog::Cause::CallerLimit.code());
        assert_eq!(AUTH, reqlog::Cause::Auth.code());
    }

    #[tokio::test]
    async fn every_board_query_runs() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = LeaderboardRepository::new(&pool);
        for board in Leaderboard::ALL {
            repo.top(board, None, None, i64::MAX).await.unwrap();
            repo.top(board, Some(Utc::now()), Some("sniper"), 10)
                .await
                .unwrap();
        }
    }
}
