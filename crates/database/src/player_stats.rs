//! Searching every cached player by their curated stats. `player_stats` holds
//! one narrow row per `player_current` row, written by a trigger on
//! `player_current` (migration 088), so the search never reads player JSON.

use std::fmt;

use serde::Serialize;
use sqlx::{PgPool, Postgres, QueryBuilder};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatKind {
    /// A whole-number column: a counter, a winstreak, or Bed Wars stars.
    Count,
    /// A double precision ratio of two counters, as Coral's `ratio()` computes it.
    Ratio,
}

/// A searchable stat. Its name is its `player_stats` column, so SQL only ever
/// sees names from [`STATS`], never request text.
#[derive(Debug, PartialEq, Eq)]
pub struct Stat {
    pub name: &'static str,
    pub kind: StatKind,
}

impl Stat {
    const fn count(name: &'static str) -> Self {
        Self {
            name,
            kind: StatKind::Count,
        }
    }

    const fn ratio(name: &'static str) -> Self {
        Self {
            name,
            kind: StatKind::Ratio,
        }
    }

    pub fn find(name: &str) -> Option<&'static Stat> {
        STATS.iter().find(|stat| stat.name == name)
    }

    /// A count takes only whole numbers; a ratio takes any finite decimal.
    pub fn parse_value(&self, text: &str) -> Option<StatValue> {
        match self.kind {
            StatKind::Count => text.parse().ok().map(StatValue::Count),
            StatKind::Ratio => text
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .map(StatValue::Ratio),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum StatValue {
    Count(i64),
    Ratio(f64),
}

/// Prints the value so that [`Stat::parse_value`] reads back the exact same
/// number: Rust prints an f64 as the shortest decimal that parses back to it.
impl fmt::Display for StatValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Count(value) => value.fmt(f),
            Self::Ratio(value) => value.fmt(f),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl Comparison {
    fn sql(self) -> &'static str {
        match self {
            Self::Lt => " < ",
            Self::Le => " <= ",
            Self::Eq => " = ",
            Self::Ge => " >= ",
            Self::Gt => " > ",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Asc,
    Desc,
}

impl Direction {
    pub fn key(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filter {
    pub stat: &'static Stat,
    pub comparison: Comparison,
    pub value: StatValue,
}

/// Where a page ends in the order (sort value, id). Both directions sort the
/// id the same way as the value, so the pair is unique and total.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub value: StatValue,
    pub id: i32,
}

#[derive(Debug, Clone)]
pub struct Search {
    pub filters: Vec<Filter>,
    pub sort: &'static Stat,
    pub direction: Direction,
    pub limit: i64,
    pub start: Start,
}

/// The boards migration 088 indexes.
const INDEXED_SORTS: [&str; 5] = [
    "bw_stars",
    "bw_final_kills",
    "bw_wins",
    "bw_fkdr",
    "duels_wins",
];

impl Search {
    /// The deepest place a page may start at by rank. Finding it reads the
    /// board down to it: the index of an indexed board, under 60 ms for a
    /// million places, or else every matching row sorted, which past ten
    /// thousand places costs as much as sorting the whole board.
    pub fn max_rank(&self) -> i64 {
        if self.filters.is_empty() && INDEXED_SORTS.contains(&self.sort.name) {
            1_000_000
        } else {
            10_000
        }
    }
}

/// Where a page starts in the board's order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Start {
    Top,
    After(Position),
    At(Position),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RankedPlayer {
    pub uuid: String,
    pub position: Position,
}

pub struct PlayerStatsRepository<'a> {
    pool: &'a PgPool,
}

impl<'a> PlayerStatsRepository<'a> {
    pub fn new(pool: &'a PgPool) -> Self {
        Self { pool }
    }

    /// Players with a value for `sort` that pass every filter, in (sort, id)
    /// order, starting at `search.start`.
    pub async fn search(&self, search: &Search) -> Result<Vec<RankedPlayer>, sqlx::Error> {
        let mut query = QueryBuilder::<Postgres>::new("SELECT uuid, id, ");
        query.push(search.sort.name);
        // Named apart from the column: ORDER BY a bare name would bind to this
        // double precision output, which no board index covers.
        query.push("::double precision AS value");
        push_board(&mut query, search);
        match search.start {
            Start::Top => {}
            Start::After(position) => push_side(&mut query, search, Side::After, position),
            Start::At(position) => push_side(&mut query, search, Side::AtOrAfter, position),
        }
        push_order(&mut query, search);
        query.push(" LIMIT ");
        query.push_bind(search.limit);

        let rows: Vec<(String, i32, f64)> = query.build_query_as().fetch_all(self.pool).await?;
        Ok(rows
            .into_iter()
            .map(|(uuid, id, value)| RankedPlayer {
                uuid,
                position: position(search.sort, id, value),
            })
            .collect())
    }

    /// The position of the player at `rank` (1 = top) on the board, if the
    /// board is that long. Reads only the board index when one covers it.
    pub async fn position_at_rank(
        &self,
        search: &Search,
        rank: i64,
    ) -> Result<Option<Position>, sqlx::Error> {
        let mut query = QueryBuilder::<Postgres>::new("SELECT id, ");
        query.push(search.sort.name);
        query.push("::double precision AS value");
        push_board(&mut query, search);
        push_order(&mut query, search);
        query.push(" OFFSET ");
        query.push_bind(rank - 1);
        query.push(" LIMIT 1");
        let row: Option<(i32, f64)> = query.build_query_as().fetch_optional(self.pool).await?;
        Ok(row.map(|(id, value)| position(search.sort, id, value)))
    }

    /// The player's position and rank (1 = top) on the board, or None when
    /// they have no value for the sort or fail a filter.
    pub async fn rank_of(
        &self,
        search: &Search,
        uuid: &str,
    ) -> Result<Option<(Position, i64)>, sqlx::Error> {
        let mut query = QueryBuilder::<Postgres>::new("SELECT id, ");
        query.push(search.sort.name);
        query.push("::double precision AS value");
        push_board(&mut query, search);
        query.push(" AND uuid = ");
        query.push_bind(uuid);
        let row: Option<(i32, f64)> = query.build_query_as().fetch_optional(self.pool).await?;
        let Some((id, value)) = row else {
            return Ok(None);
        };
        let at = position(search.sort, id, value);

        let mut ahead = QueryBuilder::<Postgres>::new("SELECT count(*)");
        push_board(&mut ahead, search);
        push_side(&mut ahead, search, Side::Before, at);
        let before: i64 = ahead.build_query_scalar().fetch_one(self.pool).await?;
        Ok(Some((at, before + 1)))
    }
}

fn push_board(query: &mut QueryBuilder<'_, Postgres>, search: &Search) {
    query.push(" FROM player_stats WHERE ");
    query.push(search.sort.name);
    query.push(" IS NOT NULL");
    for filter in &search.filters {
        query.push(" AND ");
        query.push(filter.stat.name);
        query.push(filter.comparison.sql());
        push_value(query, filter.value);
    }
}

enum Side {
    Before,
    After,
    AtOrAfter,
}

/// Keeps the rows on `side` of `position` in the board's order.
fn push_side(
    query: &mut QueryBuilder<'_, Postgres>,
    search: &Search,
    side: Side,
    position: Position,
) {
    query.push(" AND (");
    query.push(search.sort.name);
    query.push(match (search.direction, side) {
        (Direction::Asc, Side::Before) | (Direction::Desc, Side::After) => ", id) < (",
        (Direction::Asc, Side::After) | (Direction::Desc, Side::Before) => ", id) > (",
        (Direction::Asc, Side::AtOrAfter) => ", id) >= (",
        (Direction::Desc, Side::AtOrAfter) => ", id) <= (",
    });
    push_value(query, position.value);
    query.push(", ");
    query.push_bind(position.id);
    query.push(")");
}

// With a filter, sorting on `column + 0` keeps the planner from walking the
// board index in order and hoping matches come early. A filter that rarely
// holds near the top of a board made that walk read the whole board, slower
// than scanning the table.
fn push_order(query: &mut QueryBuilder<'_, Postgres>, search: &Search) {
    let direction = match search.direction {
        Direction::Asc => " ASC",
        Direction::Desc => " DESC",
    };
    query.push(" ORDER BY ");
    if search.filters.is_empty() {
        query.push(search.sort.name);
    } else {
        query.push("(");
        query.push(search.sort.name);
        query.push(" + 0)");
    }
    query.push(direction);
    query.push(", id");
    query.push(direction);
}

fn position(sort: &Stat, id: i32, value: f64) -> Position {
    Position {
        value: match sort.kind {
            StatKind::Count => StatValue::Count(value as i64),
            StatKind::Ratio => StatValue::Ratio(value),
        },
        id,
    }
}

fn push_value(query: &mut QueryBuilder<'_, Postgres>, value: StatValue) {
    match value {
        StatValue::Count(value) => query.push_bind(value),
        StatValue::Ratio(value) => query.push_bind(value),
    };
}

/// Writes `player_stats` for players stored before its trigger existed, a
/// short transaction per batch so live writes never wait long. Safe to stop and
/// rerun: a row the trigger wrote meanwhile is newer and is kept.
pub async fn backfill_player_stats(pool: &PgPool) -> Result<usize, sqlx::Error> {
    let mut after = String::new();
    let mut batches = 0;
    while let Some(last) =
        sqlx::query_scalar::<_, Option<String>>("SELECT backfill_player_stats($1, 500)")
            .bind(&after)
            .fetch_one(pool)
            .await?
    {
        after = last;
        batches += 1;
    }
    Ok(batches)
}

/// Column order matches migration 088.
pub const STATS: [Stat; 143] = [
    Stat::count("achievementpoints"),
    Stat::count("karma"),
    Stat::count("networkexp"),
    Stat::count("bw_experience"),
    Stat::count("bw_beds_broken"),
    Stat::count("bw_beds_lost"),
    Stat::count("bw_coins"),
    Stat::count("bw_deaths"),
    Stat::count("bw_solo_beds_broken"),
    Stat::count("bw_solo_beds_lost"),
    Stat::count("bw_solo_deaths"),
    Stat::count("bw_solo_final_deaths"),
    Stat::count("bw_solo_final_kills"),
    Stat::count("bw_solo_games_played"),
    Stat::count("bw_solo_kills"),
    Stat::count("bw_solo_losses"),
    Stat::count("bw_solo_wins"),
    Stat::count("bw_solo_winstreak"),
    Stat::count("bw_doubles_beds_broken"),
    Stat::count("bw_doubles_beds_lost"),
    Stat::count("bw_doubles_deaths"),
    Stat::count("bw_doubles_final_deaths"),
    Stat::count("bw_doubles_final_kills"),
    Stat::count("bw_doubles_games_played"),
    Stat::count("bw_doubles_kills"),
    Stat::count("bw_doubles_losses"),
    Stat::count("bw_doubles_wins"),
    Stat::count("bw_doubles_winstreak"),
    Stat::count("bw_final_deaths"),
    Stat::count("bw_final_kills"),
    Stat::count("bw_fours_beds_broken"),
    Stat::count("bw_fours_beds_lost"),
    Stat::count("bw_fours_deaths"),
    Stat::count("bw_fours_final_deaths"),
    Stat::count("bw_fours_final_kills"),
    Stat::count("bw_fours_games_played"),
    Stat::count("bw_fours_kills"),
    Stat::count("bw_fours_losses"),
    Stat::count("bw_fours_wins"),
    Stat::count("bw_fours_winstreak"),
    Stat::count("bw_threes_beds_broken"),
    Stat::count("bw_threes_beds_lost"),
    Stat::count("bw_threes_deaths"),
    Stat::count("bw_threes_final_deaths"),
    Stat::count("bw_threes_final_kills"),
    Stat::count("bw_threes_games_played"),
    Stat::count("bw_threes_kills"),
    Stat::count("bw_threes_losses"),
    Stat::count("bw_threes_wins"),
    Stat::count("bw_threes_winstreak"),
    Stat::count("bw_games_played"),
    Stat::count("bw_kills"),
    Stat::count("bw_losses"),
    Stat::count("bw_4v4_beds_broken"),
    Stat::count("bw_4v4_beds_lost"),
    Stat::count("bw_4v4_deaths"),
    Stat::count("bw_4v4_final_deaths"),
    Stat::count("bw_4v4_final_kills"),
    Stat::count("bw_4v4_games_played"),
    Stat::count("bw_4v4_kills"),
    Stat::count("bw_4v4_losses"),
    Stat::count("bw_4v4_wins"),
    Stat::count("bw_4v4_winstreak"),
    Stat::count("bw_wins"),
    Stat::count("bw_winstreak"),
    Stat::count("duels_best_overall_winstreak"),
    Stat::count("duels_bow_duel_deaths"),
    Stat::count("duels_bow_duel_kills"),
    Stat::count("duels_bow_duel_losses"),
    Stat::count("duels_bow_duel_wins"),
    Stat::count("duels_bridge_doubles_deaths"),
    Stat::count("duels_bridge_doubles_kills"),
    Stat::count("duels_bridge_doubles_losses"),
    Stat::count("duels_bridge_doubles_wins"),
    Stat::count("duels_bridge_duel_deaths"),
    Stat::count("duels_bridge_duel_kills"),
    Stat::count("duels_bridge_duel_losses"),
    Stat::count("duels_bridge_duel_wins"),
    Stat::count("duels_classic_duel_deaths"),
    Stat::count("duels_classic_duel_kills"),
    Stat::count("duels_classic_duel_losses"),
    Stat::count("duels_classic_duel_wins"),
    Stat::count("duels_current_winstreak"),
    Stat::count("duels_deaths"),
    Stat::count("duels_games_played"),
    Stat::count("duels_kills"),
    Stat::count("duels_losses"),
    Stat::count("duels_op_duel_deaths"),
    Stat::count("duels_op_duel_kills"),
    Stat::count("duels_op_duel_losses"),
    Stat::count("duels_op_duel_wins"),
    Stat::count("duels_sumo_duel_deaths"),
    Stat::count("duels_sumo_duel_kills"),
    Stat::count("duels_sumo_duel_losses"),
    Stat::count("duels_sumo_duel_wins"),
    Stat::count("duels_uhc_duel_deaths"),
    Stat::count("duels_uhc_duel_kills"),
    Stat::count("duels_uhc_duel_losses"),
    Stat::count("duels_uhc_duel_wins"),
    Stat::count("duels_wins"),
    Stat::count("sw_deaths"),
    Stat::count("sw_deaths_solo"),
    Stat::count("sw_deaths_team"),
    Stat::count("sw_games_played"),
    Stat::count("sw_kills"),
    Stat::count("sw_kills_solo"),
    Stat::count("sw_kills_team"),
    Stat::count("sw_losses"),
    Stat::count("sw_losses_solo"),
    Stat::count("sw_losses_team"),
    Stat::count("sw_skywars_experience"),
    Stat::count("sw_wins"),
    Stat::count("sw_wins_solo"),
    Stat::count("sw_wins_team"),
    Stat::count("bw_stars"),
    Stat::ratio("bw_fkdr"),
    Stat::ratio("bw_wlr"),
    Stat::ratio("bw_kdr"),
    Stat::ratio("bw_bblr"),
    Stat::ratio("bw_solo_fkdr"),
    Stat::ratio("bw_solo_wlr"),
    Stat::ratio("bw_solo_kdr"),
    Stat::ratio("bw_solo_bblr"),
    Stat::ratio("bw_doubles_fkdr"),
    Stat::ratio("bw_doubles_wlr"),
    Stat::ratio("bw_doubles_kdr"),
    Stat::ratio("bw_doubles_bblr"),
    Stat::ratio("bw_threes_fkdr"),
    Stat::ratio("bw_threes_wlr"),
    Stat::ratio("bw_threes_kdr"),
    Stat::ratio("bw_threes_bblr"),
    Stat::ratio("bw_fours_fkdr"),
    Stat::ratio("bw_fours_wlr"),
    Stat::ratio("bw_fours_kdr"),
    Stat::ratio("bw_fours_bblr"),
    Stat::ratio("bw_4v4_fkdr"),
    Stat::ratio("bw_4v4_wlr"),
    Stat::ratio("bw_4v4_kdr"),
    Stat::ratio("bw_4v4_bblr"),
    Stat::ratio("duels_wlr"),
    Stat::ratio("duels_kdr"),
    Stat::ratio("sw_wlr"),
    Stat::ratio("sw_kdr"),
];

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{CacheRepository, convert_legacy_snapshots};

    async fn test_pool() -> Option<PgPool> {
        dotenvy::dotenv().ok();
        let url = std::env::var("DATABASE_URL").ok()?;
        PgPool::connect(&url).await.ok()
    }

    fn fresh_uuids(count: usize) -> Vec<String> {
        let base = chrono::Utc::now().timestamp_nanos_opt().unwrap() as u128 * 1000;
        (0..count as u128)
            .map(|n| format!("{:032x}", base + n))
            .collect()
    }

    async fn stats_row(pool: &PgPool, uuid: &str) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(s) FROM player_stats s WHERE uuid = $1")
            .bind(uuid)
            .fetch_optional(pool)
            .await
            .unwrap()
            .unwrap_or(Value::Null)
    }

    async fn forget(pool: &PgPool, uuids: &[String]) {
        for table in ["player_history", "player_snapshots", "players"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE uuid = ANY($1)"))
                .bind(uuids)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    #[test]
    fn stat_names_come_only_from_the_registry() {
        assert_eq!(Stat::find("bw_fkdr").unwrap().kind, StatKind::Ratio);
        assert_eq!(Stat::find("bw_stars").unwrap().kind, StatKind::Count);
        assert_eq!(Stat::find("bw_stars; DROP TABLE players"), None);
        assert_eq!(Stat::find("uuid"), None);
        assert_eq!(Stat::find("id"), None);
    }

    #[test]
    fn counts_take_whole_numbers_and_ratios_take_finite_decimals() {
        let wins = Stat::find("bw_wins").unwrap();
        let fkdr = Stat::find("bw_fkdr").unwrap();
        assert_eq!(wins.parse_value("500"), Some(StatValue::Count(500)));
        assert_eq!(wins.parse_value("3.3"), None);
        assert_eq!(wins.parse_value("ten"), None);
        assert_eq!(fkdr.parse_value("3.3"), Some(StatValue::Ratio(3.3)));
        assert_eq!(fkdr.parse_value("2"), Some(StatValue::Ratio(2.0)));
        assert_eq!(fkdr.parse_value("NaN"), None);
        assert_eq!(fkdr.parse_value("inf"), None);
    }

    #[test]
    fn ratio_values_print_back_to_the_same_number() {
        let fkdr = Stat::find("bw_fkdr").unwrap();
        for numerator in 0..300u32 {
            for denominator in 1..40u32 {
                let value = StatValue::Ratio(f64::from(numerator) / f64::from(denominator));
                assert_eq!(fkdr.parse_value(&value.to_string()), Some(value));
            }
        }
    }

    #[tokio::test]
    async fn registry_matches_the_table() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let mut columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT column_name::text, data_type::text FROM information_schema.columns
             WHERE table_name = 'player_stats' AND column_name NOT IN ('uuid', 'id')",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let mut registry: Vec<(String, String)> = STATS
            .iter()
            .map(|stat| {
                let sql_type = match stat.kind {
                    StatKind::Count => "integer",
                    StatKind::Ratio => "double precision",
                };
                (stat.name.to_string(), sql_type.to_string())
            })
            .collect();
        columns.sort();
        registry.sort();
        assert_eq!(columns, registry);
    }

    #[tokio::test]
    async fn stats_read_hypixel_json_the_way_coral_shows_it() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuids(1).remove(0);
        let cache = CacheRepository::new(&pool);
        let player = json!({
            "networkExp": 1234567.5,
            "karma": 100,
            "achievements": {"bedwars_level": 7},
            "stats": {
                "Bedwars": {
                    "Experience": 5187929.0,
                    "wins_bedwars": 57212.0,
                    "losses_bedwars": -3,
                    "final_kills_bedwars": 33,
                    "final_deaths_bedwars": 10,
                    "eight_one_winstreak": 4
                },
                "SkyWars": {"skywars_experience": 115937.8, "wins": 2}
            }
        });
        cache
            .store_snapshot(&uuid, &player, None, None)
            .await
            .unwrap();
        let first = stats_row(&pool, &uuid).await;

        let mut levelled_by_achievement = player.clone();
        levelled_by_achievement["stats"]["Bedwars"]
            .as_object_mut()
            .unwrap()
            .remove("Experience");
        cache
            .store_snapshot(&uuid, &levelled_by_achievement, None, None)
            .await
            .unwrap();
        let fallback = stats_row(&pool, &uuid).await;

        let mut no_bedwars = player.clone();
        no_bedwars["stats"]
            .as_object_mut()
            .unwrap()
            .remove("Bedwars");
        cache
            .store_snapshot(&uuid, &no_bedwars, None, None)
            .await
            .unwrap();
        let without_bedwars = stats_row(&pool, &uuid).await;
        forget(&pool, std::slice::from_ref(&uuid)).await;

        assert_eq!(first["networkexp"], 1234567);
        assert_eq!(first["karma"], 100);
        assert_eq!(first["achievementpoints"], 0);
        assert_eq!(first["bw_wins"], 57212);
        assert_eq!(first["sw_skywars_experience"], 115937);
        assert_eq!(first["bw_losses"], 0);
        assert_eq!(first["bw_kills"], 0);
        assert_eq!(first["bw_wlr"], 57212.0);
        assert_eq!(first["bw_fkdr"], 3.3);
        assert_eq!(first["bw_kdr"], 0.0);
        assert_eq!(first["bw_winstreak"], Value::Null);
        assert_eq!(first["bw_solo_winstreak"], 4);
        assert_eq!(first["bw_stars"], 1066);
        assert_eq!(first["sw_wins"], 2);
        assert_eq!(first["sw_kdr"], 0.0);
        assert_eq!(first["duels_wins"], Value::Null);
        assert_eq!(first["duels_wlr"], Value::Null);
        assert_eq!(fallback["bw_stars"], 7);
        assert_eq!(fallback["bw_experience"], 0);
        assert_eq!(without_bedwars["bw_stars"], Value::Null);
        assert_eq!(without_bedwars["bw_wins"], Value::Null);
        assert_eq!(without_bedwars["bw_fkdr"], Value::Null);
        assert_eq!(without_bedwars["sw_wins"], 2);
    }

    #[tokio::test]
    async fn legacy_conversion_also_writes_stats() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuids(1).remove(0);
        sqlx::query(
            "INSERT INTO player_snapshots (uuid, timestamp, source, username, is_baseline, data)
             VALUES ($1, now(), 'api', 'Legacy', true, $2)",
        )
        .bind(&uuid)
        .bind(json!({"stats": {"Bedwars": {"wins_bedwars": 9, "losses_bedwars": 2}}}))
        .execute(&pool)
        .await
        .unwrap();
        convert_legacy_snapshots(&pool).await.unwrap();
        let row = stats_row(&pool, &uuid).await;
        forget(&pool, std::slice::from_ref(&uuid)).await;

        assert_eq!(row["bw_wins"], 9);
        assert_eq!(row["bw_wlr"], 4.5);
    }
    /// Where each count column reads from, written out apart from the migration.
    const STAT_SOURCES: [(&str, &str); 114] = [
        ("achievementpoints", "achievementPoints"),
        ("karma", "karma"),
        ("networkexp", "networkExp"),
        ("bw_experience", "stats.Bedwars.Experience"),
        ("bw_beds_broken", "stats.Bedwars.beds_broken_bedwars"),
        ("bw_beds_lost", "stats.Bedwars.beds_lost_bedwars"),
        ("bw_coins", "stats.Bedwars.coins"),
        ("bw_deaths", "stats.Bedwars.deaths_bedwars"),
        (
            "bw_solo_beds_broken",
            "stats.Bedwars.eight_one_beds_broken_bedwars",
        ),
        (
            "bw_solo_beds_lost",
            "stats.Bedwars.eight_one_beds_lost_bedwars",
        ),
        ("bw_solo_deaths", "stats.Bedwars.eight_one_deaths_bedwars"),
        (
            "bw_solo_final_deaths",
            "stats.Bedwars.eight_one_final_deaths_bedwars",
        ),
        (
            "bw_solo_final_kills",
            "stats.Bedwars.eight_one_final_kills_bedwars",
        ),
        (
            "bw_solo_games_played",
            "stats.Bedwars.eight_one_games_played_bedwars",
        ),
        ("bw_solo_kills", "stats.Bedwars.eight_one_kills_bedwars"),
        ("bw_solo_losses", "stats.Bedwars.eight_one_losses_bedwars"),
        ("bw_solo_wins", "stats.Bedwars.eight_one_wins_bedwars"),
        ("bw_solo_winstreak", "stats.Bedwars.eight_one_winstreak"),
        (
            "bw_doubles_beds_broken",
            "stats.Bedwars.eight_two_beds_broken_bedwars",
        ),
        (
            "bw_doubles_beds_lost",
            "stats.Bedwars.eight_two_beds_lost_bedwars",
        ),
        (
            "bw_doubles_deaths",
            "stats.Bedwars.eight_two_deaths_bedwars",
        ),
        (
            "bw_doubles_final_deaths",
            "stats.Bedwars.eight_two_final_deaths_bedwars",
        ),
        (
            "bw_doubles_final_kills",
            "stats.Bedwars.eight_two_final_kills_bedwars",
        ),
        (
            "bw_doubles_games_played",
            "stats.Bedwars.eight_two_games_played_bedwars",
        ),
        ("bw_doubles_kills", "stats.Bedwars.eight_two_kills_bedwars"),
        (
            "bw_doubles_losses",
            "stats.Bedwars.eight_two_losses_bedwars",
        ),
        ("bw_doubles_wins", "stats.Bedwars.eight_two_wins_bedwars"),
        ("bw_doubles_winstreak", "stats.Bedwars.eight_two_winstreak"),
        ("bw_final_deaths", "stats.Bedwars.final_deaths_bedwars"),
        ("bw_final_kills", "stats.Bedwars.final_kills_bedwars"),
        (
            "bw_fours_beds_broken",
            "stats.Bedwars.four_four_beds_broken_bedwars",
        ),
        (
            "bw_fours_beds_lost",
            "stats.Bedwars.four_four_beds_lost_bedwars",
        ),
        ("bw_fours_deaths", "stats.Bedwars.four_four_deaths_bedwars"),
        (
            "bw_fours_final_deaths",
            "stats.Bedwars.four_four_final_deaths_bedwars",
        ),
        (
            "bw_fours_final_kills",
            "stats.Bedwars.four_four_final_kills_bedwars",
        ),
        (
            "bw_fours_games_played",
            "stats.Bedwars.four_four_games_played_bedwars",
        ),
        ("bw_fours_kills", "stats.Bedwars.four_four_kills_bedwars"),
        ("bw_fours_losses", "stats.Bedwars.four_four_losses_bedwars"),
        ("bw_fours_wins", "stats.Bedwars.four_four_wins_bedwars"),
        ("bw_fours_winstreak", "stats.Bedwars.four_four_winstreak"),
        (
            "bw_threes_beds_broken",
            "stats.Bedwars.four_three_beds_broken_bedwars",
        ),
        (
            "bw_threes_beds_lost",
            "stats.Bedwars.four_three_beds_lost_bedwars",
        ),
        (
            "bw_threes_deaths",
            "stats.Bedwars.four_three_deaths_bedwars",
        ),
        (
            "bw_threes_final_deaths",
            "stats.Bedwars.four_three_final_deaths_bedwars",
        ),
        (
            "bw_threes_final_kills",
            "stats.Bedwars.four_three_final_kills_bedwars",
        ),
        (
            "bw_threes_games_played",
            "stats.Bedwars.four_three_games_played_bedwars",
        ),
        ("bw_threes_kills", "stats.Bedwars.four_three_kills_bedwars"),
        (
            "bw_threes_losses",
            "stats.Bedwars.four_three_losses_bedwars",
        ),
        ("bw_threes_wins", "stats.Bedwars.four_three_wins_bedwars"),
        ("bw_threes_winstreak", "stats.Bedwars.four_three_winstreak"),
        ("bw_games_played", "stats.Bedwars.games_played_bedwars"),
        ("bw_kills", "stats.Bedwars.kills_bedwars"),
        ("bw_losses", "stats.Bedwars.losses_bedwars"),
        (
            "bw_4v4_beds_broken",
            "stats.Bedwars.two_four_beds_broken_bedwars",
        ),
        (
            "bw_4v4_beds_lost",
            "stats.Bedwars.two_four_beds_lost_bedwars",
        ),
        ("bw_4v4_deaths", "stats.Bedwars.two_four_deaths_bedwars"),
        (
            "bw_4v4_final_deaths",
            "stats.Bedwars.two_four_final_deaths_bedwars",
        ),
        (
            "bw_4v4_final_kills",
            "stats.Bedwars.two_four_final_kills_bedwars",
        ),
        (
            "bw_4v4_games_played",
            "stats.Bedwars.two_four_games_played_bedwars",
        ),
        ("bw_4v4_kills", "stats.Bedwars.two_four_kills_bedwars"),
        ("bw_4v4_losses", "stats.Bedwars.two_four_losses_bedwars"),
        ("bw_4v4_wins", "stats.Bedwars.two_four_wins_bedwars"),
        ("bw_4v4_winstreak", "stats.Bedwars.two_four_winstreak"),
        ("bw_wins", "stats.Bedwars.wins_bedwars"),
        ("bw_winstreak", "stats.Bedwars.winstreak"),
        (
            "duels_best_overall_winstreak",
            "stats.Duels.best_overall_winstreak",
        ),
        ("duels_bow_duel_deaths", "stats.Duels.bow_duel_deaths"),
        ("duels_bow_duel_kills", "stats.Duels.bow_duel_kills"),
        ("duels_bow_duel_losses", "stats.Duels.bow_duel_losses"),
        ("duels_bow_duel_wins", "stats.Duels.bow_duel_wins"),
        (
            "duels_bridge_doubles_deaths",
            "stats.Duels.bridge_doubles_deaths",
        ),
        (
            "duels_bridge_doubles_kills",
            "stats.Duels.bridge_doubles_kills",
        ),
        (
            "duels_bridge_doubles_losses",
            "stats.Duels.bridge_doubles_losses",
        ),
        (
            "duels_bridge_doubles_wins",
            "stats.Duels.bridge_doubles_wins",
        ),
        ("duels_bridge_duel_deaths", "stats.Duels.bridge_duel_deaths"),
        ("duels_bridge_duel_kills", "stats.Duels.bridge_duel_kills"),
        ("duels_bridge_duel_losses", "stats.Duels.bridge_duel_losses"),
        ("duels_bridge_duel_wins", "stats.Duels.bridge_duel_wins"),
        (
            "duels_classic_duel_deaths",
            "stats.Duels.classic_duel_deaths",
        ),
        ("duels_classic_duel_kills", "stats.Duels.classic_duel_kills"),
        (
            "duels_classic_duel_losses",
            "stats.Duels.classic_duel_losses",
        ),
        ("duels_classic_duel_wins", "stats.Duels.classic_duel_wins"),
        ("duels_current_winstreak", "stats.Duels.current_winstreak"),
        ("duels_deaths", "stats.Duels.deaths"),
        ("duels_games_played", "stats.Duels.games_played_duels"),
        ("duels_kills", "stats.Duels.kills"),
        ("duels_losses", "stats.Duels.losses"),
        ("duels_op_duel_deaths", "stats.Duels.op_duel_deaths"),
        ("duels_op_duel_kills", "stats.Duels.op_duel_kills"),
        ("duels_op_duel_losses", "stats.Duels.op_duel_losses"),
        ("duels_op_duel_wins", "stats.Duels.op_duel_wins"),
        ("duels_sumo_duel_deaths", "stats.Duels.sumo_duel_deaths"),
        ("duels_sumo_duel_kills", "stats.Duels.sumo_duel_kills"),
        ("duels_sumo_duel_losses", "stats.Duels.sumo_duel_losses"),
        ("duels_sumo_duel_wins", "stats.Duels.sumo_duel_wins"),
        ("duels_uhc_duel_deaths", "stats.Duels.uhc_duel_deaths"),
        ("duels_uhc_duel_kills", "stats.Duels.uhc_duel_kills"),
        ("duels_uhc_duel_losses", "stats.Duels.uhc_duel_losses"),
        ("duels_uhc_duel_wins", "stats.Duels.uhc_duel_wins"),
        ("duels_wins", "stats.Duels.wins"),
        ("sw_deaths", "stats.SkyWars.deaths"),
        ("sw_deaths_solo", "stats.SkyWars.deaths_solo"),
        ("sw_deaths_team", "stats.SkyWars.deaths_team"),
        ("sw_games_played", "stats.SkyWars.games_played_skywars"),
        ("sw_kills", "stats.SkyWars.kills"),
        ("sw_kills_solo", "stats.SkyWars.kills_solo"),
        ("sw_kills_team", "stats.SkyWars.kills_team"),
        ("sw_losses", "stats.SkyWars.losses"),
        ("sw_losses_solo", "stats.SkyWars.losses_solo"),
        ("sw_losses_team", "stats.SkyWars.losses_team"),
        ("sw_skywars_experience", "stats.SkyWars.skywars_experience"),
        ("sw_wins", "stats.SkyWars.wins"),
        ("sw_wins_solo", "stats.SkyWars.wins_solo"),
        ("sw_wins_team", "stats.SkyWars.wins_team"),
    ];

    /// Each ratio column with the count columns it divides.
    const RATIO_SOURCES: [(&str, &str, &str); 28] = [
        ("bw_fkdr", "bw_final_kills", "bw_final_deaths"),
        ("bw_wlr", "bw_wins", "bw_losses"),
        ("bw_kdr", "bw_kills", "bw_deaths"),
        ("bw_bblr", "bw_beds_broken", "bw_beds_lost"),
        (
            "bw_solo_fkdr",
            "bw_solo_final_kills",
            "bw_solo_final_deaths",
        ),
        ("bw_solo_wlr", "bw_solo_wins", "bw_solo_losses"),
        ("bw_solo_kdr", "bw_solo_kills", "bw_solo_deaths"),
        ("bw_solo_bblr", "bw_solo_beds_broken", "bw_solo_beds_lost"),
        (
            "bw_doubles_fkdr",
            "bw_doubles_final_kills",
            "bw_doubles_final_deaths",
        ),
        ("bw_doubles_wlr", "bw_doubles_wins", "bw_doubles_losses"),
        ("bw_doubles_kdr", "bw_doubles_kills", "bw_doubles_deaths"),
        (
            "bw_doubles_bblr",
            "bw_doubles_beds_broken",
            "bw_doubles_beds_lost",
        ),
        (
            "bw_threes_fkdr",
            "bw_threes_final_kills",
            "bw_threes_final_deaths",
        ),
        ("bw_threes_wlr", "bw_threes_wins", "bw_threes_losses"),
        ("bw_threes_kdr", "bw_threes_kills", "bw_threes_deaths"),
        (
            "bw_threes_bblr",
            "bw_threes_beds_broken",
            "bw_threes_beds_lost",
        ),
        (
            "bw_fours_fkdr",
            "bw_fours_final_kills",
            "bw_fours_final_deaths",
        ),
        ("bw_fours_wlr", "bw_fours_wins", "bw_fours_losses"),
        ("bw_fours_kdr", "bw_fours_kills", "bw_fours_deaths"),
        (
            "bw_fours_bblr",
            "bw_fours_beds_broken",
            "bw_fours_beds_lost",
        ),
        ("bw_4v4_fkdr", "bw_4v4_final_kills", "bw_4v4_final_deaths"),
        ("bw_4v4_wlr", "bw_4v4_wins", "bw_4v4_losses"),
        ("bw_4v4_kdr", "bw_4v4_kills", "bw_4v4_deaths"),
        ("bw_4v4_bblr", "bw_4v4_beds_broken", "bw_4v4_beds_lost"),
        ("duels_wlr", "duels_wins", "duels_losses"),
        ("duels_kdr", "duels_kills", "duels_deaths"),
        ("sw_wlr", "sw_wins", "sw_losses"),
        ("sw_kdr", "sw_kills", "sw_deaths"),
    ];

    /// A player whose every counted stat holds a value no other stat has, so a
    /// column that reads another column's key cannot pass unnoticed.
    fn player_with_distinct_stats(base: u64) -> (Value, Vec<(&'static str, u64)>) {
        let mut player = json!({});
        let mut expected = Vec::new();
        for (offset, (column, path)) in STAT_SOURCES.iter().enumerate() {
            let value = base + offset as u64;
            let mut keys = path.split('.').peekable();
            let mut node = &mut player;
            while let Some(key) = keys.next() {
                if keys.peek().is_none() {
                    node[key] = json!(value);
                } else {
                    node = &mut node[key];
                }
            }
            expected.push((*column, value));
        }
        (player, expected)
    }

    #[tokio::test]
    async fn every_writer_puts_each_stat_in_its_own_column() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let uuid = fresh_uuids(1).remove(0);
        let cache = CacheRepository::new(&pool);
        let mut rows = Vec::new();
        // The first store inserts the stats row and the second updates it.
        for base in [1_000, 5_000] {
            let (player, expected) = player_with_distinct_stats(base);
            cache
                .store_snapshot(&uuid, &player, None, None)
                .await
                .unwrap();
            rows.push((stats_row(&pool, &uuid).await, expected));
        }
        sqlx::query("DELETE FROM player_stats WHERE uuid = $1")
            .bind(&uuid)
            .execute(&pool)
            .await
            .unwrap();
        backfill_player_stats(&pool).await.unwrap();
        rows.push((
            stats_row(&pool, &uuid).await,
            player_with_distinct_stats(5_000).1,
        ));
        forget(&pool, std::slice::from_ref(&uuid)).await;

        for (row, expected) in rows {
            let count = |name: &str| {
                expected
                    .iter()
                    .find(|(column, _)| *column == name)
                    .unwrap()
                    .1
            };
            for (column, value) in &expected {
                assert_eq!(row[*column], *value, "{column}");
            }
            for (ratio, numerator, denominator) in RATIO_SOURCES {
                let value = count(numerator) as f64 / count(denominator).max(1) as f64;
                // to_jsonb turns float8 into numeric with 15 significant digits.
                let stored = row[ratio].as_f64().unwrap();
                assert!(
                    (stored - value).abs() <= value * 1e-14,
                    "{ratio}: {stored} != {value}"
                );
            }
            assert_eq!(
                row["bw_stars"],
                hypixel::calculate_level(count("bw_experience"))
            );
        }
    }

    /// Inserts players straight into player_current, the way coral-admin does,
    /// at the top of the bw_wins and bw_fkdr boards and in large tie groups.
    async fn tied_players(pool: &PgPool, count: usize, karma: i64) -> Vec<String> {
        let uuids = fresh_uuids(count);
        sqlx::query(
            "WITH new AS (
                 INSERT INTO players (uuid) SELECT u FROM UNNEST($1::text[]) AS u RETURNING uuid
             )
             INSERT INTO player_current (uuid, updated_at, data)
             SELECT uuid, now(), jsonb_build_object('karma', $2::bigint, 'stats', jsonb_build_object(
                 'Bedwars', jsonb_build_object(
                     'wins_bedwars', 2000000000 + n % 4,
                     'final_kills_bedwars', 2000000000,
                     'final_deaths_bedwars', (ARRAY[1, 2, 3, 6])[(n % 4)::int + 1])))
             FROM (SELECT uuid, row_number() OVER (ORDER BY uuid) AS n FROM new) numbered",
        )
        .bind(&uuids)
        .bind(karma)
        .execute(pool)
        .await
        .unwrap();
        uuids
    }

    async fn walk(pool: &PgPool, mut search: Search, page: i64, total: usize) -> Vec<String> {
        let repo = PlayerStatsRepository::new(pool);
        search.limit = page;
        let mut walked = Vec::new();
        while walked.len() < total {
            let rows = repo.search(&search).await.unwrap();
            let Some(last) = rows.last() else {
                break;
            };
            search.start = Start::After(last.position);
            walked.extend(rows.into_iter().map(|row| row.uuid));
        }
        walked.truncate(total);
        walked
    }

    async fn one_order_by(
        pool: &PgPool,
        uuids: &[String],
        sort: &Stat,
        direction: Direction,
    ) -> Vec<String> {
        let direction = match direction {
            Direction::Asc => "ASC",
            Direction::Desc => "DESC",
        };
        let column = sort.name;
        sqlx::query_scalar(&format!(
            "SELECT uuid FROM player_stats WHERE uuid = ANY($1)
             ORDER BY {column} {direction}, id {direction}"
        ))
        .bind(uuids)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn keyset_pages_walk_one_order_through_ties() {
        let Some(pool) = test_pool().await else {
            return;
        };
        let karma = 1_000_000_000 + chrono::Utc::now().timestamp_subsec_nanos() as i64;
        let uuids = tied_players(&pool, 120, karma).await;
        let marker = Filter {
            stat: Stat::find("karma").unwrap(),
            comparison: Comparison::Eq,
            value: StatValue::Count(karma),
        };
        let below_the_test_players = |sort: &Stat| match sort.kind {
            StatKind::Count => StatValue::Count(1_999_999_999),
            StatKind::Ratio => StatValue::Ratio(3e8),
        };
        let mut walks = Vec::new();
        for name in ["bw_wins", "bw_fkdr"] {
            let sort = Stat::find(name).unwrap();
            for direction in [Direction::Desc, Direction::Asc] {
                // Unfiltered, the test players hold the top of the board: a
                // descending walk starts at the top and an ascending one just
                // below them.
                let start = match direction {
                    Direction::Asc => Start::After(Position {
                        value: below_the_test_players(sort),
                        id: i32::MAX,
                    }),
                    Direction::Desc => Start::Top,
                };
                for filters in [vec![], vec![marker]] {
                    let search = Search {
                        filters,
                        sort,
                        direction,
                        limit: 0,
                        start,
                    };
                    walks.push((search.clone(), walk(&pool, search, 7, uuids.len()).await));
                }
            }
        }
        let mut expected = Vec::new();
        for (search, _) in &walks {
            expected.push(one_order_by(&pool, &uuids, search.sort, search.direction).await);
        }
        // Ranks are only checked filtered to the test players, whose board
        // starts at the top in both directions.
        let repo = PlayerStatsRepository::new(&pool);
        let mut ranks = Vec::new();
        for ((search, _), order) in walks.iter().zip(&expected) {
            if search.filters.is_empty() {
                continue;
            }
            let search = Search {
                limit: 1,
                ..search.clone()
            };
            for place in [1, 2, 60, 120] {
                let player = &order[place - 1];
                let rank = repo
                    .rank_of(&search, player)
                    .await
                    .unwrap()
                    .map(|(_, rank)| rank);
                let at = repo.position_at_rank(&search, place as i64).await.unwrap();
                let page = repo
                    .search(&Search {
                        start: Start::At(at.unwrap()),
                        ..search.clone()
                    })
                    .await
                    .unwrap();
                ranks.push((search.clone(), place, rank, page[0].uuid == *player));
            }
            let past_the_end = repo.position_at_rank(&search, 121).await.unwrap();
            let stranger = repo.rank_of(&search, &"f".repeat(32)).await.unwrap();
            ranks.push((
                search,
                0,
                None,
                past_the_end.is_none() && stranger.is_none(),
            ));
        }
        forget(&pool, &uuids).await;

        for (search, place, rank, found) in ranks {
            assert_eq!(rank, (place > 0).then_some(place as i64), "{search:?}");
            assert!(found, "{search:?} place {place}");
        }

        for ((search, walked), expected) in walks.iter().zip(&expected) {
            assert_eq!(walked.len(), uuids.len(), "{search:?}");
            assert_eq!(walked, expected, "{search:?}");
        }
    }
}
