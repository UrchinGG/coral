use axum::extract::{RawQuery, State};
use axum::routing::get;
use axum::{Extension, Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use utoipa::ToSchema;

use database::{
    CacheRepository, Comparison, Direction, Filter, PlayerStatsRepository, Position, Search, Stat,
    StatValue, permissions,
};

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
    ),
    responses(
        (status = 200, description = "One page of players", body = PlayerSearchResponse),
        (status = 400, description = "Unknown stat, malformed filter, or bad cursor", body = ErrorResponse),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 403, description = "Missing the Player Data permission", body = ErrorResponse),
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
    let search = parse_search(query.as_deref().unwrap_or(""))?;
    let ranked = PlayerStatsRepository::new(state.db.pool())
        .search(&search)
        .await?;
    let next = match ranked.last() {
        Some(last) if ranked.len() as i64 == search.limit => {
            Some(encode_cursor(&search, last.position))
        }
        _ => None,
    };
    let uuids: Vec<String> = ranked.iter().map(|player| player.uuid.clone()).collect();
    let mut usernames = CacheRepository::new(state.db.pool())
        .usernames(&uuids)
        .await?;
    let players = ranked
        .into_iter()
        .map(|player| SearchedPlayer {
            username: usernames.remove(&player.uuid),
            uuid: player.uuid,
            value: player.position.value,
        })
        .collect();
    Ok(Json(PlayerSearchResponse { players, next }))
}

fn parse_search(query: &str) -> Result<Search, ApiError> {
    let mut filters = Vec::new();
    let (mut sort, mut order, mut limit, mut after) = (None, None, None, None);
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "filter" => filters.push(parse_filter(&value)?),
            "sort" => sort = Some(find_stat(&value)?),
            "order" => order = Some(value.into_owned()),
            "limit" => limit = Some(value.into_owned()),
            "after" => after = Some(value.into_owned()),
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
    let mut search = Search {
        filters,
        sort,
        direction,
        limit,
        after: None,
    };
    search.after = after
        .map(|cursor| decode_cursor(&search, &cursor))
        .transpose()?;
    Ok(search)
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
/// and carries the exact sort value, which prints and parses back unchanged.
fn encode_cursor(search: &Search, position: Position) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}:{}:{}:{}",
        search.sort.name,
        search.direction.key(),
        position.value,
        position.id
    ))
}

fn decode_cursor(search: &Search, cursor: &str) -> Result<Position, ApiError> {
    let invalid = || bad_request("Invalid cursor for this sort");
    let text = URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(invalid)?;
    let mut parts = text.split(':');
    let (Some(sort), Some(direction), Some(value), Some(id), None) = (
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
    Ok(Position {
        value: search.sort.parse_value(value).ok_or_else(invalid)?,
        id: id.parse().map_err(|_| invalid())?,
    })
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
        let search = parse_search(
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
        let search = parse_search("sort=bw_fkdr").unwrap();
        assert_eq!(search.sort.kind, StatKind::Ratio);
        assert_eq!(search.direction, Direction::Desc);
        assert_eq!(search.limit, DEFAULT_LIMIT);
        assert!(search.filters.is_empty() && search.after.is_none());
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
        let eleven = "&filter=bw_wins%3E1".repeat(11);
        assert_eq!(
            error(&format!("sort=bw_wins{eleven}")),
            "At most 10 filters"
        );
    }

    #[test]
    fn cursors_round_trip_exact_values_for_their_own_sort_only() {
        let fkdr = parse_search("sort=bw_fkdr").unwrap();
        let position = Position {
            value: StatValue::Ratio(2.0 / 3.0),
            id: 41,
        };
        let cursor = encode_cursor(&fkdr, position);
        let next = parse_search(&format!("sort=bw_fkdr&after={cursor}")).unwrap();
        assert_eq!(next.after, Some(position));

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
        let uuids: Vec<String> = (0..3u128).map(|n| format!("{:032x}", base + n)).collect();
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
        seen.sort();
        assert_eq!(seen, uuids);
        assert_eq!(
            unknown,
            (400, serde_json::json!({"error": "Unknown stat `uuid`"}))
        );
    }
}
