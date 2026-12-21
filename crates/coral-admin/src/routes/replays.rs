use std::collections::HashMap;

use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use chrono::{DateTime, Utc};
use database::{
    BlacklistRepository, GameMode, LibraryReplay, ReplayFilter, ReplayLibrary, ReplayMoment,
    ReplayPlayer, ReplayPosition, TaggedWith,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::AdminActor;
use crate::error::{AdminError, Context};
use crate::names::LabelRequest;
use crate::permissions::Permission;
use crate::players::TagLabel;
use crate::query::Cursor;
use crate::refs::Labels;
use crate::state::AppState;
use crate::{serde_id, serde_ts};

const PAGE: usize = 25;
const ANY_TAG: &str = "any";
const STATES: [&str; 4] = ["queued", "recording", "ready", "failed"];
const MS_PER_MINUTE: i32 = 60_000;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayParams {
    #[serde(default)]
    q: String,
    game: Option<String>,
    mode: Option<String>,
    map: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    min_minutes: Option<u16>,
    max_minutes: Option<u16>,
    /// A tag type, or `any`.
    tag: Option<String>,
    requested_by: Option<String>,
    reviewed: Option<bool>,
    public: Option<bool>,
    state: Option<String>,
    cursor: Option<Cursor>,
}

#[derive(Serialize)]
struct ReplayList {
    items: Vec<ReplayView>,
    next_cursor: Option<Cursor>,
    labels: Labels,
}

#[derive(Serialize)]
struct ReplayView {
    replay_id: Uuid,
    /// Only staff see who requested a replay.
    #[serde(serialize_with = "serde_id::discord_id_opt")]
    requested_by: Option<i64>,
    reviewed: bool,
    public: bool,
    watch_url: String,
    state: String,
    state_detail: String,
    game: Option<String>,
    mode: Option<String>,
    map: Option<String>,
    #[serde(serialize_with = "serde_ts::micros")]
    played_at: DateTime<Utc>,
    duration_ms: Option<i32>,
    size_bytes: Option<i64>,
    players: Vec<PlayerView>,
    moments: Vec<ReplayMoment>,
}

#[derive(Serialize)]
struct PlayerView {
    #[serde(flatten)]
    player: ReplayPlayer,
    tags: Vec<TagLabel>,
}

#[derive(Serialize)]
struct Facets {
    maps: Vec<String>,
    modes: Vec<GameMode>,
    requesters: Vec<String>,
    tags: Vec<TagLabel>,
    labels: Labels,
}

type ActiveTags = HashMap<String, Vec<TagLabel>>;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_replays))
        .route("/facets", get(facets))
}

/// Every recording for staff; for anyone else, the ones they submitted.
async fn list_replays(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
    params: Result<Query<ReplayParams>, QueryRejection>,
) -> Result<Json<ReplayList>, AdminError> {
    let Query(params) = params?;
    let after = params.cursor.map(|cursor| ReplayPosition {
        played: cursor.ts,
        replay_id: cursor.request_id,
    });
    let page = ReplayLibrary::new(state.db.pool())
        .page(params.into_filter(&actor)?, after, PAGE)
        .await
        .context("list the recorded replays")?;
    let staff = actor.can(Permission::Staff);
    let requesters = page
        .replays
        .iter()
        .filter(|_| staff)
        .map(|replay| replay.recording.requested_by);
    let (tags, labels) = tokio::try_join!(
        active_tags(&state, &page.replays),
        requester_names(&state, requesters.collect()),
    )?;
    Ok(Json(ReplayList {
        next_cursor: page
            .next
            .map(|next| Cursor::new(next.played, next.replay_id)),
        items: page
            .replays
            .into_iter()
            .map(|replay| ReplayView::new(replay, &tags, staff))
            .collect(),
        labels,
    }))
}

/// What the replays can be filtered by.
async fn facets(
    State(state): State<AppState>,
    Extension(actor): Extension<AdminActor>,
) -> Result<Json<Facets>, AdminError> {
    let mut facets = ReplayLibrary::new(state.db.pool())
        .facets(only_submitted_by(&actor))
        .await
        .context("list what replays can be filtered by")?;
    if !actor.can(Permission::Staff) {
        facets.requesters.clear();
    }
    Ok(Json(Facets {
        maps: facets.maps,
        modes: facets.modes,
        requesters: facets.requesters.iter().map(i64::to_string).collect(),
        tags: blacklist::all()
            .iter()
            .map(|tag| TagLabel::of(tag.name.to_owned()))
            .collect(),
        labels: requester_names(&state, facets.requesters).await?,
    }))
}

fn only_submitted_by(actor: &AdminActor) -> Option<i64> {
    (!actor.can(Permission::Staff)).then_some(actor.discord_id)
}

async fn active_tags(
    state: &AppState,
    replays: &[LibraryReplay],
) -> Result<ActiveTags, AdminError> {
    let mut players: Vec<String> = replays
        .iter()
        .flat_map(|replay| &replay.players)
        .filter(|player| !player.unidentified)
        .map(|player| player.uuid.clone())
        .collect();
    players.sort_unstable();
    players.dedup();
    let tagged = BlacklistRepository::new(state.db.pool())
        .get_players_batch(&players)
        .await
        .context("read the tags of the players in a replay")?;
    Ok(tagged
        .into_iter()
        .map(|(player, tags)| {
            let labels = tags.into_iter().filter_map(|tag| tag.tag_type);
            (player, labels.map(TagLabel::of).collect())
        })
        .collect())
}

async fn requester_names(state: &AppState, requesters: Vec<i64>) -> Result<Labels, AdminError> {
    let mut discord: Vec<i64> = requesters.into_iter().filter(|id| *id > 0).collect();
    discord.sort_unstable();
    discord.dedup();
    state
        .names
        .cached(&LabelRequest {
            discord,
            minecraft: Vec::new(),
        })
        .await
}

impl ReplayParams {
    fn into_filter(self, actor: &AdminActor) -> Result<ReplayFilter, AdminError> {
        if let Some(state) = self
            .state
            .as_deref()
            .filter(|state| !STATES.contains(state))
        {
            return Err(AdminError::BadRequest(format!(
                "{state:?} is not a recording state"
            )));
        }
        let submitted_by = only_submitted_by(actor);
        let requested_by = self
            .requested_by
            .filter(|_| submitted_by.is_none())
            .map(|raw| {
                raw.parse::<i64>()
                    .map_err(|_| AdminError::BadRequest(format!("{raw:?} is not a Discord id")))
            })
            .transpose()?;
        let milliseconds = |minutes: u16| i32::from(minutes).saturating_mul(MS_PER_MINUTE);
        Ok(ReplayFilter {
            game: self.game,
            mode: self.mode,
            map: self.map,
            played_from: self.from,
            played_to: self.to,
            min_duration_ms: self.min_minutes.map(milliseconds),
            max_duration_ms: self.max_minutes.map(milliseconds),
            tagged: self.tag.map(|tag| match tag.as_str() {
                ANY_TAG => TaggedWith::AnyTag,
                _ => TaggedWith::Tag(tag),
            }),
            requested_by,
            submitted_by,
            reviewed: self.reviewed,
            public: self.public,
            state: self.state,
            ..ReplayFilter::searching(&self.q)
        })
    }
}

impl ReplayView {
    fn new(replay: LibraryReplay, tags: &ActiveTags, staff: bool) -> Self {
        let recording = replay.recording;
        ReplayView {
            replay_id: recording.replay_id,
            requested_by: staff.then_some(recording.requested_by),
            reviewed: replay.reviewed,
            public: recording.public,
            watch_url: recording.watch_url(),
            state: recording.state,
            state_detail: recording.state_detail,
            game: replay.game,
            mode: replay.mode,
            map: replay.map,
            played_at: replay.played,
            duration_ms: recording.duration_ms,
            size_bytes: recording.size_bytes,
            players: replay
                .players
                .into_iter()
                .map(|player| PlayerView {
                    tags: match player.unidentified {
                        true => Vec::new(),
                        false => tags.get(&player.uuid).cloned().unwrap_or_default(),
                    },
                    player,
                })
                .collect(),
            moments: replay.moments,
        }
    }
}

#[cfg(test)]
mod tests {
    use database::AccessRank;

    use super::*;

    const MEMBER: i64 = 7;

    fn actor(rank: AccessRank) -> AdminActor {
        AdminActor {
            discord_id: MEMBER,
            rank,
        }
    }

    #[test]
    fn parameters_become_a_filter() {
        let filter = ReplayParams {
            q: "SadFish speedway".into(),
            min_minutes: Some(5),
            max_minutes: Some(u16::MAX),
            tag: Some("any".into()),
            requested_by: Some("354598337325826048".into()),
            state: Some("ready".into()),
            ..ReplayParams::default()
        }
        .into_filter(&actor(AccessRank::Helper))
        .unwrap();
        assert_eq!(filter.terms, ["sadfish", "speedway"]);
        assert_eq!(filter.min_duration_ms, Some(300_000));
        assert_eq!(filter.max_duration_ms, Some(i32::MAX));
        assert_eq!(filter.tagged, Some(TaggedWith::AnyTag));
        assert_eq!(filter.requested_by, Some(354_598_337_325_826_048));
        assert_eq!(filter.submitted_by, None);
    }

    #[test]
    fn a_member_only_ever_finds_what_they_submitted() {
        let filter = ReplayParams {
            requested_by: Some("354598337325826048".into()),
            ..ReplayParams::default()
        }
        .into_filter(&actor(AccessRank::Default))
        .unwrap();
        assert_eq!(filter.submitted_by, Some(MEMBER));
        assert_eq!(filter.requested_by, None);
    }

    #[test]
    fn an_unknown_state_or_requester_is_refused() {
        let state = ReplayParams {
            state: Some("lost".into()),
            ..ReplayParams::default()
        };
        assert!(state.into_filter(&actor(AccessRank::Helper)).is_err());
        let requester = ReplayParams {
            requested_by: Some("aiden".into()),
            ..ReplayParams::default()
        };
        assert!(requester.into_filter(&actor(AccessRank::Helper)).is_err());
    }
}
