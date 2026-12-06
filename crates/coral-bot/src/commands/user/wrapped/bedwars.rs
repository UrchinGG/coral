use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

use hypixel::{BedwarsPlayerStats, extract_bedwars_stats, ratio};
use mctext::MCText;

use crate::commands::stats::bedwars::cards::prestiges::{render_prestige, resolve_cosmetics};

const SHORT_WINDOW_DAYS: i64 = 183;
const STALE_DAYS: i64 = 30;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct BedwarsTotals {
    pub games_played: u64,
    pub wins: u64,
    pub losses: u64,
    pub kills: u64,
    pub deaths: u64,
    pub final_kills: u64,
    pub final_deaths: u64,
    pub beds_broken: u64,
    pub beds_lost: u64,
}

impl BedwarsTotals {
    fn from_stats(stats: &BedwarsPlayerStats) -> Self {
        let o = &stats.overall;
        Self {
            games_played: stats.games_played,
            wins: o.wins,
            losses: o.losses,
            kills: o.kills,
            deaths: o.deaths,
            final_kills: o.final_kills,
            final_deaths: o.final_deaths,
            beds_broken: o.beds_broken,
            beds_lost: o.beds_lost,
        }
    }

    pub fn wlr(&self) -> f64 {
        ratio(self.wins, self.losses)
    }

    pub fn kdr(&self) -> f64 {
        ratio(self.kills, self.deaths)
    }

    pub fn fkdr(&self) -> f64 {
        ratio(self.final_kills, self.final_deaths)
    }

    pub fn bblr(&self) -> f64 {
        ratio(self.beds_broken, self.beds_lost)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BedwarsYear {
    pub since: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub star_before: u32,
    pub star_after: u32,
    pub prestige_before: MCText,
    pub prestige_after: MCText,
    pub before: BedwarsTotals,
    pub after: BedwarsTotals,
    pub short_window: bool,
    pub stale: bool,
}

impl BedwarsYear {
    pub fn stars_gained(&self) -> u64 {
        self.star_after.saturating_sub(self.star_before) as u64
    }

    pub fn gained(&self, field: impl Fn(&BedwarsTotals) -> u64) -> u64 {
        field(&self.after).saturating_sub(field(&self.before))
    }
}

fn parse(player: &Value) -> Option<BedwarsPlayerStats> {
    extract_bedwars_stats("", player, None)
}

fn prestige(stats: &BedwarsPlayerStats) -> MCText {
    render_prestige(stats.level, &resolve_cosmetics(&stats.cosmetics))
}

pub fn bedwars_span(
    last_before: Option<DateTime<Utc>>,
    inside: &[DateTime<Utc>],
) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let latest = *inside.last()?;
    Some((last_before.or(inside.first().copied())?, latest))
}

pub fn bedwars_year(
    before: &Value,
    before_at: DateTime<Utc>,
    after: &Value,
    after_at: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Option<BedwarsYear> {
    let (old, new) = (parse(before)?, parse(after)?);
    let (before_totals, after_totals) = (
        BedwarsTotals::from_stats(&old),
        BedwarsTotals::from_stats(&new),
    );
    if old.level == new.level && before_totals == after_totals {
        return None;
    }
    Some(BedwarsYear {
        since: before_at,
        until: after_at,
        star_before: old.level,
        star_after: new.level,
        prestige_before: prestige(&old),
        prestige_after: prestige(&new),
        before: before_totals,
        after: after_totals,
        short_window: end - before_at < Duration::days(SHORT_WINDOW_DAYS),
        stale: end - after_at > Duration::days(STALE_DAYS),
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
    fn bedwars_year_none_when_nothing_changed() {
        let same = player(500_000, 40, 100, 50);
        let since = end() - Duration::days(400);
        assert!(bedwars_year(&same, since, &same, end(), end()).is_none());
    }

    #[test]
    fn bedwars_year_flags_a_stale_latest_snapshot() {
        let since = end() - Duration::days(300);
        let latest = end() - Duration::days(60);
        let year = bedwars_year(
            &player(100_000, 50, 200, 100),
            since,
            &player(200_000, 60, 260, 120),
            latest,
            end(),
        )
        .unwrap();
        assert!(year.stale);
        assert_eq!(year.until, latest);
        let fresh = bedwars_year(
            &player(100_000, 50, 200, 100),
            since,
            &player(200_000, 60, 260, 120),
            end() - Duration::days(2),
            end(),
        )
        .unwrap();
        assert!(!fresh.stale);
    }

    #[test]
    fn bedwars_span_needs_a_snapshot_inside_the_year() {
        let at = |d: i64| end() - Duration::days(d);
        assert_eq!(bedwars_span(Some(at(400)), &[]), None);
        assert_eq!(bedwars_span(None, &[]), None);
        assert_eq!(
            bedwars_span(Some(at(400)), &[at(200), at(10)]),
            Some((at(400), at(10)))
        );
        assert_eq!(
            bedwars_span(None, &[at(200), at(10)]),
            Some((at(200), at(10)))
        );
    }

    #[test]
    fn bedwars_year_none_without_baseline() {
        assert!(bedwars_year(&Value::Null, end(), &player(1, 1, 1, 1), end(), end()).is_none());
        assert!(bedwars_year(&player(1, 1, 1, 1), end(), &Value::Null, end(), end()).is_none());
        assert!(
            bedwars_year(
                &json!({"stats": {}}),
                end(),
                &player(1, 1, 1, 1),
                end(),
                end()
            )
            .is_none()
        );
    }

    #[test]
    fn bedwars_year_flags_short_window() {
        let before = player(100_000, 50, 200, 100);
        let after = player(600_000, 150, 900, 300);
        let since = end() - Duration::days(100);
        let year = bedwars_year(&before, since, &after, end(), end()).unwrap();
        assert!(year.short_window);
        assert_eq!(year.since, since);
        assert_eq!(
            year.stars_gained(),
            hypixel::calculate_level(600_000) - hypixel::calculate_level(100_000)
        );
        assert_eq!(year.after.wins - year.before.wins, 100);
        assert_eq!(year.after.final_kills - year.before.final_kills, 700);
        assert_eq!(year.before.fkdr(), 2.0);
        assert_eq!(year.after.fkdr(), 3.0);
    }

    #[test]
    fn bedwars_year_keeps_every_core_stat_and_the_prestige() {
        let full = |exp: u64, n: u64| {
            json!({"stats": {"Bedwars": {
                "Experience": exp,
                "games_played_bedwars": n * 10,
                "wins_bedwars": n * 6,
                "losses_bedwars": n * 4,
                "kills_bedwars": n * 20,
                "deaths_bedwars": n * 10,
                "final_kills_bedwars": n * 15,
                "final_deaths_bedwars": n * 5,
                "beds_broken_bedwars": n * 8,
                "beds_lost_bedwars": n * 2,
            }}})
        };
        let year = bedwars_year(
            &full(100_000, 1),
            end() - Duration::days(300),
            &full(2_500_000, 3),
            end(),
            end(),
        )
        .unwrap();
        assert_eq!(year.after.games_played - year.before.games_played, 20);
        assert_eq!(year.after.losses, 12);
        assert_eq!(year.after.kills, 60);
        assert_eq!(year.after.beds_broken - year.before.beds_broken, 16);
        assert_eq!(year.after.wlr(), 1.5);
        assert_eq!(year.after.bblr(), 4.0);
        let after = year.prestige_after.plain_text();
        assert!(after.starts_with('['));
        assert!(after.contains(&hypixel::calculate_level(2_500_000).to_string()));
        assert!(!after.is_ascii());
        assert_ne!(year.prestige_before, year.prestige_after);
    }

    #[test]
    fn bedwars_year_full_window_not_flagged() {
        let since = end() - Duration::days(340);
        let year = bedwars_year(
            &player(0, 0, 0, 0),
            since,
            &player(1, 1, 1, 1),
            end(),
            end(),
        )
        .unwrap();
        assert!(!year.short_window);
    }
}
