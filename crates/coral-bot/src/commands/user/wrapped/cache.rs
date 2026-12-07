use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use futures_util::future::{join_all, try_join_all};
use image::DynamicImage;
use serde_json::Value;
use tokio::sync::{OnceCell, Semaphore};

use database::{
    AccountRepository, CacheRepository, CommunityYear, Coverage, DiscordUsernameCacheRepository,
    Leaderboard, LeaderboardRepository, MemberRepository, ReviewRules, ReviewRulesRepository,
    WrappedRepository, YearWindow,
};

use super::YEAR;
use super::bedwars::{bedwars_span, bedwars_year};
use super::cards::CATCHES_VIEWED_ROWS;
use super::stats::{
    BedwarsAccount, Catch, RankLine, Slide, Viewed, WrappedStats, milestones, rank_line, rank_of,
    top_percent,
};
use crate::framework::{AccessRank, Data};
use crate::utils::resolve_username_or_fetch;

const TTL: Duration = Duration::from_secs(3600);
const ACCESS_TTL: Duration = Duration::from_secs(300);
const TOP_COUNT: usize = 3;
const UNKNOWN_USER: &str = "Unknown user";
const LIST_COUNT: usize = 5;
const FACE_SIZE: u32 = 64;
const FACE_TIMEOUT: Duration = Duration::from_secs(5);
const PRERENDER_CONCURRENCY: usize = 2;

pub struct Shared {
    rules: ReviewRules,
    rankings: Vec<(&'static str, Vec<(i64, i64)>)>,
    community: CommunityYear,
    top_taggers: Vec<String>,
    top_voters: Vec<String>,
    coverage: Coverage,
}

pub type ImageKey = (u64, Slide, usize);
type FaceMap = HashMap<String, DynamicImage>;
type InflightMap<K, V> = Mutex<HashMap<K, Arc<OnceCell<V>>>>;

pub struct WrappedCache {
    users: Mutex<HashMap<u64, (Arc<WrappedStats>, Instant)>>,
    shared: tokio::sync::Mutex<Option<(Arc<Shared>, Instant)>>,
    images: Mutex<HashMap<ImageKey, Arc<Vec<u8>>>>,
    inflight: InflightMap<ImageKey, Arc<Vec<u8>>>,
    faces: Mutex<HashMap<u64, Arc<FaceMap>>>,
    faces_inflight: InflightMap<u64, Arc<FaceMap>>,
    access: Mutex<HashMap<u64, (AccessRank, bool, Instant)>>,
    prerendering: Mutex<HashSet<(u64, usize)>>,
    prerender_limit: Arc<Semaphore>,
}

impl Default for WrappedCache {
    fn default() -> Self {
        Self {
            users: Mutex::new(HashMap::new()),
            shared: tokio::sync::Mutex::new(None),
            images: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            faces: Mutex::new(HashMap::new()),
            faces_inflight: Mutex::new(HashMap::new()),
            access: Mutex::new(HashMap::new()),
            prerendering: Mutex::new(HashSet::new()),
            prerender_limit: Arc::new(Semaphore::new(PRERENDER_CONCURRENCY)),
        }
    }
}

pub struct PrerenderGuard {
    cache: Arc<WrappedCache>,
    key: (u64, usize),
}

impl Drop for PrerenderGuard {
    fn drop(&mut self) {
        self.cache.prerendering.lock().unwrap().remove(&self.key);
    }
}

struct CellGuard<'a, K: Eq + std::hash::Hash + Copy, V> {
    map: &'a Mutex<HashMap<K, Arc<OnceCell<V>>>>,
    key: K,
    cell: Arc<OnceCell<V>>,
}

impl<K: Eq + std::hash::Hash + Copy, V> CellGuard<'_, K, V> {
    fn finish(self) {
        let mut guard = self.map.lock().unwrap();
        if guard
            .get(&self.key)
            .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
        {
            guard.remove(&self.key);
        }
        drop(guard);
    }
}

impl<K: Eq + std::hash::Hash + Copy, V> Drop for CellGuard<'_, K, V> {
    fn drop(&mut self) {
        let mut guard = self.map.lock().unwrap();
        if Arc::strong_count(&self.cell) == 2
            && guard
                .get(&self.key)
                .is_some_and(|c| Arc::ptr_eq(c, &self.cell))
        {
            guard.remove(&self.key);
        }
    }
}

impl WrappedCache {
    pub fn cached_stats(&self, target: u64) -> Option<Arc<WrappedStats>> {
        let users = self.users.lock().unwrap();
        users
            .get(&target)
            .filter(|(_, at)| at.elapsed() < TTL)
            .map(|(stats, _)| stats.clone())
    }

    pub fn is_current_stats(&self, target: u64, stats: &Arc<WrappedStats>) -> bool {
        self.if_current(target, stats, || ()).is_some()
    }

    fn if_current<R>(
        &self,
        target: u64,
        stats: &Arc<WrappedStats>,
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        let users = self.users.lock().unwrap();
        let current = users
            .get(&target)
            .is_some_and(|(current, at)| at.elapsed() < TTL && Arc::ptr_eq(current, stats));
        let result = current.then(f);
        drop(users);
        result
    }

    pub async fn stats(&self, data: &Data, target: u64, name: String) -> Result<Arc<WrappedStats>> {
        if let Some(stats) = self.cached_stats(target) {
            return Ok(stats);
        }
        let shared = self.shared(data).await?;
        let stats = Arc::new(collect(data, target, name, &shared).await?);
        self.evict_expired();
        let mut users = self.users.lock().unwrap();
        self.clear_user_derived(target);
        users.insert(target, (stats.clone(), Instant::now()));
        drop(users);
        Ok(stats)
    }

    pub fn cached_access(&self, user_id: u64) -> Option<(AccessRank, bool)> {
        self.access
            .lock()
            .unwrap()
            .get(&user_id)
            .filter(|(_, _, at)| at.elapsed() < ACCESS_TTL)
            .map(|(rank, in_home_guild, _)| (*rank, *in_home_guild))
    }

    pub fn put_access(&self, user_id: u64, rank: AccessRank, in_home_guild: bool) {
        self.access
            .lock()
            .unwrap()
            .insert(user_id, (rank, in_home_guild, Instant::now()));
    }

    pub fn image(&self, key: ImageKey) -> Option<Arc<Vec<u8>>> {
        self.images.lock().unwrap().get(&key).cloned()
    }

    pub async fn get_or_render_image<F, Fut>(
        &self,
        key: ImageKey,
        stats: &Arc<WrappedStats>,
        render: F,
    ) -> Result<Arc<Vec<u8>>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<u8>>>,
    {
        if let Some(Some(bytes)) = self.if_current(key.0, stats, || self.image(key)) {
            return Ok(bytes);
        }
        let Some(cell) = self.if_current(key.0, stats, || {
            self.inflight
                .lock()
                .unwrap()
                .entry(key)
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        }) else {
            return Ok(Arc::new(render().await?));
        };
        let guard = CellGuard {
            map: &self.inflight,
            key,
            cell,
        };
        let result = guard
            .cell
            .get_or_try_init(|| async {
                if let Some(Some(bytes)) = self.if_current(key.0, stats, || self.image(key)) {
                    return Ok(bytes);
                }
                let bytes = Arc::new(render().await?);
                self.if_current(key.0, stats, || {
                    self.images.lock().unwrap().insert(key, bytes.clone());
                });
                Ok::<_, anyhow::Error>(bytes)
            })
            .await
            .cloned();
        if result.is_ok() {
            guard.finish();
        }
        result
    }

    fn cached_faces(&self, target: u64, stats: &Arc<WrappedStats>) -> Option<Arc<FaceMap>> {
        self.if_current(target, stats, || {
            self.faces.lock().unwrap().get(&target).cloned()
        })
        .flatten()
    }

    fn put_faces(&self, target: u64, stats: &Arc<WrappedStats>, faces: &Arc<FaceMap>) {
        self.if_current(target, stats, || {
            self.faces.lock().unwrap().insert(target, faces.clone());
        });
    }

    pub async fn faces(&self, data: &Data, target: u64, stats: &Arc<WrappedStats>) -> Arc<FaceMap> {
        if let Some(cached) = self.cached_faces(target, stats) {
            return cached;
        }
        if !stats.faces.is_empty() {
            return Arc::new(stats.faces.clone());
        }
        let wanted = face_uuids(stats);
        if wanted.is_empty() {
            let empty = Arc::new(HashMap::new());
            self.put_faces(target, stats, &empty);
            return empty;
        }
        let Some(cell) = self.if_current(target, stats, || {
            self.faces_inflight
                .lock()
                .unwrap()
                .entry(target)
                .or_insert_with(|| Arc::new(OnceCell::new()))
                .clone()
        }) else {
            return Arc::new(fetch_faces(data, wanted).await);
        };
        let guard = CellGuard {
            map: &self.faces_inflight,
            key: target,
            cell,
        };
        let faces = guard
            .cell
            .get_or_init(|| async {
                if let Some(cached) = self.cached_faces(target, stats) {
                    return cached;
                }
                let fetched = Arc::new(fetch_faces(data, wanted).await);
                self.put_faces(target, stats, &fetched);
                fetched
            })
            .await
            .clone();
        guard.finish();
        faces
    }

    pub fn try_begin_prerender(
        self: &Arc<Self>,
        target: u64,
        account: usize,
    ) -> Option<PrerenderGuard> {
        let key = (target, account);
        self.prerendering
            .lock()
            .unwrap()
            .insert(key)
            .then(|| PrerenderGuard {
                cache: self.clone(),
                key,
            })
    }

    pub fn prerender_limit(&self) -> Arc<Semaphore> {
        self.prerender_limit.clone()
    }

    fn clear_user_derived(&self, target: u64) {
        self.images
            .lock()
            .unwrap()
            .retain(|(user, _, _), _| *user != target);
        self.inflight
            .lock()
            .unwrap()
            .retain(|(user, _, _), _| *user != target);
        self.faces.lock().unwrap().remove(&target);
        self.faces_inflight.lock().unwrap().remove(&target);
    }

    fn evict_expired(&self) {
        let mut users = self.users.lock().unwrap();
        let expired: HashSet<u64> = users
            .iter()
            .filter(|(_, (_, at))| at.elapsed() >= TTL)
            .map(|(id, _)| *id)
            .collect();
        for id in &expired {
            users.remove(id);
        }
        if !expired.is_empty() {
            self.images
                .lock()
                .unwrap()
                .retain(|(user, _, _), _| !expired.contains(user));
            self.inflight
                .lock()
                .unwrap()
                .retain(|(user, _, _), _| !expired.contains(user));
            self.faces
                .lock()
                .unwrap()
                .retain(|user, _| !expired.contains(user));
            self.faces_inflight
                .lock()
                .unwrap()
                .retain(|user, _| !expired.contains(user));
        }
        self.access
            .lock()
            .unwrap()
            .retain(|_, (_, _, at)| at.elapsed() < ACCESS_TTL);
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

fn face_uuids(stats: &WrappedStats) -> Vec<String> {
    let mut wanted: Vec<String> = stats.catches.iter().map(|c| c.uuid.clone()).collect();
    for viewed in stats.most_viewed.iter().take(CATCHES_VIEWED_ROWS) {
        if !wanted.contains(&viewed.uuid) {
            wanted.push(viewed.uuid.clone());
        }
    }
    wanted
}

async fn compute_shared(data: &Data) -> Result<Shared> {
    let pool = data.db.pool();
    let window = YearWindow::year(YEAR);
    let boards = LeaderboardRepository::new(pool);
    let wrapped = WrappedRepository::new(pool);

    let rules_and_votes = async {
        let rules = ReviewRulesRepository::new(pool).current().await?;
        let votes = wrapped.correct_vote_ranking(window, &rules).await?;
        Ok((rules, votes))
    };

    let (
        taggers,
        requesters,
        voters,
        accepted_reviews,
        staff_resolutions,
        (rules, correct_voters),
        community,
        coverage,
    ) = tokio::try_join!(
        boards.ranking(Leaderboard::Taggers, window.start, window.end),
        boards.ranking(Leaderboard::Requesters, window.start, window.end),
        boards.ranking(Leaderboard::Voters, window.start, window.end),
        boards.ranking(Leaderboard::AcceptedReviews, window.start, window.end),
        boards.ranking(Leaderboard::StaffResolutions, window.start, window.end),
        rules_and_votes,
        wrapped.community(window),
        wrapped.coverage(),
    )?;

    let rankings = vec![
        ("taggers", taggers),
        ("requesters", requesters),
        ("voters", voters),
        ("review submitters", accepted_reviews),
        ("staff reviewers", staff_resolutions),
        ("correct voters", correct_voters),
    ];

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
        rules,
        top_taggers: name_of(&tagger_ids),
        top_voters: name_of(&voter_ids),
        community,
        coverage,
        rankings,
    })
}

async fn collect(data: &Data, target: u64, name: String, shared: &Shared) -> Result<WrappedStats> {
    let pool = data.db.pool();
    let window = YearWindow::year(YEAR);
    let id = target as i64;
    let wrapped = WrappedRepository::new(pool);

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

    let member_and_bedwars = async {
        let members = MemberRepository::new(pool);
        let accounts = AccountRepository::new(pool);
        let (member, linked) =
            tokio::try_join!(members.get_by_discord_id(id), accounts.list_uuids(id))?;
        let bedwars = bedwars_accounts(
            data,
            member.as_ref().and_then(|m| m.uuid.clone()),
            linked,
            window,
        )
        .await?;
        Ok::<_, anyhow::Error>((member, bedwars))
    };

    let (
        tags,
        reviews,
        lookups,
        standing,
        action_times,
        catches,
        (most_viewed, views_exact),
        (member, bedwars),
    ) = tokio::try_join!(
        async { Ok::<_, anyhow::Error>(wrapped.tags(id, window).await?) },
        async { Ok::<_, anyhow::Error>(wrapped.reviews(id, window, &shared.rules).await?) },
        async { Ok::<_, anyhow::Error>(wrapped.lookups(id, window).await?) },
        async {
            Ok::<_, anyhow::Error>(wrapped.standing_reached(id, window, &shared.rules).await?)
        },
        async { Ok::<_, anyhow::Error>(wrapped.action_times(id, window).await?) },
        catches(data, id, window),
        most_viewed(data, id, window, &shared.coverage),
        member_and_bedwars,
    )?;

    let mut s = WrappedStats {
        name,
        window,
        tags,
        reviews,
        lookups,
        standing,
        action_times,
        catches,
        most_viewed,
        views_exact,
        faces: HashMap::new(),
        bedwars,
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

async fn catches(data: &Data, id: i64, window: YearWindow) -> Result<Vec<Catch>> {
    let wrapped = WrappedRepository::new(data.db.pool());
    let candidates = wrapped.catch_candidates(id, window).await?;
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let uuids: Vec<String> = candidates.iter().map(|(uuid, _)| uuid.clone()).collect();
    let mut ranked = wrapped.catch_experience(&uuids).await?;
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<(String, i64, String)> = ranked
        .into_iter()
        .take(LIST_COUNT)
        .map(|(uuid, exp)| {
            let tag_type = candidates
                .iter()
                .find(|(candidate, _)| *candidate == uuid)
                .map(|(_, tag_type)| tag_type.clone())
                .unwrap_or_default();
            (uuid, exp, tag_type)
        })
        .collect();
    let catches = join_all(top.into_iter().map(|(uuid, exp, tag_type)| async move {
        let name = resolve_username_or_fetch(&uuid, data)
            .await
            .unwrap_or_else(|| uuid.clone());
        Catch {
            star: hypixel::calculate_level(exp.max(0) as u64) as u32,
            uuid,
            name,
            tag_type,
        }
    }))
    .await;
    Ok(catches)
}

async fn most_viewed(
    data: &Data,
    id: i64,
    window: YearWindow,
    coverage: &Coverage,
) -> Result<(Vec<Viewed>, bool)> {
    let wrapped = WrappedRepository::new(data.db.pool());
    let tagged = wrapped.tagged_players(id, window).await?;
    if tagged.is_empty() {
        return Ok((Vec::new(), false));
    }
    let exact = coverage
        .player_views_since
        .is_some_and(|since| since <= window.start);
    let rows = match exact {
        true => {
            wrapped
                .player_views(&tagged, window, LIST_COUNT as i64)
                .await?
        }
        false => {
            wrapped
                .snapshot_checks(&tagged, window, LIST_COUNT as i64)
                .await?
        }
    };
    let viewed = join_all(rows.into_iter().map(|(uuid, count)| async move {
        let name = resolve_username_or_fetch(&uuid, data)
            .await
            .unwrap_or_else(|| uuid.clone());
        Viewed { uuid, name, count }
    }))
    .await;
    Ok((viewed, exact))
}

async fn fetch_faces(data: &Data, uuids: Vec<String>) -> FaceMap {
    let fetches = uuids.into_iter().map(|uuid| async move {
        let png = tokio::time::timeout(
            FACE_TIMEOUT,
            data.skin_provider.fetch_face(&uuid, FACE_SIZE),
        )
        .await
        .ok()
        .flatten()?;
        let face = image::load_from_memory(&png).ok()?;
        Some((uuid, face))
    });
    join_all(fetches).await.into_iter().flatten().collect()
}

async fn bedwars_accounts(
    data: &Data,
    primary: Option<String>,
    linked: Vec<String>,
    window: YearWindow,
) -> Result<Vec<BedwarsAccount>> {
    let mut uuids: Vec<String> = primary.into_iter().collect();
    for uuid in linked {
        if !uuids.contains(&uuid) {
            uuids.push(uuid);
        }
    }
    try_join_all(uuids.into_iter().map(|uuid| async move {
        let (name, year) = tokio::join!(
            resolve_username_or_fetch(&uuid, data),
            bedwars_for(data, &uuid, window),
        );
        Ok(BedwarsAccount {
            name: name.unwrap_or_else(|| uuid.clone()),
            uuid,
            year: year?,
        })
    }))
    .await
}

async fn bedwars_for(
    data: &Data,
    uuid: &str,
    window: YearWindow,
) -> Result<Option<super::bedwars::BedwarsYear>> {
    let cache = CacheRepository::new(data.db.pool());
    let end = Utc::now().min(window.end);
    let last_before = cache
        .list_snapshot_timestamps(uuid, Some(window.start), None)
        .await?
        .last()
        .copied();
    let inside = cache
        .list_snapshot_timestamps(
            uuid,
            Some(end),
            Some(window.start - chrono::Duration::milliseconds(1)),
        )
        .await?;
    let Some((before_at, after_at)) = bedwars_span(last_before, &inside) else {
        return Ok(None);
    };
    let before = cache.get_snapshot_at(uuid, before_at).await?;
    let after = cache.get_snapshot_at(uuid, after_at).await?;
    Ok(bedwars_year(
        &before.unwrap_or(Value::Null),
        before_at,
        &after.unwrap_or(Value::Null),
        after_at,
        end,
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn seed_user(cache: &WrappedCache, user: u64) -> Arc<WrappedStats> {
        let stats = Arc::new(WrappedStats::default());
        cache
            .users
            .lock()
            .unwrap()
            .insert(user, (stats.clone(), Instant::now()));
        stats
    }

    #[test]
    fn access_cache_hits_and_evicts_expired() {
        let cache = WrappedCache::default();
        assert_eq!(cache.cached_access(42), None);
        cache.put_access(42, AccessRank::Moderator, true);
        assert_eq!(cache.cached_access(42), Some((AccessRank::Moderator, true)));

        cache.access.lock().unwrap().insert(
            42,
            (
                AccessRank::Moderator,
                true,
                Instant::now() - ACCESS_TTL - Duration::from_secs(1),
            ),
        );
        assert_eq!(cache.cached_access(42), None);
        cache.evict_expired();
        assert!(!cache.access.lock().unwrap().contains_key(&42));
    }

    #[tokio::test]
    async fn inflight_image_renders_are_deduplicated() {
        let cache = Arc::new(WrappedCache::default());
        let stats = seed_user(&cache, 7);
        let calls = Arc::new(AtomicUsize::new(0));
        let key = (7, Slide::Tagging, 0);

        let (a, b) = tokio::join!(
            cache.get_or_render_image(key, &stats, {
                let calls = calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(vec![1, 2, 3])
                }
            }),
            cache.get_or_render_image(key, &stats, {
                let calls = calls.clone();
                move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(vec![4, 5, 6])
                }
            }),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(cache.image(key).as_deref(), Some(&vec![1, 2, 3]));
        assert!(cache.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stale_stats_render_does_not_clobber_cache() {
        let cache = WrappedCache::default();
        let old = seed_user(&cache, 9);
        let _new = seed_user(&cache, 9);
        let key = (9, Slide::Lookups, 0);

        let rendered = cache
            .get_or_render_image(key, &old, || async { Ok(vec![9, 9]) })
            .await
            .unwrap();
        assert_eq!(rendered.as_slice(), &[9, 9]);
        assert!(cache.image(key).is_none());
    }

    #[tokio::test]
    async fn finished_render_releases_inflight_cell() {
        let cache = WrappedCache::default();
        let stats = seed_user(&cache, 3);
        let key = (3, Slide::Tagging, 0);

        let bytes = cache
            .get_or_render_image(key, &stats, || async { Ok(vec![1]) })
            .await
            .unwrap();
        assert_eq!(Arc::strong_count(&bytes), 2);
        cache.images.lock().unwrap().clear();
        assert_eq!(Arc::strong_count(&bytes), 1);
    }

    #[tokio::test]
    async fn failed_render_keeps_cell_for_waiters() {
        let cache = WrappedCache::default();
        let stats = seed_user(&cache, 4);
        let calls = Arc::new(AtomicUsize::new(0));
        let key = (4, Slide::Reviews, 0);

        let render = |fail: bool, ms: u64| {
            let calls = calls.clone();
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                match fail {
                    true => Err(anyhow::anyhow!("boom")),
                    false => Ok(vec![4]),
                }
            }
        };
        let (a, b, c) = tokio::join!(
            cache.get_or_render_image(key, &stats, render(true, 10)),
            cache.get_or_render_image(key, &stats, render(false, 50)),
            async {
                tokio::time::sleep(Duration::from_millis(25)).await;
                cache
                    .get_or_render_image(key, &stats, render(false, 0))
                    .await
            },
        );
        assert!(a.is_err());
        assert!(Arc::ptr_eq(&b.unwrap(), &c.unwrap()));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(cache.inflight.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stale_stats_render_is_not_shared_with_current() {
        let cache = WrappedCache::default();
        let old = seed_user(&cache, 5);
        let new = seed_user(&cache, 5);
        let key = (5, Slide::Community, 0);

        let (stale, current) = tokio::join!(
            cache.get_or_render_image(key, &old, || async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(vec![1])
            }),
            cache.get_or_render_image(key, &new, || async { Ok(vec![2]) }),
        );
        assert_eq!(stale.unwrap().as_slice(), &[1]);
        assert_eq!(current.unwrap().as_slice(), &[2]);
        assert_eq!(cache.image(key).as_deref(), Some(&vec![2]));
    }

    #[test]
    fn prerender_guard_deduplicates_and_releases_on_drop() {
        let cache = Arc::new(WrappedCache::default());
        let guard = cache.try_begin_prerender(1, 0);
        assert!(guard.is_some());
        assert!(cache.try_begin_prerender(1, 0).is_none());
        assert!(cache.try_begin_prerender(1, 1).is_some());
        drop(guard);
        assert!(cache.try_begin_prerender(1, 0).is_some());
    }

    #[test]
    fn face_uuids_limits_most_viewed_to_displayed_rows() {
        let mut s = WrappedStats::default();
        s.catches.push(Catch {
            uuid: "c1".into(),
            name: "C1".into(),
            tag_type: "sniper".into(),
            star: 100,
        });
        for i in 0..5 {
            s.most_viewed.push(Viewed {
                uuid: format!("v{i}"),
                name: format!("V{i}"),
                count: 10,
            });
        }
        assert_eq!(face_uuids(&s), vec!["c1", "v0", "v1", "v2"]);
    }
}
