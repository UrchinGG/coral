use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use serde_json::Value;

use database::{
    AccountRepository, CacheRepository, CommunityYear, Coverage, DiscordUsernameCacheRepository,
    Leaderboard, LeaderboardRepository, MemberRepository, ReviewRulesRepository, WrappedRepository,
    YearWindow,
};

use super::YEAR;
use super::bedwars::bedwars_year;
use super::stats::{
    BedwarsAccount, RankLine, Slide, WrappedStats, milestones, rank_line, rank_of, top_percent,
};
use crate::framework::Data;
use crate::utils::resolve_username_or_fetch;

const TTL: Duration = Duration::from_secs(3600);
const TOP_COUNT: usize = 3;
const UNKNOWN_USER: &str = "Unknown user";

const BOARDS: [(Leaderboard, &str); 5] = [
    (Leaderboard::Taggers, "taggers"),
    (Leaderboard::Requesters, "requesters"),
    (Leaderboard::Voters, "voters"),
    (Leaderboard::AcceptedReviews, "review submitters"),
    (Leaderboard::StaffResolutions, "staff reviewers"),
];

pub struct Shared {
    rankings: Vec<(&'static str, Vec<(i64, i64)>)>,
    community: CommunityYear,
    top_taggers: Vec<String>,
    top_voters: Vec<String>,
    coverage: Coverage,
}

type ImageKey = (u64, Slide, usize);

#[derive(Default)]
pub struct WrappedCache {
    users: Mutex<HashMap<u64, (Arc<WrappedStats>, Instant)>>,
    shared: tokio::sync::Mutex<Option<(Arc<Shared>, Instant)>>,
    images: Mutex<HashMap<ImageKey, Arc<Vec<u8>>>>,
}

impl WrappedCache {
    pub fn cached_stats(&self, target: u64) -> Option<Arc<WrappedStats>> {
        let users = self.users.lock().unwrap();
        users
            .get(&target)
            .filter(|(_, at)| at.elapsed() < TTL)
            .map(|(stats, _)| stats.clone())
    }

    pub async fn stats(&self, data: &Data, target: u64, name: String) -> Result<Arc<WrappedStats>> {
        if let Some(stats) = self.cached_stats(target) {
            return Ok(stats);
        }
        let shared = self.shared(data).await?;
        let stats = Arc::new(collect(data, target, name, &shared).await?);
        self.evict_expired();
        self.images
            .lock()
            .unwrap()
            .retain(|(user, _, _), _| *user != target);
        self.users
            .lock()
            .unwrap()
            .insert(target, (stats.clone(), Instant::now()));
        Ok(stats)
    }

    pub fn image(&self, key: ImageKey) -> Option<Arc<Vec<u8>>> {
        self.images.lock().unwrap().get(&key).cloned()
    }

    pub fn put_image(&self, key: ImageKey, png: Vec<u8>) -> Arc<Vec<u8>> {
        let png = Arc::new(png);
        self.images.lock().unwrap().insert(key, png.clone());
        png
    }

    fn evict_expired(&self) {
        let mut users = self.users.lock().unwrap();
        let expired: Vec<u64> = users
            .iter()
            .filter(|(_, (_, at))| at.elapsed() >= TTL)
            .map(|(id, _)| *id)
            .collect();
        for id in &expired {
            users.remove(id);
        }
        drop(users);
        self.images
            .lock()
            .unwrap()
            .retain(|(user, _, _), _| !expired.contains(user));
    }

    async fn shared(&self, data: &Data) -> Result<Arc<Shared>> {
        let mut slot = self.shared.lock().await;
        if let Some((shared, at)) = slot.as_ref()
            && at.elapsed() < TTL
        {
            return Ok(shared.clone());
        }
        let shared = Arc::new(compute_shared(data).await?);
        *slot = Some((shared.clone(), Instant::now()));
        Ok(shared)
    }
}

async fn compute_shared(data: &Data) -> Result<Shared> {
    let pool = data.db.pool();
    let window = YearWindow::year(YEAR);
    let rules = ReviewRulesRepository::new(pool).current().await?;
    let boards = LeaderboardRepository::new(pool);
    let wrapped = WrappedRepository::new(pool);

    let mut rankings = Vec::new();
    for (board, noun) in BOARDS {
        rankings.push((noun, boards.ranking(board, window.start, window.end).await?));
    }
    rankings.push((
        "correct voters",
        wrapped.correct_vote_ranking(window, &rules).await?,
    ));

    let top_ids = |noun: &str| -> Vec<i64> {
        rankings
            .iter()
            .find(|(n, _)| *n == noun)
            .map(|(_, rows)| rows.iter().take(TOP_COUNT).map(|(id, _)| *id).collect())
            .unwrap_or_default()
    };
    let (tagger_ids, voter_ids) = (top_ids("taggers"), top_ids("voters"));
    let all_ids: Vec<i64> = tagger_ids.iter().chain(&voter_ids).copied().collect();
    let names = DiscordUsernameCacheRepository::new(pool)
        .get_many(&all_ids)
        .await?;
    let name_of = |ids: &[i64]| -> Vec<String> {
        ids.iter()
            .map(|id| {
                names
                    .get(id)
                    .map(|n| n.username.clone())
                    .unwrap_or_else(|| UNKNOWN_USER.to_string())
            })
            .collect()
    };

    Ok(Shared {
        top_taggers: name_of(&tagger_ids),
        top_voters: name_of(&voter_ids),
        community: wrapped.community(window).await?,
        coverage: wrapped.coverage().await?,
        rankings,
    })
}

async fn collect(data: &Data, target: u64, name: String, shared: &Shared) -> Result<WrappedStats> {
    let pool = data.db.pool();
    let window = YearWindow::year(YEAR);
    let id = target as i64;
    let rules = ReviewRulesRepository::new(pool).current().await?;
    let wrapped = WrappedRepository::new(pool);
    let member = MemberRepository::new(pool).get_by_discord_id(id).await?;

    let ranks = shared
        .rankings
        .iter()
        .filter_map(|(noun, rows)| {
            let (rank, of) = rank_of(rows, id)?;
            Some(RankLine {
                text: rank_line(rank, of, noun),
                top_percent: top_percent(rank, of),
            })
        })
        .collect();

    let mut s = WrappedStats {
        name,
        window,
        tags: wrapped.tags(id, window).await?,
        reviews: wrapped.reviews(id, window, &rules).await?,
        lookups: wrapped.lookups(id, window).await?,
        standing: wrapped.standing_reached(id, window, &rules).await?,
        action_times: wrapped.action_times(id, window).await?,
        biggest_catch: biggest_catch(data, id, window).await?,
        bedwars: bedwars_accounts(
            data,
            id,
            member.as_ref().and_then(|m| m.uuid.clone()),
            window,
        )
        .await?,
        ranks,
        milestones: Vec::new(),
        join_years: member
            .as_ref()
            .map(|m| (Utc::now() - m.join_date).num_days() / 365)
            .unwrap_or(0),
        community: shared.community.clone(),
        top_taggers: shared.top_taggers.clone(),
        top_voters: shared.top_voters.clone(),
        coverage: shared.coverage.clone(),
    };
    s.milestones = milestones(&s);
    Ok(s)
}

async fn biggest_catch(data: &Data, id: i64, window: YearWindow) -> Result<Option<(String, u32)>> {
    let wrapped = WrappedRepository::new(data.db.pool());
    let candidates = wrapped.catch_candidates(id, window).await?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let best = wrapped
        .catch_experience(&candidates)
        .await?
        .into_iter()
        .max_by_key(|(_, exp)| *exp);
    let Some((uuid, exp)) = best else {
        return Ok(None);
    };
    let star = hypixel::calculate_level(exp.max(0) as u64) as u32;
    let name = resolve_username_or_fetch(&uuid, data).await.unwrap_or(uuid);
    Ok(Some((name, star)))
}

async fn bedwars_accounts(
    data: &Data,
    id: i64,
    primary: Option<String>,
    window: YearWindow,
) -> Result<Vec<BedwarsAccount>> {
    let mut uuids: Vec<String> = primary.into_iter().collect();
    for uuid in AccountRepository::new(data.db.pool())
        .list_uuids(id)
        .await?
    {
        if !uuids.contains(&uuid) {
            uuids.push(uuid);
        }
    }
    let mut accounts = Vec::new();
    for uuid in uuids {
        let name = resolve_username_or_fetch(&uuid, data)
            .await
            .unwrap_or_else(|| uuid.clone());
        let year = bedwars_for(data, &uuid, window).await?;
        accounts.push(BedwarsAccount { uuid, name, year });
    }
    Ok(accounts)
}

async fn bedwars_for(
    data: &Data,
    uuid: &str,
    window: YearWindow,
) -> Result<Option<super::bedwars::BedwarsYear>> {
    let cache = CacheRepository::new(data.db.pool());
    let end = Utc::now().min(window.end);
    let before_start = cache
        .list_snapshot_timestamps(uuid, Some(window.start), None)
        .await?;
    let (before, before_at) = match before_start.last() {
        Some(at) => (cache.get_snapshot_at(uuid, window.start).await?, *at),
        None => {
            let inside = cache
                .list_snapshot_timestamps(uuid, Some(end), Some(window.start))
                .await?;
            let Some(first) = inside.first() else {
                return Ok(None);
            };
            (cache.get_snapshot_at(uuid, *first).await?, *first)
        }
    };
    let after = cache.get_snapshot_at(uuid, end).await?;
    Ok(bedwars_year(
        &before.unwrap_or(Value::Null),
        before_at,
        &after.unwrap_or(Value::Null),
        end,
    ))
}
