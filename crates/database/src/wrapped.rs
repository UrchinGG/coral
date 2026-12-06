use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::ReviewRules;
use crate::blacklist::{COUNTS_AS_NEW_TAG, tag_ends_sql};
use crate::leaderboards::{AUTH, CALLER_LIMIT, DEVELOPER_KEY, PERSONAL_KEY};
use crate::periods::yearly_reset;

pub const CHEATER_TAG_TYPES: [&str; 4] = [
    "sniper",
    "blatant_cheater",
    "closet_cheater",
    "confirmed_cheater",
];

const EASTERN: &str = "'America/New_York'";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct YearWindow {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl YearWindow {
    pub fn year(year: i32) -> Self {
        Self {
            start: yearly_reset(year),
            end: yearly_reset(year + 1),
        }
    }

    pub fn contains(&self, at: DateTime<Utc>) -> bool {
        at >= self.start && at < self.end
    }
}

#[derive(Debug, Clone, Default)]
pub struct TagYear {
    pub placed: i64,
    pub active: i64,
    pub by_type: Vec<(String, i64)>,
    pub by_month: [i64; 12],
    pub by_weekday: [i64; 7],
    pub first_at: Option<DateTime<Utc>>,
    pub lifetime_before: i64,
    pub lifetime_after: i64,
}

#[derive(Debug, Clone, Default)]
pub struct ReviewYear {
    pub submitted: i64,
    pub accepted: i64,
    pub rejected: i64,
    pub votes_cast: i64,
    pub correct: i64,
    pub incorrect: i64,
    pub evidence_added: i64,
    pub first_review_at: Option<DateTime<Utc>>,
    pub first_vote_at: Option<DateTime<Utc>>,
}

impl ReviewYear {
    pub fn is_empty(&self) -> bool {
        self.submitted == 0 && self.votes_cast == 0 && self.evidence_added == 0
    }
}

#[derive(Debug, Clone, Default)]
pub struct LookupYear {
    pub total: i64,
    pub by_month: [i64; 12],
    pub by_weekday: [i64; 7],
    pub by_hour: [i64; 24],
}

#[derive(Debug, Clone, Default)]
pub struct StandingReached {
    pub reviewer_at: Option<DateTime<Utc>>,
    pub trusted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct CommunityYear {
    pub tags_placed: i64,
    pub reviews_resolved: i64,
    pub votes_cast: i64,
    pub requests: i64,
    pub by_type: Vec<(String, i64)>,
}

#[derive(Debug, Clone, Default)]
pub struct Coverage {
    pub reviews_since: Option<DateTime<Utc>>,
    pub lookups_since: Option<DateTime<Utc>>,
}

fn scored_votes_sql(bonus_weight: i64) -> String {
    format!(
        "WITH v AS (
             SELECT rv.voter_id, r.id AS review_id, r.resolved_at, r.staff_resolved,
                    rv.kind = CASE r.status WHEN 'accepted' THEN 'accept' ELSE 'reject' END AS correct,
                    rv.kind = CASE r.status WHEN 'accepted' THEN 'reject' ELSE 'accept' END AS wrong
             FROM review_vote rv JOIN review r ON r.id = rv.review_id
             WHERE rv.disposition = 'active' AND r.status IN ('accepted', 'rejected')
               AND r.resolved_at IS NOT NULL
         ),
         split AS (
             SELECT review_id, bool_or(correct) AND bool_or(wrong) AS split
             FROM v GROUP BY review_id
         ),
         scored AS (
             SELECT v.voter_id, v.resolved_at, v.correct, v.wrong, v.review_id,
                    CASE WHEN NOT v.correct THEN 0
                         WHEN v.staff_resolved AND s.split THEN 1 + {bonus_weight}
                         ELSE 1 END AS points
             FROM v JOIN split s USING (review_id)
         )"
    )
}

fn placed_filter(author: &str) -> String {
    format!("{author} AND e.kind = 'tag_set' AND {COUNTS_AS_NEW_TAG}")
}

fn eastern_part(part: &str, column: &str) -> String {
    format!("EXTRACT({part} FROM {column} AT TIME ZONE {EASTERN})::int")
}

pub struct WrappedRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> WrappedRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn tags(&self, author: i64, w: YearWindow) -> Result<TagYear, sqlx::Error> {
        let rows: Vec<(Option<String>, i32, i32, DateTime<Utc>)> = sqlx::query_as(&format!(
            "SELECT e.tag_type, {}, {}, e.ts FROM player_events e
             WHERE {} AND e.ts >= $2 AND e.ts < $3
             ORDER BY e.ts",
            eastern_part("MONTH", "e.ts"),
            eastern_part("DOW", "e.ts"),
            placed_filter("e.author = $1"),
        ))
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await?;

        let (active,): (i64,) = sqlx::query_as(&format!(
            "{} SELECT COUNT(*) FILTER (WHERE state = 'active') FROM ends",
            tag_ends_sql("e.author = $1", "$2", "$3"),
        ))
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        let (lifetime_before, lifetime_after): (i64, i64) = sqlx::query_as(&format!(
            "SELECT COUNT(*) FILTER (WHERE e.ts < $2), COUNT(*) FILTER (WHERE e.ts < $3)
             FROM player_events e WHERE {}",
            placed_filter("e.author = $1"),
        ))
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        let mut year = TagYear {
            placed: rows.len() as i64,
            active,
            first_at: rows.first().map(|row| row.3),
            lifetime_before,
            lifetime_after,
            ..TagYear::default()
        };
        for (tag_type, month, weekday, _) in rows {
            year.by_month[(month - 1) as usize] += 1;
            year.by_weekday[weekday as usize] += 1;
            let tag_type = tag_type.unwrap_or_default();
            match year.by_type.iter_mut().find(|(t, _)| *t == tag_type) {
                Some((_, count)) => *count += 1,
                None => year.by_type.push((tag_type, 1)),
            }
        }
        year.by_type
            .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(year)
    }

    pub async fn catch_candidates(
        &self,
        author: i64,
        w: YearWindow,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT DISTINCT e.uuid FROM player_events e
             WHERE e.author = $1 AND e.kind = 'tag_set' AND e.ts >= $2 AND e.ts < $3
               AND e.tag_type = ANY($4) AND NOT COALESCE(e.hide_username, FALSE)
               AND (e.expires_at IS NULL OR e.expires_at > NOW())
               AND NOT EXISTS (
                   SELECT 1 FROM player_events l
                   WHERE l.uuid = e.uuid AND l.tag_type = e.tag_type
                     AND l.kind IN ('tag_set', 'tag_clear') AND (l.ts, l.id) > (e.ts, e.id))
             ORDER BY e.uuid",
        )
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .bind(CHEATER_TAG_TYPES.as_slice())
        .fetch_all(self.pool)
        .await
    }

    pub async fn catch_experience(
        &self,
        uuids: &[String],
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT uuid, experience FROM (
                 SELECT DISTINCT ON (uuid) uuid,
                        (data->'stats'->'Bedwars'->>'Experience')::numeric::bigint AS experience
                 FROM player_snapshots
                 WHERE uuid = ANY($1) AND is_baseline
                 ORDER BY uuid, timestamp DESC
             ) latest WHERE experience IS NOT NULL",
        )
        .bind(uuids)
        .fetch_all(self.pool)
        .await
    }

    pub async fn reviews(
        &self,
        discord_id: i64,
        w: YearWindow,
        rules: &ReviewRules,
    ) -> Result<ReviewYear, sqlx::Error> {
        let (submitted, accepted, rejected, first_review_at): (
            i64,
            i64,
            i64,
            Option<DateTime<Utc>>,
        ) = sqlx::query_as(
            "SELECT
                 COUNT(*) FILTER (WHERE status <> 'draft' AND created_at >= $2 AND created_at < $3),
                 COUNT(*) FILTER (WHERE status = 'accepted' AND resolved_at >= $2 AND resolved_at < $3),
                 COUNT(*) FILTER (WHERE status = 'rejected' AND resolved_at >= $2 AND resolved_at < $3),
                 MIN(created_at) FILTER (WHERE status <> 'draft' AND created_at >= $2 AND created_at < $3)
             FROM review WHERE submitter_id = $1",
        )
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        let (votes_cast, first_vote_at): (i64, Option<DateTime<Utc>>) = sqlx::query_as(
            "SELECT COUNT(DISTINCT review_id), MIN(cast_at) FROM review_vote
             WHERE voter_id = $1 AND disposition <> 'voided' AND cast_at >= $2 AND cast_at < $3",
        )
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        let (correct, incorrect): (i64, i64) = sqlx::query_as(&format!(
            "{} SELECT COUNT(*) FILTER (WHERE correct), COUNT(*) FILTER (WHERE wrong)
             FROM scored WHERE voter_id = $1 AND resolved_at >= $2 AND resolved_at < $3",
            scored_votes_sql(rules.bonus_weight),
        ))
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        let (evidence_added,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM review_evidence
             WHERE added_by = $1 AND added_at >= $2 AND added_at < $3",
        )
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        Ok(ReviewYear {
            submitted,
            accepted,
            rejected,
            votes_cast,
            correct,
            incorrect,
            evidence_added,
            first_review_at,
            first_vote_at,
        })
    }

    pub async fn lookups(&self, discord_id: i64, w: YearWindow) -> Result<LookupYear, sqlx::Error> {
        let rows: Vec<(i32, i32, i32, i64)> = sqlx::query_as(&format!(
            "SELECT {}, {}, {}, SUM(c.requests)::bigint FROM api_caller_hour c
             JOIN members m ON m.id = c.member_id
             WHERE m.discord_id = $1 AND c.hour >= $2 AND c.hour < $3
               AND c.key_kind IN ({PERSONAL_KEY}, {DEVELOPER_KEY})
               AND c.cause NOT IN ({CALLER_LIMIT}, {AUTH})
             GROUP BY 1, 2, 3",
            eastern_part("MONTH", "c.hour"),
            eastern_part("DOW", "c.hour"),
            eastern_part("HOUR", "c.hour"),
        ))
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await?;
        let mut year = LookupYear::default();
        for (month, weekday, hour, requests) in rows {
            year.total += requests;
            year.by_month[(month - 1) as usize] += requests;
            year.by_weekday[weekday as usize] += requests;
            year.by_hour[hour as usize] += requests;
        }
        Ok(year)
    }

    pub async fn action_times(
        &self,
        discord_id: i64,
        w: YearWindow,
    ) -> Result<Vec<DateTime<Utc>>, sqlx::Error> {
        sqlx::query_scalar(&format!(
            "SELECT e.ts FROM player_events e WHERE {} AND e.ts >= $2 AND e.ts < $3
             UNION ALL
             SELECT cast_at FROM review_vote
             WHERE voter_id = $1 AND disposition <> 'voided' AND cast_at >= $2 AND cast_at < $3
             UNION ALL
             SELECT added_at FROM review_evidence
             WHERE added_by = $1 AND added_at >= $2 AND added_at < $3",
            placed_filter("e.author = $1"),
        ))
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await
    }

    pub async fn standing_reached(
        &self,
        discord_id: i64,
        w: YearWindow,
        rules: &ReviewRules,
    ) -> Result<StandingReached, sqlx::Error> {
        let reviewer_at: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT resolved_at FROM review
             WHERE submitter_id = $1 AND status = 'accepted' AND resolved_at IS NOT NULL
             ORDER BY resolved_at, id OFFSET $2 LIMIT 1",
        )
        .bind(discord_id)
        .bind(rules.vote_grant_approvals.max(1) - 1)
        .fetch_optional(self.pool)
        .await?;

        let trusted_at: Option<DateTime<Utc>> = sqlx::query_scalar(&format!(
            "{} , running AS (
                 SELECT resolved_at,
                        SUM(points) OVER (ORDER BY resolved_at, review_id) AS total
                 FROM scored WHERE voter_id = $1
             )
             SELECT resolved_at FROM running WHERE total >= $2
             ORDER BY resolved_at LIMIT 1",
            scored_votes_sql(rules.bonus_weight),
        ))
        .bind(discord_id)
        .bind(rules.tag_grant_correct)
        .fetch_optional(self.pool)
        .await?;

        Ok(StandingReached {
            reviewer_at: reviewer_at.filter(|at| w.contains(*at)),
            trusted_at: trusted_at.filter(|at| w.contains(*at)),
        })
    }

    pub async fn correct_vote_ranking(
        &self,
        w: YearWindow,
        rules: &ReviewRules,
    ) -> Result<Vec<(i64, i64)>, sqlx::Error> {
        sqlx::query_as(&format!(
            "{} SELECT voter_id, COUNT(*) FROM scored
             WHERE correct AND resolved_at >= $1 AND resolved_at < $2
             GROUP BY voter_id ORDER BY 2 DESC",
            scored_votes_sql(rules.bonus_weight),
        ))
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await
    }

    pub async fn community(&self, w: YearWindow) -> Result<CommunityYear, sqlx::Error> {
        let mut by_type: Vec<(String, i64)> = sqlx::query_as(&format!(
            "SELECT COALESCE(e.tag_type, ''), COUNT(*) FROM player_events e
             WHERE {} AND e.ts >= $1 AND e.ts < $2
             GROUP BY 1 ORDER BY 2 DESC, 1",
            placed_filter("TRUE"),
        ))
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await?;
        by_type.retain(|(t, _)| !t.is_empty());

        let (reviews_resolved, votes_cast, requests): (i64, i64, i64) = sqlx::query_as(&format!(
            "SELECT
                 (SELECT COUNT(*) FROM review WHERE status IN ('accepted', 'rejected')
                    AND resolved_at >= $1 AND resolved_at < $2),
                 (SELECT COUNT(*) FROM (SELECT DISTINCT review_id, voter_id FROM review_vote
                    WHERE disposition <> 'voided' AND cast_at >= $1 AND cast_at < $2) d),
                 (SELECT COALESCE(SUM(requests), 0)::bigint FROM api_caller_hour
                    WHERE hour >= $1 AND hour < $2 AND cause NOT IN ({CALLER_LIMIT}, {AUTH}))"
        ))
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool)
        .await?;

        Ok(CommunityYear {
            tags_placed: by_type.iter().map(|(_, n)| n).sum(),
            reviews_resolved,
            votes_cast,
            requests,
            by_type,
        })
    }

    pub async fn coverage(&self) -> Result<Coverage, sqlx::Error> {
        let (reviews_since, lookups_since): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) =
            sqlx::query_as(
                "SELECT (SELECT MIN(created_at) FROM review WHERE status <> 'draft'),
                        (SELECT MIN(hour) FROM api_caller_hour)",
            )
            .fetch_one(self.pool)
            .await?;
        Ok(Coverage {
            reviews_since,
            lookups_since,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use sqlx::PgPool;

    use super::*;
    use crate::{Leaderboard, LeaderboardRepository, ReviewRules};

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        PgPool::connect(&std::env::var("DATABASE_URL").ok()?)
            .await
            .ok()
    }

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn unique(base: i64) -> i64 {
        base + Utc::now().timestamp_subsec_nanos() as i64
    }

    async fn place(pool: &PgPool, uuid: &str, author: i64, tag_type: &str, ts: &str, hide: bool) {
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, tag_type, reason, author, ts, hide_username)
             VALUES ($1, 'tag_set', $2, 'r', $3, $4, $5)",
        )
        .bind(uuid)
        .bind(tag_type)
        .bind(author)
        .bind(at(ts))
        .bind(hide)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn clear(pool: &PgPool, uuid: &str, author: i64, tag_type: &str, ts: &str) {
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, tag_type, author, ts)
             VALUES ($1, 'tag_clear', $2, $3, $4)",
        )
        .bind(uuid)
        .bind(tag_type)
        .bind(author)
        .bind(at(ts))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn review(
        pool: &PgPool,
        submitter: i64,
        status: &str,
        created: &str,
        resolved: Option<&str>,
    ) -> i64 {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO review (player_uuid, submitter_id, status, created_at, resolved_at)
             VALUES (md5(random()::text)::varchar(32), $1, $2, $3, $4) RETURNING id",
        )
        .bind(submitter)
        .bind(status)
        .bind(at(created))
        .bind(resolved.map(at))
        .fetch_one(pool)
        .await
        .unwrap();
        id
    }

    async fn vote(
        pool: &PgPool,
        review_id: i64,
        voter: i64,
        kind: &str,
        disposition: &str,
        ts: &str,
    ) {
        sqlx::query(
            "INSERT INTO review_vote (review_id, voter_id, revision, kind, disposition, cast_at)
             VALUES ($1, $2, 1, $3, $4, $5)",
        )
        .bind(review_id)
        .bind(voter)
        .bind(kind)
        .bind(disposition)
        .bind(at(ts))
        .execute(pool)
        .await
        .unwrap();
    }

    #[test]
    fn year_window_spans_the_yearly_boundaries() {
        let w = YearWindow::year(2026);
        assert_eq!(w.start, at("2026-01-01T14:30:00Z"));
        assert_eq!(w.end, at("2027-01-01T14:30:00Z"));
    }

    #[tokio::test]
    async fn tags_after_window_end_are_excluded() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(960_000_000_000_000_000);
        place(
            &pool,
            &format!("w{author:x}a"),
            author,
            "sniper",
            "2026-06-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &format!("w{author:x}b"),
            author,
            "sniper",
            "2027-01-02T12:00:00Z",
            false,
        )
        .await;
        let tags = WrappedRepository::new(&pool)
            .tags(author, YearWindow::year(2026))
            .await
            .unwrap();
        assert_eq!(tags.placed, 1);
        assert_eq!(tags.active, 1);
        assert_eq!(tags.lifetime_after, 1);
    }

    #[tokio::test]
    async fn tag_year_counts_types_months_and_active() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(961_000_000_000_000_000);
        place(
            &pool,
            &format!("w{author:x}a"),
            author,
            "sniper",
            "2026-03-05T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &format!("w{author:x}b"),
            author,
            "sniper",
            "2026-03-06T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &format!("w{author:x}c"),
            author,
            "caution",
            "2026-07-01T12:00:00Z",
            false,
        )
        .await;
        clear(
            &pool,
            &format!("w{author:x}c"),
            author,
            "caution",
            "2026-07-02T12:00:00Z",
        )
        .await;
        let tags = WrappedRepository::new(&pool)
            .tags(author, YearWindow::year(2026))
            .await
            .unwrap();
        assert_eq!(tags.placed, 3);
        assert_eq!(tags.active, 2);
        assert!(tags.by_type.contains(&("sniper".to_string(), 2)));
        assert_eq!(tags.by_month[2], 2);
        assert_eq!(tags.by_month[6], 1);
        assert_eq!(tags.first_at, Some(at("2026-03-05T12:00:00Z")));
    }

    #[tokio::test]
    async fn catch_candidates_skip_hidden_inactive_and_noncheater() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(962_000_000_000_000_000);
        let id = |s: &str| format!("w{author:x}{s}");
        place(
            &pool,
            &id("good"),
            author,
            "blatant_cheater",
            "2026-04-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &id("caut"),
            author,
            "caution",
            "2026-04-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &id("hide"),
            author,
            "sniper",
            "2026-04-01T12:00:00Z",
            true,
        )
        .await;
        place(
            &pool,
            &id("gone"),
            author,
            "closet_cheater",
            "2026-04-01T12:00:00Z",
            false,
        )
        .await;
        clear(
            &pool,
            &id("gone"),
            author,
            "closet_cheater",
            "2026-04-02T12:00:00Z",
        )
        .await;
        let uuids = WrappedRepository::new(&pool)
            .catch_candidates(author, YearWindow::year(2026))
            .await
            .unwrap();
        assert_eq!(uuids, vec![id("good")]);
    }

    #[tokio::test]
    async fn review_year_recomputes_vote_accuracy() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let voter = unique(963_000_000_000_000_000);
        let submitter = voter + 1;
        let accepted = review(
            &pool,
            submitter,
            "accepted",
            "2026-08-01T00:00:00Z",
            Some("2026-08-02T00:00:00Z"),
        )
        .await;
        let rejected = review(
            &pool,
            submitter,
            "rejected",
            "2026-08-01T00:00:00Z",
            Some("2026-08-03T00:00:00Z"),
        )
        .await;
        let voided = review(
            &pool,
            submitter,
            "accepted",
            "2026-08-01T00:00:00Z",
            Some("2026-08-03T00:00:00Z"),
        )
        .await;
        vote(
            &pool,
            accepted,
            voter,
            "accept",
            "active",
            "2026-08-01T10:00:00Z",
        )
        .await;
        vote(
            &pool,
            rejected,
            voter,
            "accept",
            "active",
            "2026-08-01T10:00:00Z",
        )
        .await;
        vote(
            &pool,
            voided,
            voter,
            "accept",
            "voided",
            "2026-08-01T10:00:00Z",
        )
        .await;
        vote(
            &pool,
            voided,
            voter,
            "reject",
            "superseded",
            "2026-08-01T09:00:00Z",
        )
        .await;
        let year = WrappedRepository::new(&pool)
            .reviews(voter, YearWindow::year(2026), &ReviewRules::DEFAULT)
            .await
            .unwrap();
        assert_eq!(year.correct, 1);
        assert_eq!(year.incorrect, 1);
        assert_eq!(year.votes_cast, 3);
        assert_eq!(year.first_vote_at, Some(at("2026-08-01T09:00:00Z")));
        let sub = WrappedRepository::new(&pool)
            .reviews(submitter, YearWindow::year(2026), &ReviewRules::DEFAULT)
            .await
            .unwrap();
        assert_eq!((sub.submitted, sub.accepted, sub.rejected), (3, 2, 1));
    }

    #[tokio::test]
    async fn grandfathered_member_gets_no_standing_milestone() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let discord_id = unique(964_000_000_000_000_000);
        sqlx::query(
            "INSERT INTO members (discord_id, vote_granted, tag_granted) VALUES ($1, TRUE, TRUE)",
        )
        .bind(discord_id)
        .execute(&pool)
        .await
        .unwrap();
        let reached = WrappedRepository::new(&pool)
            .standing_reached(discord_id, YearWindow::year(2026), &ReviewRules::DEFAULT)
            .await
            .unwrap();
        assert_eq!(reached.reviewer_at, None);
        assert_eq!(reached.trusted_at, None);
    }

    #[tokio::test]
    async fn reviewer_reached_dated_by_fifth_accepted_review() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let submitter = unique(965_000_000_000_000_000);
        for day in 1..=6 {
            let resolved = format!("2026-05-{day:02}T12:00:00Z");
            review(
                &pool,
                submitter,
                "accepted",
                "2026-04-01T00:00:00Z",
                Some(&resolved),
            )
            .await;
        }
        let reached = WrappedRepository::new(&pool)
            .standing_reached(submitter, YearWindow::year(2026), &ReviewRules::DEFAULT)
            .await
            .unwrap();
        assert_eq!(reached.reviewer_at, Some(at("2026-05-05T12:00:00Z")));
        assert_eq!(reached.trusted_at, None);
    }

    #[tokio::test]
    async fn trusted_reached_when_correct_votes_cross_threshold() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let voter = unique(966_000_000_000_000_000);
        let rules = ReviewRules {
            tag_grant_correct: 2,
            ..ReviewRules::DEFAULT
        };
        for day in 1..=3 {
            let resolved = format!("2026-06-{day:02}T12:00:00Z");
            let id = review(
                &pool,
                voter + 1,
                "accepted",
                "2026-05-01T00:00:00Z",
                Some(&resolved),
            )
            .await;
            vote(&pool, id, voter, "accept", "active", "2026-05-01T10:00:00Z").await;
        }
        let reached = WrappedRepository::new(&pool)
            .standing_reached(voter, YearWindow::year(2026), &rules)
            .await
            .unwrap();
        assert_eq!(reached.trusted_at, Some(at("2026-06-02T12:00:00Z")));
    }

    #[tokio::test]
    async fn ranking_respects_until() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let voter = unique(967_000_000_000_000_000);
        let a = review(&pool, voter + 1, "open", "2026-05-01T00:00:00Z", None).await;
        let b = review(&pool, voter + 2, "open", "2026-05-01T00:00:00Z", None).await;
        vote(&pool, a, voter, "accept", "active", "2026-05-01T10:00:00Z").await;
        vote(&pool, b, voter, "accept", "active", "2027-01-02T10:00:00Z").await;
        let w = YearWindow::year(2026);
        let rows = LeaderboardRepository::new(&pool)
            .ranking(Leaderboard::Voters, w.start, w.end)
            .await
            .unwrap();
        assert_eq!(rows.iter().find(|r| r.0 == voter).map(|r| r.1), Some(1));
        for board in Leaderboard::ALL {
            if board != Leaderboard::CorrectVotes {
                LeaderboardRepository::new(&pool)
                    .ranking(board, w.start, w.end)
                    .await
                    .unwrap();
            }
        }
    }

    #[tokio::test]
    async fn catch_experience_reads_latest_baseline() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let seed = unique(968_000_000_000_000_000);
        let (a, b) = (format!("wa{seed:x}"), format!("wb{seed:x}"));
        for (uuid, exp, ts) in [
            (&a, 1000, "2026-02-01T00:00:00Z"),
            (&a, 5000, "2026-09-01T00:00:00Z"),
            (&b, 9000, "2026-03-01T00:00:00Z"),
        ] {
            sqlx::query(
                "INSERT INTO player_snapshots (uuid, timestamp, is_baseline, data)
                 VALUES ($1, $2, TRUE, jsonb_build_object('stats',
                     jsonb_build_object('Bedwars', jsonb_build_object('Experience', $3::bigint))))",
            )
            .bind(uuid)
            .bind(at(ts))
            .bind(exp)
            .execute(&pool)
            .await
            .unwrap();
        }
        let mut rows = WrappedRepository::new(&pool)
            .catch_experience(&[a.clone(), b.clone(), "missing".into()])
            .await
            .unwrap();
        rows.sort();
        assert_eq!(rows, vec![(a, 5000), (b, 9000)]);
    }

    #[tokio::test]
    async fn every_wrapped_query_runs() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let repo = WrappedRepository::new(&pool);
        let w = YearWindow::year(2026);
        let rules = ReviewRules::DEFAULT;
        repo.lookups(1, w).await.unwrap();
        repo.action_times(1, w).await.unwrap();
        repo.correct_vote_ranking(w, &rules).await.unwrap();
        repo.community(w).await.unwrap();
        repo.coverage().await.unwrap();
    }
}
