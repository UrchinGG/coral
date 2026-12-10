use std::collections::BTreeMap;

use chrono::{DateTime, TimeDelta, Utc};
use sqlx::PgPool;

use crate::blacklist::COUNTS_AS_NEW_TAG;

const SECONDS_PER_HOUR: i64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TagSource {
    Api,
    Bot,
    Dashboard,
    Other,
    Untracked,
}

impl TagSource {
    pub const TRACKED: [Self; 4] = [Self::Api, Self::Bot, Self::Dashboard, Self::Other];

    pub fn from_column(source: Option<&str>) -> Self {
        match source {
            None => Self::Untracked,
            Some("coral-api") => Self::Api,
            Some("coral-bot") => Self::Bot,
            Some("coral-admin") => Self::Dashboard,
            Some(_) => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Api => "API",
            Self::Bot => "Bot",
            Self::Dashboard => "Dashboard",
            Self::Other => "Other",
            Self::Untracked => "Before tracking",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddedTag {
    pub ts: DateTime<Utc>,
    pub source: TagSource,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UntrackedEstimate {
    pub tags: i64,
    pub dashboard: i64,
    pub possibly_api: i64,
    pub not_api: i64,
    pub unknown: i64,
}

pub struct TagSourceRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> TagSourceRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn added_tags(
        &self,
        author: i64,
        since: DateTime<Utc>,
    ) -> Result<Vec<AddedTag>, sqlx::Error> {
        let rows: Vec<(DateTime<Utc>, Option<String>)> = sqlx::query_as(&format!(
            "SELECT e.ts, e.source FROM player_events e
             WHERE e.author = $1 AND e.kind = 'tag_set' AND e.ts >= $2
               AND {COUNTS_AS_NEW_TAG}
             ORDER BY e.ts, e.id"
        ))
        .bind(author)
        .bind(since)
        .fetch_all(self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(ts, source)| AddedTag {
                ts,
                source: TagSource::from_column(source.as_deref()),
            })
            .collect())
    }

    pub async fn estimate_untracked(
        &self,
        author: i64,
        untracked: &[DateTime<Utc>],
    ) -> Result<UntrackedEstimate, sqlx::Error> {
        let Some(&since) = untracked.iter().min() else {
            return Ok(UntrackedEstimate::default());
        };
        let api_posts: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT c.hour, SUM(c.requests)::bigint FROM api_caller_hour c
             JOIN members m ON m.id = c.member_id
             WHERE m.discord_id = $1 AND c.method = 'POST' AND c.route = '/v3/tags'
               AND c.status BETWEEN 200 AND 299
               AND c.hour >= date_trunc('hour', $2::timestamptz)
             GROUP BY c.hour",
        )
        .bind(author)
        .bind(since)
        .fetch_all(self.pool)
        .await?;
        let dashboard_adds: Vec<(DateTime<Utc>, i64)> = sqlx::query_as(
            "SELECT date_trunc('hour', ts), COUNT(*) FROM admin_actions
             WHERE actor = $1 AND action = 'add_tag'
               AND ts >= date_trunc('hour', $2::timestamptz)
             GROUP BY 1",
        )
        .bind(author)
        .bind(since)
        .fetch_all(self.pool)
        .await?;
        let api_counted_from: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT MIN(hour) FROM api_caller_hour")
                .fetch_one(self.pool)
                .await?;
        Ok(estimate_untracked(
            untracked,
            &by_hour(&dashboard_adds),
            &by_hour(&api_posts),
            api_counted_from,
        ))
    }
}

fn hour_of(ts: DateTime<Utc>) -> i64 {
    ts.timestamp().div_euclid(SECONDS_PER_HOUR)
}

fn by_hour(rows: &[(DateTime<Utc>, i64)]) -> BTreeMap<i64, i64> {
    rows.iter()
        .fold(BTreeMap::new(), |mut hours, &(hour, count)| {
            *hours.entry(hour_of(hour)).or_default() += count;
            hours
        })
}

pub fn estimate_untracked(
    untracked: &[DateTime<Utc>],
    dashboard_adds: &BTreeMap<i64, i64>,
    api_posts: &BTreeMap<i64, i64>,
    api_counted_from: Option<DateTime<Utc>>,
) -> UntrackedEstimate {
    let counted_from = api_counted_from.map(hour_of);
    let mut tags_by_hour: BTreeMap<i64, i64> = BTreeMap::new();
    for &ts in untracked {
        *tags_by_hour.entry(hour_of(ts)).or_default() += 1;
    }
    let mut estimate = UntrackedEstimate {
        tags: untracked.len() as i64,
        ..UntrackedEstimate::default()
    };
    for (hour, tags) in tags_by_hour {
        if counted_from.is_none_or(|from| hour < from) {
            estimate.unknown += tags;
            continue;
        }
        let dashboard = tags.min(dashboard_adds.get(&hour).copied().unwrap_or(0));
        let rest = tags - dashboard;
        let possibly_api = rest.min(api_posts.get(&hour).copied().unwrap_or(0));
        estimate.dashboard += dashboard;
        estimate.possibly_api += possibly_api;
        estimate.not_api += rest - possibly_api;
    }
    estimate
}

pub fn busiest_window(sorted: &[DateTime<Utc>], window: TimeDelta) -> usize {
    let mut start = 0;
    let mut busiest = 0;
    for (end, &ts) in sorted.iter().enumerate() {
        while ts - sorted[start] >= window {
            start += 1;
        }
        busiest = busiest.max(end - start + 1);
    }
    busiest
}

pub fn median_gap(sorted: &[DateTime<Utc>]) -> Option<TimeDelta> {
    let mut gaps: Vec<TimeDelta> = sorted.windows(2).map(|pair| pair[1] - pair[0]).collect();
    if gaps.is_empty() {
        return None;
    }
    gaps.sort_unstable();
    Some(gaps[gaps.len() / 2])
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use uuid::Uuid;

    use super::*;
    use crate::Database;
    use crate::blacklist::{AddOutcome, BlacklistRepository};

    fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 2, hour, minute, second)
            .unwrap()
    }

    fn hours(entries: &[(DateTime<Utc>, i64)]) -> BTreeMap<i64, i64> {
        by_hour(entries)
    }

    #[test]
    fn the_writing_service_names_the_source() {
        assert_eq!(TagSource::from_column(Some("coral-api")), TagSource::Api);
        assert_eq!(TagSource::from_column(Some("coral-bot")), TagSource::Bot);
        assert_eq!(
            TagSource::from_column(Some("coral-admin")),
            TagSource::Dashboard
        );
        assert_eq!(
            TagSource::from_column(Some("coral-admin-jobs")),
            TagSource::Other
        );
        assert_eq!(TagSource::from_column(Some("psql")), TagSource::Other);
        assert_eq!(TagSource::from_column(None), TagSource::Untracked);
    }

    #[test]
    fn an_hour_without_api_posts_rules_the_api_out() {
        let untracked = [at(18, 5, 0), at(18, 40, 0)];
        let estimate = estimate_untracked(
            &untracked,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Some(at(0, 0, 0)),
        );
        assert_eq!(
            estimate,
            UntrackedEstimate {
                tags: 2,
                not_api: 2,
                ..UntrackedEstimate::default()
            }
        );
    }

    #[test]
    fn api_posts_cap_how_many_tags_could_be_api() {
        let untracked = [at(18, 5, 0), at(18, 6, 0), at(18, 7, 0), at(19, 0, 0)];
        let posts = hours(&[(at(18, 0, 0), 2), (at(19, 0, 0), 5)]);
        let estimate = estimate_untracked(&untracked, &BTreeMap::new(), &posts, Some(at(0, 0, 0)));
        assert_eq!(
            estimate,
            UntrackedEstimate {
                tags: 4,
                possibly_api: 3,
                not_api: 1,
                ..UntrackedEstimate::default()
            }
        );
    }

    #[test]
    fn dashboard_adds_are_set_aside_before_the_api_is_considered() {
        let untracked = [at(18, 5, 0), at(18, 6, 0)];
        let dashboard = hours(&[(at(18, 0, 0), 1)]);
        let posts = hours(&[(at(18, 0, 0), 4)]);
        let estimate = estimate_untracked(&untracked, &dashboard, &posts, Some(at(0, 0, 0)));
        assert_eq!(
            estimate,
            UntrackedEstimate {
                tags: 2,
                dashboard: 1,
                possibly_api: 1,
                ..UntrackedEstimate::default()
            }
        );
    }

    #[test]
    fn tags_from_before_api_counting_began_stay_unknown() {
        let untracked = [at(3, 0, 0), at(18, 5, 0)];
        let estimate = estimate_untracked(
            &untracked,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Some(at(12, 0, 0)),
        );
        assert_eq!(
            estimate,
            UntrackedEstimate {
                tags: 2,
                not_api: 1,
                unknown: 1,
                ..UntrackedEstimate::default()
            }
        );
        let nothing_counted =
            estimate_untracked(&untracked, &BTreeMap::new(), &BTreeMap::new(), None);
        assert_eq!(nothing_counted.unknown, 2);
    }

    #[test]
    fn the_busiest_window_counts_tags_less_than_the_window_apart() {
        let window = TimeDelta::minutes(10);
        assert_eq!(busiest_window(&[], window), 0);
        assert_eq!(busiest_window(&[at(18, 0, 0)], window), 1);
        let burst = [
            at(18, 0, 0),
            at(18, 0, 4),
            at(18, 0, 8),
            at(18, 9, 59),
            at(18, 10, 0),
            at(19, 0, 0),
        ];
        assert_eq!(busiest_window(&burst, window), 4);
    }

    #[test]
    fn the_median_gap_is_the_middle_spacing() {
        assert_eq!(median_gap(&[at(18, 0, 0)]), None);
        let spaced = [at(18, 0, 0), at(18, 0, 4), at(18, 0, 8), at(18, 30, 0)];
        assert_eq!(median_gap(&spaced), Some(TimeDelta::seconds(4)));
    }

    async fn pools() -> Option<(Database, Database, PgPool)> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        let api = Database::connect_as(&url, "coral-api").await.ok()?;
        let bot = Database::connect_as(&url, "coral-bot").await.ok()?;
        let unnamed = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .ok()?;
        Some((api, bot, unnamed))
    }

    async fn tag(pool: &PgPool, player: &str, author: i64) -> i64 {
        match BlacklistRepository::new(pool)
            .add_event(
                player,
                "sniper",
                "queue sniped",
                false,
                None,
                None,
                Some(author),
                &[],
            )
            .await
            .unwrap()
        {
            AddOutcome::Inserted(id) => id,
            AddOutcome::Conflict(conflict) => panic!("unexpected conflict {conflict:?}"),
        }
    }

    #[tokio::test]
    async fn each_new_tag_carries_the_service_that_added_it() {
        let Some((api, bot, unnamed)) = pools().await else {
            return;
        };
        let author = 7_000_000_000_000_000_000 + (Uuid::new_v4().as_u128() % 1_000_000_000) as i64;
        let players: Vec<String> = (0..3)
            .map(|_| Uuid::new_v4().simple().to_string())
            .collect();

        tag(&unnamed, &players[0], author).await;
        tag(api.pool(), &players[1], author).await;
        let bot_tags = BlacklistRepository::new(bot.pool());
        let original = bot_tags
            .get_event_by_id(tag(bot.pool(), &players[2], author).await)
            .await
            .unwrap()
            .unwrap();
        bot_tags
            .overwrite_event(
                &players[2],
                "sniper",
                "sniper",
                "edited reason",
                false,
                None,
                None,
                Some(author),
                original.author,
                Some(original.ts),
                &[],
                Some(original.id),
            )
            .await
            .unwrap();

        let repo = TagSourceRepository::new(api.pool());
        let tags = repo
            .added_tags(author, Utc::now() - TimeDelta::hours(1))
            .await
            .unwrap();
        let untracked: Vec<_> = tags
            .iter()
            .filter(|tag| tag.source == TagSource::Untracked)
            .map(|tag| tag.ts)
            .collect();
        let estimate = repo.estimate_untracked(author, &untracked).await.unwrap();
        sqlx::query("DELETE FROM player_events WHERE uuid = ANY($1)")
            .bind(&players)
            .execute(api.pool())
            .await
            .unwrap();

        let sources: Vec<TagSource> = tags.iter().map(|tag| tag.source).collect();
        assert_eq!(
            sources,
            vec![TagSource::Untracked, TagSource::Api, TagSource::Bot]
        );
        assert_eq!(estimate.tags, 1);
        assert_eq!(
            estimate.dashboard + estimate.possibly_api + estimate.not_api + estimate.unknown,
            1
        );
    }
}
