use chrono::{DateTime, Datelike, NaiveDate, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::ReviewRules;
use crate::blacklist::{COUNTS_AS_NEW_TAG, tag_ends_sql};
use crate::leaderboards::{AUTH, CALLER_LIMIT, DEVELOPER_KEY, PERSONAL_KEY};

pub const CHEATER_TAG_TYPES: [&str; 4] = [
    "sniper",
    "blatant_cheater",
    "closet_cheater",
    "confirmed_cheater",
];

const UTC: &str = "'UTC'";
pub const DAYS_IN_GRID: usize = 366;

fn utc_year_start(year: i32) -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(year, 1, 1)
        .expect("valid year")
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct YearWindow {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl YearWindow {
    pub fn year(year: i32) -> Self {
        Self {
            start: utc_year_start(year),
            end: utc_year_start(year + 1),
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
    pub by_day: Vec<i64>,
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
    pub votes_by_month: [i64; 12],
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
    pub player_views_since: Option<DateTime<Utc>>,
}

fn scored_votes_sql(bonus_weight: i64) -> String {
    format!(
        "WITH v AS (
             SELECT rv.voter_id, r.id AS review_id, r.resolved_at, r.staff_resolved,
                    rv.kind = CASE r.status WHEN 'accepted' THEN 'accept' ELSE 'reject' END
                        AND COALESCE(rv.first_kind, rv.kind) = rv.kind AS correct,
                    rv.kind = CASE r.status WHEN 'accepted' THEN 'reject' ELSE 'accept' END AS wrong,
                    rv.after_dispute
             FROM review_vote rv JOIN review r ON r.id = rv.review_id
             WHERE rv.disposition = 'active' AND r.status IN ('accepted', 'rejected')
               AND r.resolved_at IS NOT NULL
         ),
         split AS (
             SELECT review_id, bool_or(wrong) AS split
             FROM v GROUP BY review_id
         ),
         scored AS (
             SELECT v.voter_id, v.resolved_at, v.correct, v.wrong, v.review_id,
                    CASE WHEN NOT v.correct THEN 0
                         WHEN v.staff_resolved AND s.split AND NOT v.after_dispute THEN 1 + {bonus_weight}
                         ELSE 1 END AS points
             FROM v JOIN split s USING (review_id)
         )"
    )
}

const VOTE_TABLE_SINCE: &str = "'2026-10-13T00:00:00Z'::timestamptz";

fn legacy_votes_sql(bonus_weight: i64, start: &str, end: &str) -> String {
    format!(
        "{}, legacy AS (
             SELECT m.discord_id AS voter_id,
                    GREATEST(m.accurate_verdicts - COUNT(s.review_id) FILTER (WHERE s.correct), 0)
                        AS correct,
                    GREATEST(m.incorrect_verdicts - COUNT(s.review_id) FILTER (WHERE s.wrong), 0)
                        AS wrong
             FROM members m LEFT JOIN scored s ON s.voter_id = m.discord_id
             WHERE {start} < {VOTE_TABLE_SINCE} AND {end} >= {VOTE_TABLE_SINCE}
             GROUP BY m.discord_id, m.accurate_verdicts, m.incorrect_verdicts
         )",
        scored_votes_sql(bonus_weight),
    )
}

fn placed_filter(author: &str) -> String {
    format!("{author} AND e.kind = 'tag_set' AND {COUNTS_AS_NEW_TAG}")
}

fn utc_part(part: &str, column: &str) -> String {
    format!("EXTRACT({part} FROM {column} AT TIME ZONE {UTC})::int")
}

pub struct WrappedRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> WrappedRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn tags(&self, author: i64, w: YearWindow) -> Result<TagYear, sqlx::Error> {
        let rows_fut = async {
            sqlx::query_as::<_, (Option<String>, i32, i32, DateTime<Utc>)>(&format!(
                "SELECT e.tag_type, {}, {}, e.ts FROM player_events e
                 WHERE {} AND e.ts >= $2 AND e.ts < $3
                 ORDER BY e.ts",
                utc_part("MONTH", "e.ts"),
                utc_part("DOW", "e.ts"),
                placed_filter("e.author = $1"),
            ))
            .bind(author)
            .bind(w.start)
            .bind(w.end)
            .fetch_all(self.pool)
            .await
        };

        let active_fut = async {
            sqlx::query_as::<_, (i64,)>(&format!(
                "{} SELECT COUNT(*) FILTER (WHERE state = 'active') FROM ends",
                tag_ends_sql("e.author = $1", "$2", "$3"),
            ))
            .bind(author)
            .bind(w.start)
            .bind(w.end)
            .fetch_one(self.pool)
            .await
        };

        let lifetime_fut = async {
            sqlx::query_as::<_, (i64, i64)>(&format!(
                "SELECT COUNT(*) FILTER (WHERE e.ts < $2), COUNT(*) FILTER (WHERE e.ts < $3)
                 FROM player_events e WHERE {}",
                placed_filter("e.author = $1"),
            ))
            .bind(author)
            .bind(w.start)
            .bind(w.end)
            .fetch_one(self.pool)
            .await
        };

        let (rows, (active,), (lifetime_before, lifetime_after)) =
            tokio::try_join!(rows_fut, active_fut, lifetime_fut)?;

        let jan_first = NaiveDate::from_ymd_opt(w.start.year(), 1, 1).unwrap_or_default();
        let mut year = TagYear {
            placed: rows.len() as i64,
            active,
            by_day: vec![0; DAYS_IN_GRID],
            first_at: rows.first().map(|row| row.3),
            lifetime_before,
            lifetime_after,
            ..TagYear::default()
        };
        for (tag_type, month, weekday, ts) in rows {
            let day = (ts.date_naive() - jan_first).num_days();
            if let Some(slot) = usize::try_from(day)
                .ok()
                .and_then(|d| year.by_day.get_mut(d))
            {
                *slot += 1;
            }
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
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT DISTINCT ON (e.uuid) e.uuid, e.tag_type FROM player_events e
             WHERE e.author = $1 AND e.kind = 'tag_set' AND e.ts >= $2 AND e.ts < $3
               AND e.tag_type = ANY($4)
               AND (e.expires_at IS NULL OR e.expires_at > NOW())
               AND NOT EXISTS (
                   SELECT 1 FROM player_events l
                   WHERE l.uuid = e.uuid AND l.tag_type = e.tag_type
                     AND l.kind IN ('tag_set', 'tag_clear') AND (l.ts, l.id) > (e.ts, e.id))
             ORDER BY e.uuid, e.ts DESC",
        )
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .bind(CHEATER_TAG_TYPES.as_slice())
        .fetch_all(self.pool)
        .await
    }

    pub async fn tagged_players(
        &self,
        author: i64,
        w: YearWindow,
    ) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(&format!(
            "SELECT DISTINCT e.uuid FROM player_events e
             WHERE {} AND e.ts >= $2 AND e.ts < $3
             ORDER BY e.uuid",
            placed_filter("e.author = $1"),
        ))
        .bind(author)
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await
    }

    pub async fn snapshot_checks(
        &self,
        uuids: &[String],
        w: YearWindow,
        limit: i64,
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        sqlx::query_as(
            "SELECT s.uuid, COUNT(*) FROM unnest($1::text[]) AS t(uuid)
             JOIN player_snapshots s ON s.uuid = t.uuid
             WHERE s.timestamp >= $2 AND s.timestamp < $3
               AND s.source IS DISTINCT FROM 'migration'
             GROUP BY s.uuid
             ORDER BY COUNT(*) DESC, s.uuid
             LIMIT $4",
        )
        .bind(uuids)
        .bind(w.start)
        .bind(w.end)
        .bind(limit)
        .fetch_all(self.pool)
        .await
    }

    pub async fn player_views(
        &self,
        uuids: &[String],
        w: YearWindow,
        limit: i64,
    ) -> Result<Vec<(String, i64)>, sqlx::Error> {
        let players: Vec<Uuid> = uuids
            .iter()
            .filter_map(|uuid| Uuid::parse_str(uuid).ok())
            .collect();
        let rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT player, SUM(requests)::bigint FROM api_player_day
             WHERE player = ANY($1) AND day >= $2 AND day < $3
             GROUP BY player
             ORDER BY SUM(requests) DESC, player
             LIMIT $4",
        )
        .bind(&players)
        .bind(w.start.date_naive())
        .bind(w.end.date_naive())
        .bind(limit)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(player, views)| (player.simple().to_string(), views))
            .collect())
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
        let submitted_fut = sqlx::query_as::<_, (i64, i64, i64, Option<DateTime<Utc>>)>(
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
        .fetch_one(self.pool);

        let votes_fut = sqlx::query_as::<_, (i64, Option<DateTime<Utc>>)>(
            "SELECT COUNT(DISTINCT review_id), MIN(cast_at) FROM review_vote
             WHERE voter_id = $1 AND disposition <> 'voided' AND cast_at >= $2 AND cast_at < $3",
        )
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool);

        let scored_fut = async {
            sqlx::query_as::<_, (i64, i64, i64, i64)>(&format!(
                "{} SELECT
                     (SELECT COUNT(*) FILTER (WHERE correct) FROM scored
                      WHERE voter_id = $1 AND resolved_at >= $2 AND resolved_at < $3),
                     (SELECT COUNT(*) FILTER (WHERE wrong) FROM scored
                      WHERE voter_id = $1 AND resolved_at >= $2 AND resolved_at < $3),
                     COALESCE((SELECT correct FROM legacy WHERE voter_id = $1), 0),
                     COALESCE((SELECT wrong FROM legacy WHERE voter_id = $1), 0)",
                legacy_votes_sql(rules.bonus_weight, "$2", "$3"),
            ))
            .bind(discord_id)
            .bind(w.start)
            .bind(w.end)
            .fetch_one(self.pool)
            .await
        };

        let monthly_fut = async {
            sqlx::query_as::<_, (i32, i64)>(&format!(
                "SELECT {}, COUNT(DISTINCT review_id) FROM review_vote
                 WHERE voter_id = $1 AND disposition <> 'voided' AND cast_at >= $2 AND cast_at < $3
                 GROUP BY 1",
                utc_part("MONTH", "cast_at"),
            ))
            .bind(discord_id)
            .bind(w.start)
            .bind(w.end)
            .fetch_all(self.pool)
            .await
        };

        let evidence_fut = sqlx::query_as::<_, (i64,)>(
            "SELECT COUNT(*) FROM review_evidence
             WHERE added_by = $1 AND added_at >= $2 AND added_at < $3",
        )
        .bind(discord_id)
        .bind(w.start)
        .bind(w.end)
        .fetch_one(self.pool);

        let (
            (submitted, accepted, rejected, first_review_at),
            (votes_cast, first_vote_at),
            (correct, incorrect, legacy_correct, legacy_wrong),
            monthly,
            (evidence_added,),
        ) = tokio::try_join!(
            submitted_fut,
            votes_fut,
            scored_fut,
            monthly_fut,
            evidence_fut
        )?;

        let mut votes_by_month = [0; 12];
        for (month, votes) in monthly {
            votes_by_month[(month - 1) as usize] += votes;
        }

        let legacy = legacy_correct + legacy_wrong;
        Ok(ReviewYear {
            submitted,
            accepted,
            rejected,
            votes_cast: votes_cast + legacy,
            correct: correct + legacy_correct,
            incorrect: incorrect + legacy_wrong,
            evidence_added,
            first_review_at,
            first_vote_at: first_vote_at.filter(|_| legacy == 0),
            votes_by_month,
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
            utc_part("MONTH", "c.hour"),
            utc_part("DOW", "c.hour"),
            utc_part("HOUR", "c.hour"),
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
        let reviewer_fut = sqlx::query_scalar::<_, DateTime<Utc>>(
            "SELECT resolved_at FROM review
             WHERE submitter_id = $1 AND status = 'accepted' AND resolved_at IS NOT NULL
             ORDER BY resolved_at, id OFFSET $2 LIMIT 1",
        )
        .bind(discord_id)
        .bind(rules.vote_grant_approvals.max(1) - 1)
        .fetch_optional(self.pool);

        let trusted_fut = async {
            sqlx::query_scalar::<_, DateTime<Utc>>(&format!(
                "{}, base AS (
                     SELECT COALESCE((SELECT correct FROM legacy WHERE voter_id = $1), 0) AS points
                 ),
                 running AS (
                     SELECT resolved_at,
                            SUM(points) OVER (ORDER BY resolved_at, review_id) AS total
                     FROM scored WHERE voter_id = $1
                 )
                 SELECT r.resolved_at FROM running r, base b
                 WHERE b.points + r.total >= $2 AND b.points < $2
                 ORDER BY r.resolved_at LIMIT 1",
                legacy_votes_sql(rules.bonus_weight, "'-infinity'", "'infinity'"),
            ))
            .bind(discord_id)
            .bind(rules.tag_grant_correct)
            .fetch_optional(self.pool)
            .await
        };

        let (reviewer_at, trusted_at) = tokio::try_join!(reviewer_fut, trusted_fut)?;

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
            "{} SELECT voter_id, SUM(n)::bigint FROM (
                 SELECT voter_id, COUNT(*) AS n FROM scored
                 WHERE correct AND resolved_at >= $1 AND resolved_at < $2
                 GROUP BY voter_id
                 UNION ALL
                 SELECT voter_id, correct FROM legacy
             ) t
             GROUP BY voter_id HAVING SUM(n) > 0 ORDER BY 2 DESC",
            legacy_votes_sql(rules.bonus_weight, "$1", "$2"),
        ))
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await
    }

    pub async fn voter_ranking(&self, w: YearWindow) -> Result<Vec<(i64, i64)>, sqlx::Error> {
        sqlx::query_as(&format!(
            "{} SELECT voter_id, SUM(n)::bigint FROM (
                 SELECT voter_id, COUNT(DISTINCT review_id) AS n FROM review_vote
                 WHERE disposition <> 'voided' AND cast_at >= $1 AND cast_at < $2
                 GROUP BY voter_id
                 UNION ALL
                 SELECT voter_id, correct + wrong FROM legacy
             ) t
             GROUP BY voter_id HAVING SUM(n) > 0 ORDER BY 2 DESC",
            legacy_votes_sql(0, "$1", "$2"),
        ))
        .bind(w.start)
        .bind(w.end)
        .fetch_all(self.pool)
        .await
    }

    pub async fn community(&self, w: YearWindow) -> Result<CommunityYear, sqlx::Error> {
        let by_type_fut = async {
            sqlx::query_as::<_, (String, i64)>(&format!(
                "SELECT COALESCE(e.tag_type, ''), COUNT(*) FROM player_events e
                 WHERE {} AND e.ts >= $1 AND e.ts < $2
                 GROUP BY 1 ORDER BY 2 DESC, 1",
                placed_filter("TRUE"),
            ))
            .bind(w.start)
            .bind(w.end)
            .fetch_all(self.pool)
            .await
        };

        let totals_fut = async {
            sqlx::query_as::<_, (i64, i64, i64)>(&format!(
                "{} SELECT
                     (SELECT COUNT(*) FROM review WHERE status IN ('accepted', 'rejected')
                        AND resolved_at >= $1 AND resolved_at < $2),
                     (SELECT COUNT(*) FROM (SELECT DISTINCT review_id, voter_id FROM review_vote
                        WHERE disposition <> 'voided' AND cast_at >= $1 AND cast_at < $2) d)
                     + (SELECT COALESCE(SUM(correct + wrong), 0) FROM legacy)::bigint,
                     (SELECT COALESCE(SUM(requests), 0)::bigint FROM api_caller_hour
                        WHERE hour >= $1 AND hour < $2 AND cause NOT IN ({CALLER_LIMIT}, {AUTH}))",
                legacy_votes_sql(0, "$1", "$2"),
            ))
            .bind(w.start)
            .bind(w.end)
            .fetch_one(self.pool)
            .await
        };

        let (mut by_type, (reviews_resolved, votes_cast, requests)) =
            tokio::try_join!(by_type_fut, totals_fut)?;
        by_type.retain(|(t, _)| !t.is_empty());

        Ok(CommunityYear {
            tags_placed: by_type.iter().map(|(_, n)| n).sum(),
            reviews_resolved,
            votes_cast,
            requests,
            by_type,
        })
    }

    pub async fn coverage(&self) -> Result<Coverage, sqlx::Error> {
        type Since = Option<DateTime<Utc>>;
        let (reviews_since, lookups_since, player_views_since): (Since, Since, Since) =
            sqlx::query_as(
                "SELECT (SELECT MIN(created_at) FROM review WHERE status <> 'draft'),
                    (SELECT MIN(hour) FROM api_caller_hour),
                    (SELECT since FROM api_coverage WHERE feature = 'player_views')",
            )
            .fetch_one(self.pool)
            .await?;
        Ok(Coverage {
            reviews_since,
            lookups_since,
            player_views_since,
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

    fn player(seed: i64, name: &str) -> String {
        let hash = name
            .bytes()
            .fold(0u64, |h, b| h.wrapping_mul(31).wrapping_add(b as u64));
        format!("{:016x}{hash:016x}", seed as u64)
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
        assert_eq!(w.start, at("2026-01-01T00:00:00Z"));
        assert_eq!(w.end, at("2027-01-01T00:00:00Z"));
    }

    #[tokio::test]
    async fn tags_after_window_end_are_excluded() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(960_000_000_000_000_000);
        place(
            &pool,
            &player(author, "a"),
            author,
            "sniper",
            "2026-06-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &player(author, "b"),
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
            &player(author, "a"),
            author,
            "sniper",
            "2026-03-05T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &player(author, "b"),
            author,
            "sniper",
            "2026-03-06T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &player(author, "c"),
            author,
            "caution",
            "2026-07-01T12:00:00Z",
            false,
        )
        .await;
        clear(
            &pool,
            &player(author, "c"),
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
        assert_eq!(tags.by_day.len(), 366);
        assert_eq!(
            (tags.by_day[63], tags.by_day[64], tags.by_day[181]),
            (1, 1, 1)
        );
        assert_eq!(tags.by_day.iter().sum::<i64>(), 3);
    }

    #[tokio::test]
    async fn catch_candidates_keep_hidden_and_skip_inactive_and_noncheater() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(962_000_000_000_000_000);
        let id = |s: &str| player(author, s);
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
        let mut expected = vec![
            (id("good"), "blatant_cheater".to_string()),
            (id("hide"), "sniper".to_string()),
        ];
        expected.sort();
        assert_eq!(uuids, expected);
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
        assert_eq!(year.votes_by_month[7], 3);
        assert_eq!(year.votes_by_month.iter().sum::<i64>(), 3);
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
    async fn switched_and_late_votes_score_as_the_bot_scores_them() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let base = unique(965_000_000_000_000_000);
        let (steady, wrong, switched, late) = (base, base + 1, base + 2, base + 3);
        let resolved = "2026-06-02T12:00:00Z";
        let id = review(
            &pool,
            base + 9,
            "accepted",
            "2026-06-01T00:00:00Z",
            Some(resolved),
        )
        .await;
        sqlx::query("UPDATE review SET staff_resolved = TRUE WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        for (voter, kind, first, after_dispute) in [
            (steady, "accept", "accept", false),
            (wrong, "reject", "reject", false),
            (switched, "accept", "reject", false),
            (late, "accept", "accept", true),
        ] {
            vote(&pool, id, voter, kind, "active", "2026-06-01T10:00:00Z").await;
            sqlx::query(
                "UPDATE review_vote SET first_kind = $3, after_dispute = $4
                 WHERE review_id = $1 AND voter_id = $2",
            )
            .bind(id)
            .bind(voter)
            .bind(first)
            .bind(after_dispute)
            .execute(&pool)
            .await
            .unwrap();
        }

        let repo = WrappedRepository::new(&pool);
        let year = YearWindow::year(2026);
        let counts = async |voter| {
            let stats = repo
                .reviews(voter, year, &ReviewRules::DEFAULT)
                .await
                .unwrap();
            (stats.correct, stats.incorrect)
        };
        assert_eq!(counts(steady).await, (1, 0));
        assert_eq!(counts(wrong).await, (0, 1));
        assert_eq!(counts(switched).await, (0, 0));
        assert_eq!(counts(late).await, (1, 0));

        // Two correct votes' worth is only reachable from this one review with the dispute bonus.
        let rules = ReviewRules {
            tag_grant_correct: 2,
            ..ReviewRules::DEFAULT
        };
        let trusted = async |voter| {
            repo.standing_reached(voter, year, &rules)
                .await
                .unwrap()
                .trusted_at
        };
        assert_eq!(trusted(steady).await, Some(at(resolved)));
        assert_eq!(trusted(switched).await, None);
        assert_eq!(trusted(late).await, None);
    }

    #[tokio::test]
    async fn votes_scored_before_the_vote_table_count_in_its_year() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let voter = unique(969_000_000_000_000_000);
        sqlx::query(
            "INSERT INTO members (discord_id, accurate_verdicts, incorrect_verdicts)
             VALUES ($1, 10, 2)",
        )
        .bind(voter)
        .execute(&pool)
        .await
        .unwrap();
        let scored = review(
            &pool,
            voter + 1,
            "accepted",
            "2026-11-01T00:00:00Z",
            Some("2026-11-02T00:00:00Z"),
        )
        .await;
        vote(
            &pool,
            scored,
            voter,
            "accept",
            "active",
            "2026-11-01T10:00:00Z",
        )
        .await;
        let open = review(&pool, voter + 1, "open", "2026-11-01T00:00:00Z", None).await;
        vote(
            &pool,
            open,
            voter,
            "reject",
            "active",
            "2026-11-03T10:00:00Z",
        )
        .await;

        let repo = WrappedRepository::new(&pool);
        let rules = ReviewRules::DEFAULT;
        let this_year = YearWindow::year(2026);
        let year = repo.reviews(voter, this_year, &rules).await.unwrap();
        assert_eq!(year.votes_cast, 13);
        assert_eq!(year.correct, 10);
        assert_eq!(year.incorrect, 2);
        assert_eq!(year.first_vote_at, None);
        let next_year = repo
            .reviews(voter, YearWindow::year(2027), &rules)
            .await
            .unwrap();
        assert_eq!(next_year.votes_cast, 0);
        assert_eq!(next_year.correct, 0);

        let find = |rows: Vec<(i64, i64)>| rows.into_iter().find(|r| r.0 == voter).map(|r| r.1);
        assert_eq!(find(repo.voter_ranking(this_year).await.unwrap()), Some(13));
        assert_eq!(
            find(repo.correct_vote_ranking(this_year, &rules).await.unwrap()),
            Some(10)
        );
        assert_eq!(
            find(repo.voter_ranking(YearWindow::year(2027)).await.unwrap()),
            None
        );

        let trusted_at = async |needed: i64| {
            let rules = ReviewRules {
                tag_grant_correct: needed,
                ..ReviewRules::DEFAULT
            };
            repo.standing_reached(voter, this_year, &rules)
                .await
                .unwrap()
                .trusted_at
        };
        assert_eq!(trusted_at(5).await, None);
        assert_eq!(trusted_at(10).await, Some(at("2026-11-02T00:00:00Z")));
        assert_eq!(trusted_at(11).await, None);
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
        let (a, b) = (player(seed, "a"), player(seed, "b"));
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
    async fn tagged_players_keep_hidden_and_skip_other_years() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(969_000_000_000_000_000);
        let id = |s: &str| player(author, s);
        place(
            &pool,
            &id("a"),
            author,
            "sniper",
            "2026-05-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &id("a"),
            author,
            "sniper",
            "2026-05-02T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &id("b"),
            author,
            "sniper",
            "2026-05-01T12:00:00Z",
            true,
        )
        .await;
        place(
            &pool,
            &id("c"),
            author,
            "caution",
            "2026-05-01T12:00:00Z",
            false,
        )
        .await;
        place(
            &pool,
            &id("d"),
            author,
            "sniper",
            "2025-05-01T12:00:00Z",
            false,
        )
        .await;
        let players = WrappedRepository::new(&pool)
            .tagged_players(author, YearWindow::year(2026))
            .await
            .unwrap();
        let mut expected = vec![id("a"), id("b"), id("c")];
        expected.sort();
        assert_eq!(players, expected);
    }

    #[tokio::test]
    async fn tagged_players_keep_tags_hidden_after_an_edit() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let author = unique(971_000_000_000_000_000);
        let id = |s: &str| player(author, s);
        place(
            &pool,
            &id("x"),
            author,
            "sniper",
            "2026-03-01T12:00:00Z",
            false,
        )
        .await;
        clear(&pool, &id("x"), author, "sniper", "2026-05-01T12:00:00Z").await;
        place(
            &pool,
            &id("x"),
            author,
            "sniper",
            "2026-05-01T12:00:00Z",
            true,
        )
        .await;
        place(
            &pool,
            &id("y"),
            author,
            "sniper",
            "2026-03-01T12:00:00Z",
            false,
        )
        .await;
        let players = WrappedRepository::new(&pool)
            .tagged_players(author, YearWindow::year(2026))
            .await
            .unwrap();
        let mut expected = vec![id("x"), id("y")];
        expected.sort();
        assert_eq!(players, expected);
    }

    #[tokio::test]
    async fn snapshot_checks_count_non_migration_rows_in_the_window() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let seed = unique(970_000_000_000_000_000);
        let (a, b) = (player(seed, "a"), player(seed, "b"));
        for (uuid, ts, source) in [
            (&a, "2026-03-01T00:00:00Z", Some("api")),
            (&a, "2026-04-01T00:00:00Z", None),
            (&a, "2026-05-01T00:00:00Z", Some("migration")),
            (&a, "2025-05-01T00:00:00Z", None),
            (&b, "2026-06-01T00:00:00Z", None),
        ] {
            sqlx::query(
                "INSERT INTO player_snapshots (uuid, timestamp, source, is_baseline, data)
                 VALUES ($1, $2, $3, FALSE, '{}')",
            )
            .bind(uuid)
            .bind(at(ts))
            .bind(source)
            .execute(&pool)
            .await
            .unwrap();
        }
        let rows = WrappedRepository::new(&pool)
            .snapshot_checks(
                &[a.clone(), b.clone(), "nobody".into()],
                YearWindow::year(2026),
                5,
            )
            .await
            .unwrap();
        assert_eq!(rows, vec![(a, 2), (b, 1)]);
    }

    #[tokio::test]
    async fn player_views_sum_counted_days_in_the_window() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let (a, b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for (player, day, requests) in [
            (a, "2026-02-01", 4),
            (a, "2026-11-30", 6),
            (a, "2025-12-30", 100),
            (b, "2026-07-04", 3),
        ] {
            sqlx::query(
                "INSERT INTO api_player_day (day, player, requests) VALUES ($1::date, $2, $3)",
            )
            .bind(day)
            .bind(player)
            .bind(requests)
            .execute(&pool)
            .await
            .unwrap();
        }
        let (a, b) = (a.simple().to_string(), b.simple().to_string());
        let rows = WrappedRepository::new(&pool)
            .player_views(
                &[a.clone(), b.clone(), "not-a-uuid".into()],
                YearWindow::year(2026),
                5,
            )
            .await
            .unwrap();
        assert_eq!(rows, vec![(a, 10), (b, 3)]);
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
        repo.tagged_players(1, w).await.unwrap();
        repo.snapshot_checks(&["x".into()], w, 5).await.unwrap();
        repo.player_views(&["x".into()], w, 5).await.unwrap();
    }
}
