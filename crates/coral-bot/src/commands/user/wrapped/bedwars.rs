use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use hypixel::{BedwarsPlayerStats, extract_bedwars_stats};

const SHORT_WINDOW_DAYS: i64 = 183;

#[derive(Debug, Clone, PartialEq)]
pub struct BedwarsYear {
    pub since: DateTime<Utc>,
    pub star_before: u32,
    pub star_after: u32,
    pub wins: u64,
    pub final_kills: u64,
    pub fkdr_before: f64,
    pub fkdr_after: f64,
    pub short_window: bool,
}

impl BedwarsYear {
    pub fn stars_gained(&self) -> u64 {
        self.star_after.saturating_sub(self.star_before) as u64
    }
}

fn parse(player: &Value) -> Option<BedwarsPlayerStats> {
    extract_bedwars_stats("", player, None)
}

pub fn bedwars_year(
    before: &Value,
    before_at: DateTime<Utc>,
    after: &Value,
    end: DateTime<Utc>,
) -> Option<BedwarsYear> {
    let (old, new) = (parse(before)?, parse(after)?);
    Some(BedwarsYear {
        since: before_at,
        star_before: old.level,
        star_after: new.level,
        wins: new.overall.wins.saturating_sub(old.overall.wins),
        final_kills: new
            .overall
            .final_kills
            .saturating_sub(old.overall.final_kills),
        fkdr_before: old.overall.fkdr(),
        fkdr_after: new.overall.fkdr(),
        short_window: end - before_at < Duration::days(SHORT_WINDOW_DAYS),
    })
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{Value, json};

    use super::*;

    fn player(exp: u64, wins: u64, finals: u64, final_deaths: u64) -> Value {
        json!({"stats": {"Bedwars": {
            "Experience": exp,
            "wins_bedwars": wins,
            "final_kills_bedwars": finals,
            "final_deaths_bedwars": final_deaths,
        }}})
    }

    fn end() -> DateTime<Utc> {
        "2026-12-06T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn bedwars_year_none_without_baseline() {
        assert!(bedwars_year(&Value::Null, end(), &player(1, 1, 1, 1), end()).is_none());
        assert!(bedwars_year(&player(1, 1, 1, 1), end(), &Value::Null, end()).is_none());
        assert!(bedwars_year(&json!({"stats": {}}), end(), &player(1, 1, 1, 1), end()).is_none());
    }

    #[test]
    fn bedwars_year_flags_short_window() {
        let before = player(100_000, 50, 200, 100);
        let after = player(600_000, 150, 900, 300);
        let since = end() - Duration::days(100);
        let year = bedwars_year(&before, since, &after, end()).unwrap();
        assert!(year.short_window);
        assert_eq!(year.since, since);
        assert_eq!(
            year.stars_gained(),
            hypixel::calculate_level(600_000) - hypixel::calculate_level(100_000)
        );
        assert_eq!(year.wins, 100);
        assert_eq!(year.final_kills, 700);
        assert_eq!(year.fkdr_before, 2.0);
        assert_eq!(year.fkdr_after, 3.0);
    }

    #[test]
    fn bedwars_year_full_window_not_flagged() {
        let since = end() - Duration::days(340);
        let year = bedwars_year(&player(0, 0, 0, 0), since, &player(1, 1, 1, 1), end()).unwrap();
        assert!(!year.short_window);
    }
}
