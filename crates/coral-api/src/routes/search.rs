use axum::extract::{RawQuery, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use utoipa::ToSchema;

use database::{
    CacheRepository, Comparison, Direction, Filter, PlayerStatsRepository, Position, Search, Start,
    Stat, StatValue, permissions,
};

use super::player::resolve_identifier;
use crate::auth::DeveloperKeyAuth;
use crate::error::{ApiError, ErrorResponse};
use crate::state::AppState;

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 100;
const MAX_FILTERS: usize = 10;

pub fn router() -> Router<AppState> {
    Router::new().route("/player/search", get(search_players))
}

#[derive(Serialize, ToSchema)]
pub struct PlayerSearchResponse {
    pub players: Vec<SearchedPlayer>,
    /// Pass as `after` for the next page. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SearchedPlayer {
    /// The player's place on this board, 1 at the top. Players with equal
    /// values hold consecutive places in the order they were added to the
    /// search: newest first on a descending board, oldest first on an
    /// ascending one.
    pub rank: i64,
    pub uuid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The player's value of the `sort` stat.
    #[schema(value_type = f64)]
    pub value: StatValue,
}

#[utoipa::path(
    get,
    path = "/v3/player/search",
    description = "Searches every cached player by their stats: keeps the players that pass every `filter` and ranks them by `sort`, so with no filter it is a leaderboard. Only players with stats in the sort stat's game are ranked. Counters a player has never raised count as 0, ratios divide by at least 1, and Bed Wars stars come from experience. Stats are the player's latest cached values. Requires the `Player Data` permission or an Admin key.",
    params(
        ("filter" = Option<Vec<String>>, Query, description = "Repeatable. A stat, a comparison (`<`, `<=`, `=`, `>=`, `>`) and a value, such as `bw_stars>=500` or `bw_fkdr>3.3`; URL-encode it. Counts take whole numbers."),
        ("sort" = String, Query, description = "The stat to rank by, such as `bw_stars`, `bw_final_kills`, `bw_wins`, `bw_fkdr` or `duels_wins`"),
        ("order" = Option<String>, Query, description = "`desc` (default) or `asc`"),
        ("limit" = Option<i64>, Query, description = "Players per page, 1 to 100 (default 50)"),
        ("after" = Option<String>, Query, description = "The `next` value of the previous page"),
        ("rank" = Option<i64>, Query, description = "Start the page at this place on the board, 1 at the top. Up to 1,000,000 on `bw_stars`, `bw_final_kills`, `bw_wins`, `bw_fkdr` and `duels_wins` with no filter, and up to 10,000 on any other board; page on from there with `after`"),
        ("player" = Option<String>, Query, description = "Start the page at this player, by username or UUID, to find their place. 404 when they are not on the board"),
    ),
    responses(
        (status = 200, description = "One page of players", body = PlayerSearchResponse),
        (status = 400, description = "Unknown stat, malformed filter, bad cursor, `rank` past the board's limit, or more than one of `after`, `rank` and `player`", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Missing the Player Data permission", body = ErrorResponse),
        (status = 404, description = "The `player` has no value for the sort or fails a filter", body = ErrorResponse),
    ),
    tag = "Internal",
    security(("api_key" = []))
)]
pub async fn search_players(
    State(state): State<AppState>,
    dev_auth: Option<Extension<DeveloperKeyAuth>>,
    RawQuery(query): RawQuery,
) -> Result<Json<PlayerSearchResponse>, ApiError> {
    if let Some(Extension(ref dev)) = dev_auth {
        dev.require(permissions::PLAYER_DATA)?;
    }
    let (mut search, anchor) = parse_search(query.as_deref().unwrap_or(""))?;
    let repository = PlayerStatsRepository::new(state.db.pool());
    let first_rank = match anchor {
        Anchor::Top => 1,
        Anchor::After { position, rank } => {
            search.start = Start::After(position);
            rank + 1
        }
        Anchor::Rank(rank) => {
            match repository.position_at_rank(&search, rank).await? {
                Some(position) => search.start = Start::At(position),
                None => {
                    return Ok(Json(PlayerSearchResponse {
                        players: vec![],
                        next: None,
                    }));
                }
            }
            rank
        }
        Anchor::Player(identifier) => {
            let (uuid, _) = resolve_identifier(&state, &identifier).await?;
            let (position, rank) = repository
                .rank_of(&search, &uuid)
                .await?
                .ok_or_else(|| ApiError::NotFound(format!("{identifier} is not on this board")))?;
            search.start = Start::At(position);
            rank
        }
    };
    let ranked = repository.search(&search).await?;
    let last_rank = first_rank + ranked.len() as i64 - 1;
    let next = match ranked.last() {
        Some(last) if ranked.len() as i64 == search.limit => {
            Some(encode_cursor(&search, last.position, last_rank))
        }
        _ => None,
    };
    let uuids: Vec<String> = ranked.iter().map(|player| player.uuid.clone()).collect();
    let mut usernames = CacheRepository::new(state.db.pool())
        .usernames(&uuids)
        .await?;
    let players = ranked
        .into_iter()
        .zip(first_rank..)
        .map(|(player, rank)| SearchedPlayer {
            rank,
            username: usernames.remove(&player.uuid),
            uuid: player.uuid,
            value: player.position.value,
        })
        .collect();
    Ok(Json(PlayerSearchResponse { players, next }))
}

/// Where the requested page starts, before it is looked up on the board.
#[derive(Debug, PartialEq)]
enum Anchor {
    Top,
    After { position: Position, rank: i64 },
    Rank(i64),
    Player(String),
}

fn parse_search(query: &str) -> Result<(Search, Anchor), ApiError> {
    let mut filters = Vec::new();
    let (mut sort, mut order, mut limit, mut after) = (None, None, None, None);
    let (mut rank, mut player) = (None, None);
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "filter" => filters.push(parse_filter(&value)?),
            "sort" => sort = Some(find_stat(&value)?),
            "order" => order = Some(value.into_owned()),
            "limit" => limit = Some(value.into_owned()),
            "after" => after = Some(value.into_owned()),
            "rank" => rank = Some(value.into_owned()),
            "player" => player = Some(value.into_owned()),
            _ => {}
        }
    }
    if filters.len() > MAX_FILTERS {
        return Err(bad_request(format!("At most {MAX_FILTERS} filters")));
    }
    let sort = sort.ok_or_else(|| bad_request("Missing sort"))?;
    let direction = match order.as_deref() {
        None | Some("desc") => Direction::Desc,
        Some("asc") => Direction::Asc,
        Some(_) => return Err(bad_request("order must be asc or desc")),
    };
    let limit = match limit {
        None => DEFAULT_LIMIT,
        Some(text) => text
            .parse()
            .ok()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .ok_or_else(|| bad_request(format!("limit must be 1 to {MAX_LIMIT}")))?,
    };
    let search = Search {
        filters,
        sort,
        direction,
        limit,
        start: Start::Top,
    };
    let anchor = match (after, rank, player) {
        (None, None, None) => Anchor::Top,
        (Some(cursor), None, None) => {
            let (position, rank) = decode_cursor(&search, &cursor)?;
            Anchor::After { position, rank }
        }
        (None, Some(rank), None) => {
            let max_rank = search.max_rank();
            Anchor::Rank(
                rank.parse()
                    .ok()
                    .filter(|rank| (1..=max_rank).contains(rank))
                    .ok_or_else(|| {
                        bad_request(format!(
                            "rank must be a whole number from 1 to {max_rank} on this board"
                        ))
                    })?,
            )
        }
        (None, None, Some(player)) => Anchor::Player(player),
        _ => return Err(bad_request("Pass at most one of after, rank and player")),
    };
    Ok((search, anchor))
}

fn parse_filter(text: &str) -> Result<Filter, ApiError> {
    let malformed = || bad_request(format!("Filter `{text}` must look like bw_stars>=500"));
    let at = text.find(['<', '>', '=']).ok_or_else(malformed)?;
    let (name, rest) = text.split_at(at);
    let (comparison, value) = [
        ("<=", Comparison::Le),
        (">=", Comparison::Ge),
        ("<", Comparison::Lt),
        (">", Comparison::Gt),
        ("=", Comparison::Eq),
    ]
    .into_iter()
    .find_map(|(symbol, comparison)| rest.strip_prefix(symbol).map(|value| (comparison, value)))
    .ok_or_else(malformed)?;
    let stat = find_stat(name)?;
    let value = parse_value(stat, value)?;
    Ok(Filter {
        stat,
        comparison,
        value,
    })
}

fn find_stat(name: &str) -> Result<&'static Stat, ApiError> {
    Stat::find(name).ok_or_else(|| bad_request(format!("Unknown stat `{name}`")))
}

fn parse_value(stat: &Stat, text: &str) -> Result<StatValue, ApiError> {
    stat.parse_value(text).ok_or_else(|| {
        bad_request(format!(
            "`{text}` is not a valid value for {}; counts take whole numbers",
            stat.name
        ))
    })
}

/// The cursor names its sort so it cannot be replayed against another one,
/// and carries the exact sort value, which prints and parses back unchanged,
/// and the rank of the page's last player.
fn encode_cursor(search: &Search, position: Position, rank: i64) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}:{}:{}:{}:{}",
        search.sort.name,
        search.direction.key(),
        position.value,
        position.id,
        rank
    ))
}

fn decode_cursor(search: &Search, cursor: &str) -> Result<(Position, i64), ApiError> {
    let invalid = || bad_request("Invalid cursor for this sort");
    let text = URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(invalid)?;
    let mut parts = text.split(':');
    let (Some(sort), Some(direction), Some(value), Some(id), Some(rank), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(invalid());
    };
    if sort != search.sort.name || direction != search.direction.key() {
        return Err(invalid());
    }
    let position = Position {
        value: search.sort.parse_value(value).ok_or_else(invalid)?,
        id: id.parse().map_err(|_| invalid())?,
    };
    // A place on the board is far below u32::MAX, and the cap keeps the ranks
    // counted on from a forged cursor from overflowing.
    let rank: u32 = rank.parse().map_err(|_| invalid())?;
    Ok((position, rank.into()))
}

fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError::BadRequest(message.into())
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use clients::MojangClient;
    use coral_redis::RedisPool;
    use database::{Database, StatKind};
    use serde_json::Value;
    use tower::ServiceExt;

    use super::*;

    const INTERNAL_KEY: &str = "search-test-key";

    fn error(query: &str) -> String {
        match parse_search(query) {
            Err(ApiError::BadRequest(message)) => message,
            other => panic!("{query}: expected a 400, got {other:?}"),
        }
    }

    #[test]
    fn filters_parse_into_registry_stats() {
        let (search, _) = parse_search(
            "filter=bw_stars%3E%3D500&filter=bw_fkdr%3C3.3&filter=duels_wins%3D0&sort=bw_wins&order=asc&limit=20&key=abc",
        )
        .unwrap();
        let filters: Vec<_> = search
            .filters
            .iter()
            .map(|filter| (filter.stat.name, filter.comparison, filter.value))
            .collect();
        assert_eq!(
            filters,
            [
                ("bw_stars", Comparison::Ge, StatValue::Count(500)),
                ("bw_fkdr", Comparison::Lt, StatValue::Ratio(3.3)),
                ("duels_wins", Comparison::Eq, StatValue::Count(0)),
            ]
        );
        assert_eq!(search.sort.name, "bw_wins");
        assert_eq!(search.direction, Direction::Asc);
        assert_eq!(search.limit, 20);
    }

    #[test]
    fn defaults_rank_fifty_players_descending() {
        let (search, anchor) = parse_search("sort=bw_fkdr").unwrap();
        assert_eq!(search.sort.kind, StatKind::Ratio);
        assert_eq!(search.direction, Direction::Desc);
        assert_eq!(search.limit, DEFAULT_LIMIT);
        assert!(search.filters.is_empty());
        assert_eq!(anchor, Anchor::Top);
    }

    #[test]
    fn bad_requests_name_the_problem() {
        assert_eq!(error("filter=bw_stars%3E%3D1"), "Missing sort");
        assert_eq!(error("sort=uuid"), "Unknown stat `uuid`");
        assert_eq!(
            error("sort=bw_wins&filter=bw_wins);DROP%20TABLE%20x;--%3E1"),
            "Unknown stat `bw_wins);DROP TABLE x;--`"
        );
        assert!(error("sort=bw_wins&filter=bw_wins%3E3.5").contains("whole numbers"));
        assert!(error("sort=bw_wins&filter=bw_wins").contains("must look like"));
        assert!(error("sort=bw_wins&filter=bw_wins%3D%3E1").contains("not a valid value"));
        assert!(error("sort=bw_wins&filter=bw_fkdr%3ENaN").contains("not a valid value"));
        assert_eq!(error("sort=bw_wins&order=up"), "order must be asc or desc");
        assert_eq!(error("sort=bw_wins&limit=0"), "limit must be 1 to 100");
        assert_eq!(error("sort=bw_wins&limit=101"), "limit must be 1 to 100");
        assert_eq!(
            error("sort=bw_wins&rank=0"),
            "rank must be a whole number from 1 to 1000000 on this board"
        );
        assert!(parse_search("sort=bw_wins&rank=1000000").is_ok());
        assert_eq!(
            error("sort=bw_wins&rank=1000001"),
            "rank must be a whole number from 1 to 1000000 on this board"
        );
        assert!(parse_search("sort=sw_kdr&rank=10000").is_ok());
        assert_eq!(
            error("sort=sw_kdr&rank=10001"),
            "rank must be a whole number from 1 to 10000 on this board"
        );
        assert_eq!(
            error("sort=bw_wins&filter=karma%3E0&rank=2000000000"),
            "rank must be a whole number from 1 to 10000 on this board"
        );
        assert_eq!(
            error("sort=bw_wins&rank=5&player=Notch"),
            "Pass at most one of after, rank and player"
        );
        let eleven = "&filter=bw_wins%3E1".repeat(11);
        assert_eq!(
            error(&format!("sort=bw_wins{eleven}")),
            "At most 10 filters"
        );
    }

    #[test]
    fn cursors_round_trip_exact_values_for_their_own_sort_only() {
        let (fkdr, _) = parse_search("sort=bw_fkdr").unwrap();
        let position = Position {
            value: StatValue::Ratio(2.0 / 3.0),
            id: 41,
        };
        let cursor = encode_cursor(&fkdr, position, 120);
        let (_, next) = parse_search(&format!("sort=bw_fkdr&after={cursor}")).unwrap();
        assert_eq!(
            next,
            Anchor::After {
                position,
                rank: 120
            }
        );

        assert_eq!(
            error(&format!("sort=bw_wins&after={cursor}")),
            "Invalid cursor for this sort"
        );
        assert_eq!(
            error(&format!("sort=bw_fkdr&order=asc&after={cursor}")),
            "Invalid cursor for this sort"
        );
        assert_eq!(
            error("sort=bw_fkdr&after=not-a-cursor"),
            "Invalid cursor for this sort"
        );
        let forged = encode_cursor(&fkdr, position, i64::MAX);
        assert_eq!(
            error(&format!("sort=bw_fkdr&after={forged}")),
            "Invalid cursor for this sort"
        );
    }

    async fn router() -> Option<(axum::Router, AppState)> {
        dotenvy::dotenv().ok();
        let db = Database::connect(&std::env::var("DATABASE_URL").ok()?)
            .await
            .ok()?;
        let redis = RedisPool::connect(&std::env::var("REDIS_URL").ok()?)
            .await
            .ok()?;
        let state = AppState::new(
            db,
            None,
            MojangClient::new(redis.connection()),
            None,
            Some(INTERNAL_KEY.into()),
            redis,
            None,
            None,
            None,
        );
        let (request_log, _log) = reqlog::channel();
        Some((crate::build_router(state.clone(), request_log), state))
    }

    async fn get(router: &axum::Router, uri: &str, key: Option<&str>) -> (u16, Value) {
        let mut request = Request::get(uri);
        if let Some(key) = key {
            request = request.header("x-api-key", key);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn pages_through_matching_players_over_http() {
        let Some((router, state)) = router().await else {
            return;
        };
        let marker = 1_500_000_000 + i64::from(chrono::Utc::now().timestamp_subsec_nanos() % 1000);
        let base = chrono::Utc::now().timestamp_nanos_opt().unwrap() as u128 * 1000;
        // Version 4 shaped, since `player` only accepts real player UUIDs.
        let uuids: Vec<String> = (0..3u128)
            .map(|n| {
                let hex = format!("{:032x}", base + n);
                format!("{}4{}8{}", &hex[..12], &hex[13..16], &hex[17..])
            })
            .collect();
        sqlx::query(
            "WITH new AS (
                 INSERT INTO players (uuid) SELECT u FROM UNNEST($1::text[]) AS u RETURNING uuid
             )
             INSERT INTO player_current (uuid, updated_at, data)
             SELECT uuid, now(), jsonb_build_object('karma', $2::bigint, 'stats', jsonb_build_object(
                 'Bedwars', jsonb_build_object('final_kills_bedwars', 10, 'final_deaths_bedwars', 3)))
             FROM new",
        )
        .bind(&uuids)
        .bind(marker)
        .execute(state.db.pool())
        .await
        .unwrap();

        let query = format!("/v3/player/search?sort=bw_fkdr&filter=karma%3D{marker}&limit=2");
        let unauthorized = get(&router, &query, None).await;
        let first = get(&router, &query, Some(INTERNAL_KEY)).await;
        let next = first.1["next"].as_str().unwrap_or_default().to_string();
        let second = get(
            &router,
            &format!("{query}&after={next}"),
            Some(INTERNAL_KEY),
        )
        .await;
        let jumped = get(&router, &format!("{query}&rank=2"), Some(INTERNAL_KEY)).await;
        let last = second.1["players"][0]["uuid"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let found = get(
            &router,
            &format!("{query}&player={last}"),
            Some(INTERNAL_KEY),
        )
        .await;
        let absent = get(
            &router,
            &format!("{query}&player=ffffffffffff4fff8fffffffffffffff"),
            Some(INTERNAL_KEY),
        )
        .await;
        let unknown = get(&router, "/v3/player/search?sort=uuid", Some(INTERNAL_KEY)).await;
        sqlx::query("DELETE FROM players WHERE uuid = ANY($1)")
            .bind(&uuids)
            .execute(state.db.pool())
            .await
            .unwrap();

        assert_eq!(unauthorized.0, 401);
        assert_eq!(first.0, 200);
        assert_eq!(first.1["players"].as_array().unwrap().len(), 2);
        assert_eq!(first.1["players"][0]["value"], 10.0 / 3.0);
        assert_eq!(second.0, 200);
        assert_eq!(second.1["players"].as_array().unwrap().len(), 1);
        assert_eq!(second.1.get("next"), None);
        let mut seen: Vec<String> = [&first.1, &second.1]
            .iter()
            .flat_map(|page| page["players"].as_array().unwrap())
            .map(|player| player["uuid"].as_str().unwrap().to_string())
            .collect();
        let ranks = |page: &Value| -> Vec<i64> {
            page["players"]
                .as_array()
                .unwrap()
                .iter()
                .map(|player| player["rank"].as_i64().unwrap())
                .collect()
        };
        assert_eq!((jumped.0, found.0), (200, 200), "{jumped:?} {found:?}");
        assert_eq!(ranks(&first.1), [1, 2]);
        assert_eq!(ranks(&second.1), [3]);
        assert_eq!(ranks(&jumped.1), [2, 3]);
        assert_eq!(
            jumped.1["players"][0]["uuid"],
            first.1["players"][1]["uuid"]
        );
        assert_eq!(ranks(&found.1), [3]);
        assert_eq!(found.1["players"][0]["uuid"], last.as_str());
        assert_eq!(absent.0, 404);
        seen.sort();
        assert_eq!(seen, uuids);
        assert_eq!(
            unknown,
            (400, serde_json::json!({"error": "Unknown stat `uuid`"}))
        );
    }
}
