use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use crate::replay_recordings::{COLUMNS, ReplayRecording};

const HYPIXEL_TIME_ZONE: &str = "America/New_York";
const PLAYED: &str = "COALESCE(r.played_at, r.played_before)";
const REVIEWED: &str = "(EXISTS (SELECT 1 FROM review_evidence cited
          WHERE cited.kind = 'replay' AND LOWER(cited.replay_id) = r.replay_id::text)
     OR EXISTS (SELECT 1 FROM evidence_post_replays posted WHERE posted.replay_id = r.replay_id))";
const PUBLISHED_EVIDENCE: &str = "SELECT LOWER(e.replay_id) FROM review_evidence e
     JOIN review_revision v ON v.review_id = e.review_id AND v.revision = e.revision
     WHERE e.kind = 'replay' AND e.replay_id IS NOT NULL AND v.published_at IS NOT NULL
       AND e.added_by = ";
const MAX_TERMS: usize = 8;
const REPLAY_ID_TERM_CHARS: usize = 8;

/// What a recording shows about its game, read once from the recorded packets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaySummary {
    pub game: Option<String>,
    pub mode: Option<String>,
    pub map: Option<String>,
    /// The start of the game on Hypixel's clock, which runs on New York time.
    pub played_at: Option<NaiveDateTime>,
    pub players: Vec<ReplayPlayer>,
    pub moments: Vec<ReplayMoment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, FromRow, Serialize)]
pub struct ReplayPlayer {
    pub uuid: String,
    /// Missing only until a recording from before summaries existed is read again.
    pub username: Option<String>,
    pub team: Option<String>,
    /// The account behind a nick, when its skin gives it away.
    pub real_name: Option<String>,
    /// Set for a nick nobody can see through; its UUID is a stand-in that belongs to no account.
    pub unidentified: bool,
    pub kills: i16,
    pub finals: i16,
    pub beds: i16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayMoment {
    pub at_ms: u32,
    /// The player who broke the bed or got the final kill.
    pub by: Option<String>,
    #[serde(flatten)]
    pub kind: MomentKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MomentKind {
    Bed { team: String },
    Final { victim: String },
}

#[derive(Debug, Clone, FromRow)]
pub struct LibraryReplay {
    #[sqlx(flatten)]
    pub recording: ReplayRecording,
    pub game: Option<String>,
    pub mode: Option<String>,
    pub map: Option<String>,
    /// When the game was played, or for a recording without that the time it was known to exist by.
    pub played: DateTime<Utc>,
    /// Whether a tag review or evidence post cites the replay.
    pub reviewed: bool,
    #[sqlx(json)]
    pub moments: Vec<ReplayMoment>,
    #[sqlx(skip)]
    pub players: Vec<ReplayPlayer>,
}

#[derive(Debug, Clone, Default)]
pub struct ReplayFilter {
    /// Every term must match the map, mode, game, a player's name or UUID, or the replay ID.
    pub terms: Vec<String>,
    pub game: Option<String>,
    pub mode: Option<String>,
    pub map: Option<String>,
    pub played_from: Option<DateTime<Utc>>,
    pub played_to: Option<DateTime<Utc>>,
    pub min_duration_ms: Option<i32>,
    pub max_duration_ms: Option<i32>,
    pub tagged: Option<TaggedWith>,
    pub requested_by: Option<i64>,
    /// Someone who requested the replay, or cited it in a published tag review.
    pub submitted_by: Option<i64>,
    pub reviewed: Option<bool>,
    pub public: Option<bool>,
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaggedWith {
    AnyTag,
    Tag(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayPosition {
    pub played: DateTime<Utc>,
    pub replay_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct ReplayPage {
    pub replays: Vec<LibraryReplay>,
    pub next: Option<ReplayPosition>,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow, Serialize)]
pub struct GameMode {
    pub game: String,
    pub mode: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayFacets {
    pub maps: Vec<String>,
    pub modes: Vec<GameMode>,
    pub requesters: Vec<i64>,
}

#[derive(FromRow)]
struct PlayerOf {
    replay_id: Uuid,
    #[sqlx(flatten)]
    player: ReplayPlayer,
}

/// Finds recordings by what happened in them; `ReplayRecordingRepository` runs the queue.
pub struct ReplayLibrary<'a> {
    pool: &'a PgPool,
}

impl ReplayFilter {
    pub fn searching(text: &str) -> Self {
        let terms = match blacklist::parse_replay(text) {
            Some(replay) => vec![replay.id.to_lowercase()],
            None => text
                .split_whitespace()
                .take(MAX_TERMS)
                .map(str::to_lowercase)
                .collect(),
        };
        Self {
            terms,
            ..Self::default()
        }
    }

    fn push(self, sql: &mut QueryBuilder<'_, Postgres>) {
        for term in self.terms {
            push_term(sql, term);
        }
        for (column, wanted) in [
            ("r.game", self.game),
            ("r.mode", self.mode),
            ("r.map", self.map),
            ("r.state", self.state),
        ] {
            if let Some(wanted) = wanted {
                sql.push(format!(" AND {column} = ")).push_bind(wanted);
            }
        }
        if let Some(from) = self.played_from {
            sql.push(format!(" AND {PLAYED} >= ")).push_bind(from);
        }
        if let Some(to) = self.played_to {
            sql.push(format!(" AND {PLAYED} < ")).push_bind(to);
        }
        if let Some(shortest) = self.min_duration_ms {
            sql.push(" AND r.duration_ms >= ").push_bind(shortest);
        }
        if let Some(longest) = self.max_duration_ms {
            sql.push(" AND r.duration_ms <= ").push_bind(longest);
        }
        if let Some(requester) = self.requested_by {
            sql.push(" AND r.requested_by = ").push_bind(requester);
        }
        if let Some(submitter) = self.submitted_by {
            push_submitted_by(sql, submitter);
        }
        if let Some(public) = self.public {
            sql.push(" AND r.public = ").push_bind(public);
        }
        if let Some(reviewed) = self.reviewed {
            sql.push(format!(" AND {REVIEWED} = ")).push_bind(reviewed);
        }
        if let Some(tagged) = self.tagged {
            push_tagged(sql, tagged);
        }
    }
}

fn push_term(sql: &mut QueryBuilder<'_, Postgres>, term: String) {
    sql.push(" AND (strpos(LOWER(concat_ws(' ', r.game, r.mode, r.map)), ")
        .push_bind(term.clone())
        .push(") > 0");
    if term.len() >= REPLAY_ID_TERM_CHARS {
        sql.push(" OR starts_with(r.replay_id::text, ")
            .push_bind(term.clone())
            .push(")");
    }
    sql.push(
        " OR EXISTS (SELECT 1 FROM replay_recording_players p
          WHERE p.replay_id = r.replay_id AND (starts_with(LOWER(p.username), ",
    )
    .push_bind(term.clone())
    .push(") OR starts_with(LOWER(p.real_name), ")
    .push_bind(term.clone())
    .push(") OR p.uuid = ")
    .push_bind(term.replace('-', ""))
    .push(" OR p.uuid IN (SELECT uuid FROM player_snapshots WHERE LOWER(username) = ")
    .push_bind(term)
    .push("))))");
}

/// A replay is recorded once, for whoever asked first. Others who cited it count as submitters
/// while it is public, so citing a private replay never reveals it.
fn push_submitted_by(sql: &mut QueryBuilder<'_, Postgres>, submitter: i64) {
    sql.push(" AND (r.requested_by = ")
        .push_bind(submitter)
        .push(format!(
            " OR (r.public AND r.replay_id::text IN ({PUBLISHED_EVIDENCE}"
        ))
        .push_bind(submitter)
        .push(")))");
}

fn push_tagged(sql: &mut QueryBuilder<'_, Postgres>, tagged: TaggedWith) {
    sql.push(
        " AND EXISTS (SELECT 1 FROM replay_recording_players p
          JOIN player_events tag ON tag.uuid = p.uuid
          WHERE p.replay_id = r.replay_id AND NOT p.unidentified AND tag.kind = 'tag_set'
            AND (tag.expires_at IS NULL OR tag.expires_at > NOW())
            AND NOT EXISTS (
                SELECT 1 FROM player_events later
                WHERE later.uuid = tag.uuid AND later.tag_type = tag.tag_type
                  AND later.kind IN ('tag_set', 'tag_clear')
                  AND (later.ts, later.id) > (tag.ts, tag.id))",
    );
    if let TaggedWith::Tag(tag_type) = tagged {
        sql.push(" AND tag.tag_type = ").push_bind(tag_type);
    }
    sql.push(")");
}

impl<'a> ReplayLibrary<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    pub async fn store_summary(
        &self,
        replay_id: Uuid,
        summary: &ReplaySummary,
    ) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query(&format!(
            "UPDATE replay_recordings SET game = $2, mode = $3, map = $4,
                 played_at = $5::timestamp AT TIME ZONE '{HYPIXEL_TIME_ZONE}',
                 moments = $6, summarized_at = NOW()
             WHERE replay_id = $1"
        ))
        .bind(replay_id)
        .bind(&summary.game)
        .bind(&summary.mode)
        .bind(&summary.map)
        .bind(summary.played_at)
        .bind(sqlx::types::Json(&summary.moments))
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM replay_recording_players WHERE replay_id = $1")
            .bind(replay_id)
            .execute(&mut *tx)
            .await?;
        if !summary.players.is_empty() {
            QueryBuilder::new(
                "INSERT INTO replay_recording_players
                     (replay_id, uuid, username, team, real_name, unidentified, kills, finals, beds) ",
            )
            .push_values(&summary.players, |mut row, player| {
                row.push_bind(replay_id)
                    .push_bind(&player.uuid)
                    .push_bind(&player.username)
                    .push_bind(&player.team)
                    .push_bind(&player.real_name)
                    .push_bind(player.unidentified)
                    .push_bind(player.kills)
                    .push_bind(player.finals)
                    .push_bind(player.beds);
            })
            .push(" ON CONFLICT DO NOTHING")
            .build()
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    pub async fn unsummarized(&self) -> Result<Vec<Uuid>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT replay_id FROM replay_recordings
             WHERE state = 'ready' AND summarized_at IS NULL
             ORDER BY played_before DESC",
        )
        .fetch_all(self.pool)
        .await
    }

    /// The matching recordings, last played first.
    pub async fn page(
        &self,
        filter: ReplayFilter,
        after: Option<ReplayPosition>,
        limit: usize,
    ) -> Result<ReplayPage, sqlx::Error> {
        let mut sql = QueryBuilder::new(format!(
            "SELECT {COLUMNS}, r.game, r.mode, r.map, r.moments, {PLAYED} AS played,
                    {REVIEWED} AS reviewed
             FROM replay_recordings r WHERE TRUE"
        ));
        filter.push(&mut sql);
        if let Some(after) = after {
            sql.push(format!(" AND ({PLAYED}, r.replay_id) < ("))
                .push_bind(after.played)
                .push(", ")
                .push_bind(after.replay_id)
                .push(")");
        }
        sql.push(format!(
            " ORDER BY {PLAYED} DESC, r.replay_id DESC LIMIT {}",
            limit + 1
        ));
        let mut replays: Vec<LibraryReplay> = sql.build_query_as().fetch_all(self.pool).await?;
        let more = replays.len() > limit;
        replays.truncate(limit);
        self.add_players(&mut replays).await?;
        let next = replays.last().filter(|_| more).map(|last| ReplayPosition {
            played: last.played,
            replay_id: last.recording.replay_id,
        });
        Ok(ReplayPage { replays, next })
    }

    async fn add_players(&self, replays: &mut [LibraryReplay]) -> Result<(), sqlx::Error> {
        let ids: Vec<Uuid> = replays
            .iter()
            .map(|replay| replay.recording.replay_id)
            .collect();
        let players: Vec<PlayerOf> = sqlx::query_as(
            "SELECT replay_id, uuid, username, team, real_name, unidentified, kills, finals, beds
             FROM replay_recording_players WHERE replay_id = ANY($1)
             ORDER BY LOWER(username), uuid",
        )
        .bind(&ids)
        .fetch_all(self.pool)
        .await?;
        for PlayerOf { replay_id, player } in players {
            if let Some(index) = ids.iter().position(|id| *id == replay_id) {
                replays[index].players.push(player);
            }
        }
        Ok(())
    }

    /// The maps, modes and requesters there is something to find under, among every recording
    /// or one submitter's.
    pub async fn facets(&self, submitted_by: Option<i64>) -> Result<ReplayFacets, sqlx::Error> {
        let among = |select: &str, rest: &str| {
            let mut sql =
                QueryBuilder::new(format!("{select} FROM replay_recordings r WHERE TRUE"));
            if let Some(submitter) = submitted_by {
                push_submitted_by(&mut sql, submitter);
            }
            sql.push(rest);
            sql
        };
        let maps = among(
            "SELECT DISTINCT r.map",
            " AND r.map IS NOT NULL ORDER BY r.map",
        )
        .build_query_scalar()
        .fetch_all(self.pool)
        .await?;
        let modes = among(
            "SELECT DISTINCT r.game, r.mode",
            " AND r.game IS NOT NULL AND r.mode IS NOT NULL ORDER BY r.game, r.mode",
        )
        .build_query_as()
        .fetch_all(self.pool)
        .await?;
        let requesters = among(
            "SELECT r.requested_by",
            " GROUP BY r.requested_by ORDER BY COUNT(*) DESC",
        )
        .build_query_scalar()
        .fetch_all(self.pool)
        .await?;
        Ok(ReplayFacets {
            maps,
            modes,
            requesters,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, NaiveDate};

    use super::*;
    use crate::replay_recordings::QUEUE;
    use crate::{BlacklistRepository, ReplayRecordingRepository};

    const NONE: [Uuid; 0] = [];

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        let database = crate::Database::connect(&url).await.ok()?;
        Some(database.pool().clone())
    }

    fn player(name: &str, team: &str) -> ReplayPlayer {
        ReplayPlayer {
            uuid: Uuid::new_v4().simple().to_string(),
            username: Some(name.to_owned()),
            team: Some(team.to_owned()),
            ..ReplayPlayer::default()
        }
    }

    fn unique(prefix: &str) -> String {
        format!("{prefix}{}", &Uuid::new_v4().simple().to_string()[..8])
    }

    /// Records one game per summary for a requester nobody else has, the first played last.
    async fn recorded(pool: &PgPool, summaries: &[ReplaySummary]) -> (i64, Vec<Uuid>) {
        let requester = Utc::now().timestamp_micros() + i64::from(Uuid::new_v4().as_fields().1);
        let mut replays = Vec::new();
        for (index, summary) in summaries.iter().enumerate() {
            let replay = Uuid::new_v4();
            let queue = ReplayRecordingRepository::new(pool);
            queue.enqueue(replay, requester, false).await.unwrap();
            let minutes = 10 + index as i32;
            queue
                .mark_ready(replay, minutes * 60_000, 1_000)
                .await
                .unwrap();
            ReplayLibrary::new(pool)
                .store_summary(replay, summary)
                .await
                .unwrap();
            replays.push(replay);
        }
        (requester, replays)
    }

    async fn found(pool: &PgPool, requester: i64, filter: ReplayFilter) -> Vec<Uuid> {
        let filter = ReplayFilter {
            requested_by: Some(requester),
            ..filter
        };
        let page = ReplayLibrary::new(pool).page(filter, None, 50).await;
        page.unwrap()
            .replays
            .iter()
            .map(|replay| replay.recording.replay_id)
            .collect()
    }

    /// A tag review whose evidence is one replay.
    async fn cite(pool: &PgPool, replay: Uuid, submitter: i64, published: bool) -> i64 {
        let review: i64 = sqlx::query_scalar(
            "INSERT INTO review (player_uuid, submitter_id, status) VALUES ($1, $2, 'open')
             RETURNING id",
        )
        .bind(Uuid::new_v4().simple().to_string())
        .bind(submitter)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO review_revision (review_id, revision, reason, tag_type, published_at)
             VALUES ($1, 1, 'test', 'closet', CASE WHEN $2 THEN NOW() END)",
        )
        .bind(review)
        .bind(published)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO review_evidence (review_id, revision, kind, replay_id, added_by, position)
             VALUES ($1, 1, 'replay', $2, $3, 0)",
        )
        .bind(review)
        .bind(replay.to_string())
        .bind(submitter)
        .execute(pool)
        .await
        .unwrap();
        review
    }

    async fn forget(pool: &PgPool, requester: i64) {
        sqlx::query("DELETE FROM replay_recordings WHERE requested_by = $1")
            .bind(requester)
            .execute(pool)
            .await
            .unwrap();
    }

    fn at_noon(day: u32) -> Option<NaiveDateTime> {
        NaiveDate::from_ymd_opt(2026, 5, day)?.and_hms_opt(12, 0, 0)
    }

    #[tokio::test]
    async fn a_summary_comes_back_with_its_players_and_moments() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let summary = ReplaySummary {
            game: Some("Bed Wars".into()),
            mode: Some("Doubles".into()),
            map: Some("Speedway".into()),
            played_at: at_noon(23),
            players: vec![ReplayPlayer {
                kills: 4,
                finals: 2,
                beds: 1,
                ..player("SadFish", "Red")
            }],
            moments: vec![
                ReplayMoment {
                    at_ms: 32_323,
                    by: Some("SadFish".into()),
                    kind: MomentKind::Bed {
                        team: "Blue".into(),
                    },
                },
                ReplayMoment {
                    at_ms: 40_000,
                    by: None,
                    kind: MomentKind::Final {
                        victim: "Fell".into(),
                    },
                },
            ],
        };
        let (requester, replays) = recorded(&pool, std::slice::from_ref(&summary)).await;
        let library = ReplayLibrary::new(&pool);
        library.store_summary(replays[0], &summary).await.unwrap();

        let filter = ReplayFilter {
            requested_by: Some(requester),
            ..ReplayFilter::default()
        };
        let page = library.page(filter, None, 5).await.unwrap();
        assert_eq!(page.next, None);
        let [replay] = page.replays.as_slice() else {
            panic!("one recording, not {}", page.replays.len());
        };
        assert_eq!(replay.map.as_deref(), Some("Speedway"));
        assert_eq!(replay.players, summary.players);
        assert_eq!(replay.moments, summary.moments);
        assert!(!replay.reviewed);
        assert_eq!(replay.played.to_rfc3339(), "2026-05-23T16:00:00+00:00");
        assert!(!library.unsummarized().await.unwrap().contains(&replays[0]));
        forget(&pool, requester).await;
    }

    #[tokio::test]
    async fn every_search_term_has_to_match_the_game_or_a_player() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let fish = unique("Sad_");
        let real_name = unique("Real");
        let renamed = ReplayPlayer {
            real_name: Some(real_name.clone()),
            ..player("OldName", "Blue")
        };
        let new_name = unique("New");
        sqlx::query(
            "INSERT INTO player_snapshots (uuid, username, is_baseline, data) VALUES ($1, $2, TRUE, '{}')",
        )
        .bind(&renamed.uuid)
        .bind(&new_name)
        .execute(&pool)
        .await
        .unwrap();
        let game = |map: &str, players: Vec<ReplayPlayer>, day| ReplaySummary {
            game: Some("Bed Wars".into()),
            mode: Some("Doubles".into()),
            map: Some(map.into()),
            played_at: at_noon(day),
            players,
            ..ReplaySummary::default()
        };
        let (requester, replays) = recorded(
            &pool,
            &[
                game(
                    "Ivory Castle",
                    vec![player(&fish, "Red"), renamed.clone()],
                    3,
                ),
                game("Speedway", vec![player(&fish, "Red")], 2),
                game("Speedway", vec![player("Someone", "Red")], 1),
            ],
        )
        .await;
        let search = |text: &str| found(&pool, requester, ReplayFilter::searching(text));

        assert_eq!(search("").await, replays);
        assert_eq!(search("speedway").await, replays[1..]);
        assert_eq!(search("ivory CASTLE").await, replays[..1]);
        assert_eq!(search(&fish.to_uppercase()).await, replays[..2]);
        assert_eq!(search(&format!("{fish} speedway")).await, replays[1..2]);
        assert_eq!(search(&fish.replace('_', "x")).await, NONE);
        assert_eq!(search(&new_name).await, replays[..1]);
        assert_eq!(search(&real_name).await, replays[..1]);
        assert_eq!(search(&renamed.uuid).await, replays[..1]);
        let command = format!("/replay {} #1a2b3c", replays[2]);
        assert_eq!(search(&command).await, replays[2..]);

        forget(&pool, requester).await;
        sqlx::query("DELETE FROM player_snapshots WHERE uuid = $1")
            .bind(&renamed.uuid)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn filters_narrow_by_game_time_length_and_access() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let game = |mode: &str, map: &str, day| ReplaySummary {
            game: Some("Bed Wars".into()),
            mode: Some(mode.into()),
            map: Some(map.into()),
            played_at: at_noon(day),
            ..ReplaySummary::default()
        };
        let (requester, replays) = recorded(
            &pool,
            &[game("Solo", "Speedway", 9), game("Doubles", "Aqueduct", 4)],
        )
        .await;
        ReplayRecordingRepository::new(&pool)
            .set_public(replays[0], true)
            .await
            .unwrap();
        let find = |filter| found(&pool, requester, filter);
        let base = ReplayFilter::default;
        let between = DateTime::parse_from_rfc3339("2026-05-06T00:00:00Z")
            .unwrap()
            .to_utc();

        for (expected, filter) in [
            (
                0,
                ReplayFilter {
                    mode: Some("Solo".into()),
                    ..base()
                },
            ),
            (
                1,
                ReplayFilter {
                    map: Some("Aqueduct".into()),
                    ..base()
                },
            ),
            (
                0,
                ReplayFilter {
                    played_from: Some(between),
                    ..base()
                },
            ),
            (
                1,
                ReplayFilter {
                    played_to: Some(between),
                    ..base()
                },
            ),
            (
                0,
                ReplayFilter {
                    max_duration_ms: Some(600_000),
                    ..base()
                },
            ),
            (
                1,
                ReplayFilter {
                    min_duration_ms: Some(600_001),
                    ..base()
                },
            ),
            (
                0,
                ReplayFilter {
                    public: Some(true),
                    ..base()
                },
            ),
            (
                1,
                ReplayFilter {
                    public: Some(false),
                    ..base()
                },
            ),
        ] {
            let label = format!("{filter:?}");
            assert_eq!(find(filter).await, [replays[expected]], "{label}");
        }
        assert_eq!(
            find(ReplayFilter {
                state: Some("failed".into()),
                ..base()
            })
            .await,
            NONE
        );
        assert_eq!(
            find(ReplayFilter {
                reviewed: Some(false),
                ..base()
            })
            .await,
            replays
        );
        assert_eq!(
            find(ReplayFilter {
                reviewed: Some(true),
                ..base()
            })
            .await,
            NONE
        );

        let facets = ReplayLibrary::new(&pool).facets(None).await.unwrap();
        assert!(facets.maps.contains(&"Aqueduct".to_owned()));
        assert!(facets.requesters.contains(&requester));
        forget(&pool, requester).await;
    }

    #[tokio::test]
    async fn a_submitter_finds_what_they_requested_or_cited_in_a_published_review() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let game = |map: &str, day| ReplaySummary {
            map: Some(map.into()),
            played_at: at_noon(day),
            ..ReplaySummary::default()
        };
        let (requester, replays) = recorded(
            &pool,
            &[
                game("Cited", 9),
                game("Draft", 8),
                game("Private", 7),
                game("Uncited", 6),
            ],
        )
        .await;
        for replay in [replays[0], replays[1], replays[3]] {
            ReplayRecordingRepository::new(&pool)
                .set_public(replay, true)
                .await
                .unwrap();
        }
        let submitter = requester + 1;
        let mut reviews = Vec::new();
        for (replay, published) in [(replays[0], true), (replays[1], false), (replays[2], true)] {
            reviews.push(cite(&pool, replay, submitter, published).await);
        }
        let by = |submitter| ReplayFilter {
            submitted_by: Some(submitter),
            ..ReplayFilter::default()
        };

        assert_eq!(found(&pool, requester, by(requester)).await, replays);
        assert_eq!(found(&pool, requester, by(submitter)).await, replays[..1]);
        assert_eq!(found(&pool, requester, by(requester + 2)).await, NONE);
        let facets = ReplayLibrary::new(&pool)
            .facets(Some(submitter))
            .await
            .unwrap();
        assert_eq!(facets.maps, ["Cited"]);
        assert_eq!(facets.requesters, [requester]);

        sqlx::query("DELETE FROM review WHERE id = ANY($1)")
            .bind(&reviews)
            .execute(&pool)
            .await
            .unwrap();
        forget(&pool, requester).await;
    }

    #[tokio::test]
    async fn only_active_tags_of_real_players_count_as_tagged() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let (sniper, cleared, nick) = (
            player("Sniper", "Red"),
            player("Cleared", "Red"),
            ReplayPlayer {
                unidentified: true,
                ..player("Nick", "Red")
            },
        );
        let with = |player: &ReplayPlayer| ReplaySummary {
            players: vec![player.clone()],
            ..ReplaySummary::default()
        };
        let blacklist = BlacklistRepository::new(&pool);
        for tagged in [&sniper, &cleared, &nick] {
            blacklist
                .add_event(
                    &tagged.uuid,
                    "sniper",
                    "queue sniped",
                    false,
                    Some(Utc::now() + Duration::days(1)),
                    None,
                    Some(1),
                    &[],
                )
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO player_events (uuid, kind, tag_type, ts)
             VALUES ($1, 'tag_clear', 'sniper', NOW() + INTERVAL '1 second')",
        )
        .bind(&cleared.uuid)
        .execute(&pool)
        .await
        .unwrap();
        let (requester, replays) =
            recorded(&pool, &[with(&sniper), with(&cleared), with(&nick)]).await;
        let tagged = |tagged| ReplayFilter {
            tagged: Some(tagged),
            ..ReplayFilter::default()
        };

        let any = found(&pool, requester, tagged(TaggedWith::AnyTag)).await;
        assert_eq!(any, replays[..1]);
        let of = |tag: &str| tagged(TaggedWith::Tag(tag.into()));
        assert_eq!(found(&pool, requester, of("sniper")).await, replays[..1]);
        assert_eq!(found(&pool, requester, of("caution")).await, NONE);

        forget(&pool, requester).await;
        sqlx::query("DELETE FROM player_events WHERE uuid = ANY($1)")
            .bind([sniper.uuid, cleared.uuid, nick.uuid])
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn pages_continue_after_the_last_replay_shown() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let _queue = QUEUE.lock().await;
        let game = |day| ReplaySummary {
            played_at: at_noon(day),
            ..ReplaySummary::default()
        };
        let (requester, replays) = recorded(&pool, &[game(9), game(8), game(8)]).await;
        let library = ReplayLibrary::new(&pool);
        let mut seen = Vec::new();
        let mut after = None;
        loop {
            let filter = ReplayFilter {
                requested_by: Some(requester),
                ..ReplayFilter::default()
            };
            let page = library.page(filter, after, 1).await.unwrap();
            seen.extend(page.replays.iter().map(|shown| shown.recording.replay_id));
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(seen[0], replays[0]);
        assert_eq!(seen.len(), 3);
        assert!(replays.iter().all(|replay| seen.contains(replay)));
        forget(&pool, requester).await;
    }
}
