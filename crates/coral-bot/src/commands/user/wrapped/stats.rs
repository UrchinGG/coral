use std::collections::HashMap;

use chrono::{DateTime, Datelike, Duration, Utc, Weekday};
use image::DynamicImage;

use database::{
    CommunityYear, Coverage, LookupYear, ReviewYear, StandingReached, TagYear, YearWindow,
};

use render::cards::format_number;

use super::YEAR;

const TIME_MIN_ACTIONS: usize = 20;
const TIME_SHARE: f64 = 0.5;
const STREAK_MIN_DAYS: usize = 14;
const SPECIALIST_MIN_TAGS: i64 = 10;
const SPECIALIST_SHARE: f64 = 0.6;
const MEANINGFUL_TAGS: i64 = 10;
const MEANINGFUL_VOTES: i64 = 10;
const MEANINGFUL_EVIDENCE: i64 = 5;
const MEANINGFUL_LOOKUPS: i64 = 500;
const INVESTIGATOR_EVIDENCE: i64 = 10;
const SCOUT_LOOKUPS: i64 = 500;
const TAG_MILESTONES: [i64; 3] = [100, 500, 1000];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slide {
    Intro,
    Tagging,
    Catches,
    Reviews,
    Lookups,
    Bedwars,
    Rankings,
    Milestones,
    Community,
    Summary,
}

impl Slide {
    pub const ALL: [Self; 10] = [
        Self::Intro,
        Self::Tagging,
        Self::Catches,
        Self::Reviews,
        Self::Lookups,
        Self::Bedwars,
        Self::Rankings,
        Self::Milestones,
        Self::Community,
        Self::Summary,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Intro => "intro",
            Self::Tagging => "tagging",
            Self::Catches => "catches",
            Self::Reviews => "reviews",
            Self::Lookups => "lookups",
            Self::Bedwars => "bedwars",
            Self::Rankings => "rankings",
            Self::Milestones => "milestones",
            Self::Community => "community",
            Self::Summary => "summary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Persona {
    WeekendWarrior,
    Specialist(String),
    StreakSuperstar,
    AllRounder,
    Reviewer,
    Investigator,
    Tagger,
    Scout,
    Observer,
}

impl Persona {
    pub fn title(&self) -> String {
        match self {
            Self::WeekendWarrior => "Weekend Warrior".into(),
            Self::Specialist(tag) => format!("{tag} Specialist"),
            Self::StreakSuperstar => "Streak Superstar".into(),
            Self::AllRounder => "The All-Rounder".into(),
            Self::Reviewer => "Roaming Reviewer".into(),
            Self::Investigator => "Intrepid Investigator".into(),
            Self::Tagger => "Tenacious Tagger".into(),
            Self::Scout => "Seasoned Scout".into(),
            Self::Observer => "Ominous Observer".into(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BedwarsAccount {
    pub uuid: String,
    pub name: String,
    pub year: Option<super::bedwars::BedwarsYear>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catch {
    pub uuid: String,
    pub name: String,
    pub tag_type: String,
    pub star: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Viewed {
    pub uuid: String,
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Default)]
pub struct RankLine {
    pub text: String,
    pub top_percent: u32,
}

#[derive(Debug, Clone, Default)]
pub struct WrappedStats {
    pub name: String,
    pub window: YearWindow,
    pub tags: TagYear,
    pub reviews: ReviewYear,
    pub lookups: LookupYear,
    pub standing: StandingReached,
    pub action_times: Vec<DateTime<Utc>>,
    pub catches: Vec<Catch>,
    pub most_viewed: Vec<Viewed>,
    pub views_exact: bool,
    pub faces: HashMap<String, DynamicImage>,
    pub bedwars: Vec<BedwarsAccount>,
    pub ranks: Vec<RankLine>,
    pub milestones: Vec<String>,
    pub join_years: i64,
    pub community: CommunityYear,
    pub top_taggers: Vec<String>,
    pub top_voters: Vec<String>,
    pub coverage: Coverage,
}

impl WrappedStats {
    pub fn best_rank(&self) -> Option<&RankLine> {
        self.ranks.iter().min_by_key(|rank| rank.top_percent)
    }

    pub fn biggest_catch(&self) -> Option<&Catch> {
        self.catches.first()
    }

    pub fn has_bedwars(&self) -> bool {
        self.bedwars.iter().any(|account| account.year.is_some())
    }
}

pub fn tag_display_name(tag_type: &str) -> String {
    blacklist::lookup(tag_type)
        .map(|tag| tag.display_name.to_string())
        .unwrap_or_else(|| tag_type.to_string())
}

pub fn top_percent(rank: usize, of: usize) -> u32 {
    (rank * 100).div_ceil(of.max(1)) as u32
}

pub fn rank_of(rows: &[(i64, i64)], discord_id: i64) -> Option<(usize, usize)> {
    let mine = rows
        .iter()
        .find(|(id, total)| *id == discord_id && *total > 0)?
        .1;
    let ahead = rows.iter().filter(|(_, total)| *total > mine).count();
    let of = rows.iter().filter(|(_, total)| *total > 0).count();
    Some((ahead + 1, of))
}

pub fn rank_line(rank: usize, of: usize, noun: &str) -> String {
    format!(
        "#{} of {} {noun} (top {}%)",
        format_number(rank as u64),
        format_number(of as u64),
        top_percent(rank, of)
    )
}

pub fn slides(s: &WrappedStats) -> Vec<Slide> {
    Slide::ALL
        .into_iter()
        .filter(|slide| match slide {
            Slide::Tagging => s.tags.placed > 0,
            Slide::Catches => !s.catches.is_empty() || !s.most_viewed.is_empty(),
            Slide::Reviews => !s.reviews.is_empty(),
            Slide::Lookups => s.lookups.total > 0,
            Slide::Bedwars => s.has_bedwars(),
            Slide::Rankings => !s.ranks.is_empty(),
            Slide::Milestones => !s.milestones.is_empty(),
            Slide::Intro | Slide::Community | Slide::Summary => true,
        })
        .collect()
}

fn share(times: &[DateTime<Utc>], test: impl Fn(DateTime<Utc>) -> bool) -> f64 {
    let hits = times.iter().filter(|at| test(**at)).count();
    hits as f64 / times.len().max(1) as f64
}

pub fn persona(s: &WrappedStats) -> Persona {
    let times = &s.action_times;
    if times.len() >= TIME_MIN_ACTIONS
        && share(times, |at| {
            matches!(at.weekday(), Weekday::Sat | Weekday::Sun)
        }) > TIME_SHARE
    {
        return Persona::WeekendWarrior;
    }
    let placed = s.tags.placed;
    if placed >= SPECIALIST_MIN_TAGS
        && let Some((tag_type, count)) = s.tags.by_type.iter().max_by_key(|(_, count)| *count)
        && *count as f64 / placed as f64 > SPECIALIST_SHARE
    {
        return Persona::Specialist(tag_display_name(tag_type));
    }
    if longest_streak(&s.tags.by_day) >= STREAK_MIN_DAYS {
        return Persona::StreakSuperstar;
    }
    let votes = s.reviews.votes_cast;
    let evidence = s.reviews.evidence_added;
    let meaningful = [
        placed >= MEANINGFUL_TAGS,
        votes >= MEANINGFUL_VOTES,
        evidence >= MEANINGFUL_EVIDENCE,
        s.lookups.total >= MEANINGFUL_LOOKUPS,
    ];
    if meaningful.iter().filter(|met| **met).count() >= 3 {
        return Persona::AllRounder;
    }
    if votes > placed && votes >= MEANINGFUL_VOTES {
        return Persona::Reviewer;
    }
    if evidence >= INVESTIGATOR_EVIDENCE {
        return Persona::Investigator;
    }
    if placed >= MEANINGFUL_TAGS {
        return Persona::Tagger;
    }
    if s.lookups.total >= SCOUT_LOOKUPS {
        return Persona::Scout;
    }
    Persona::Observer
}

fn rounded_percent(part: f64) -> i64 {
    (part * 100.0).round() as i64
}

pub fn persona_reason(s: &WrappedStats) -> String {
    let times = &s.action_times;
    match persona(s) {
        Persona::WeekendWarrior => format!(
            "{}% of your actions came on weekends",
            rounded_percent(share(times, |at| matches!(
                at.weekday(),
                Weekday::Sat | Weekday::Sun
            )))
        ),
        Persona::Specialist(name) => {
            let top = s.tags.by_type.iter().map(|(_, c)| *c).max().unwrap_or(0);
            format!(
                "{}% of your tags were {name} tags",
                rounded_percent(top as f64 / s.tags.placed.max(1) as f64)
            )
        }
        Persona::StreakSuperstar => format!(
            "You added tags for {} days in a row",
            longest_streak(&s.tags.by_day)
        ),
        Persona::AllRounder => {
            let areas: Vec<&str> = [
                (s.tags.placed >= MEANINGFUL_TAGS, "tagging"),
                (s.reviews.votes_cast >= MEANINGFUL_VOTES, "voting"),
                (s.reviews.evidence_added >= MEANINGFUL_EVIDENCE, "evidence"),
                (s.lookups.total >= MEANINGFUL_LOOKUPS, "lookups"),
            ]
            .into_iter()
            .filter(|(met, _)| *met)
            .map(|(_, area)| area)
            .collect();
            match areas.split_last() {
                Some((last, rest)) if !rest.is_empty() => {
                    format!("Active in {} and {last}", rest.join(", "))
                }
                _ => "Active across Urchin".into(),
            }
        }
        Persona::Reviewer => format!(
            "You voted on {} reviews",
            format_number(s.reviews.votes_cast.max(0) as u64)
        ),
        Persona::Investigator => format!(
            "You added {} exhibits of evidence",
            format_number(s.reviews.evidence_added.max(0) as u64)
        ),
        Persona::Tagger => format!(
            "You added {} tags",
            format_number(s.tags.placed.max(0) as u64)
        ),
        Persona::Scout => format!(
            "You made {} lookups",
            format_number(s.lookups.total.max(0) as u64)
        ),
        Persona::Observer => "A quieter year on Urchin".into(),
    }
}

pub fn longest_streak(by_day: &[i64]) -> usize {
    let mut best = 0;
    let mut run = 0;
    for count in by_day {
        run = if *count > 0 { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

pub fn best_day(by_day: &[i64]) -> Option<(usize, i64)> {
    by_day
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, count)| *count > 0)
        .max_by_key(|(i, count)| (*count, std::cmp::Reverse(*i)))
}

pub fn best_month(s: &WrappedStats) -> Option<(usize, i64, i64)> {
    (0..12)
        .map(|m| (m, s.tags.by_month[m], s.reviews.votes_by_month[m]))
        .filter(|(_, tags, votes)| tags + votes > 0)
        .max_by_key(|(m, tags, votes)| (tags + votes, std::cmp::Reverse(*m)))
}

pub fn pace(count: i64, days: i64) -> Option<String> {
    if count <= 0 || days <= 0 {
        return None;
    }
    if count >= days {
        return Some(format!("{:.1} a day", count as f64 / days as f64));
    }
    Some(format!("1 every {:.1} days", days as f64 / count as f64))
}

pub fn share_of(part: i64, whole: i64) -> String {
    if whole <= 0 || part <= 0 {
        return "0%".into();
    }
    let pct = part as f64 * 100.0 / whole as f64;
    if pct < 0.1 {
        "<0.1%".into()
    } else if pct < 10.0 {
        let text = format!("{pct:.1}");
        format!("{}%", text.trim_end_matches(".0"))
    } else {
        format!("{}%", pct.round() as i64)
    }
}

pub fn days_elapsed(window: YearWindow, now: DateTime<Utc>) -> i64 {
    (now.min(window.end) - window.start).num_days().max(1)
}

fn short_date(at: DateTime<Utc>) -> String {
    at.format("%-d %b").to_string()
}

pub fn milestones(s: &WrappedStats) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(at) = s.standing.reviewer_at {
        lines.push(format!("Reached Reviewer on {}", short_date(at)));
    }
    if let Some(at) = s.standing.trusted_at {
        lines.push(format!("Reached Trusted on {}", short_date(at)));
    }
    for n in TAG_MILESTONES {
        if s.tags.lifetime_before < n && n <= s.tags.lifetime_after {
            lines.push(format!("{n}th tag placed"));
        }
    }
    if s.join_years >= 1 {
        let unit = if s.join_years == 1 { "year" } else { "years" };
        lines.push(format!("Member for {} {unit}", s.join_years));
    }
    let firsts = [
        ("tag", s.tags.first_at),
        ("review", s.reviews.first_review_at),
        ("vote", s.reviews.first_vote_at),
    ];
    for (what, at) in firsts {
        if let Some(at) = at {
            lines.push(format!("First {what} of {YEAR}: {}", short_date(at)));
        }
    }
    lines
}

#[allow(clippy::too_many_arguments)]
fn fixture_player(
    exp: u64,
    games: u64,
    wins: u64,
    losses: u64,
    kills: u64,
    deaths: u64,
    finals: u64,
    final_deaths: u64,
    beds: u64,
    beds_lost: u64,
) -> serde_json::Value {
    serde_json::json!({"stats": {"Bedwars": {
        "Experience": exp,
        "games_played_bedwars": games,
        "wins_bedwars": wins,
        "losses_bedwars": losses,
        "kills_bedwars": kills,
        "deaths_bedwars": deaths,
        "final_kills_bedwars": finals,
        "final_deaths_bedwars": final_deaths,
        "beds_broken_bedwars": beds,
        "beds_lost_bedwars": beds_lost,
    }}})
}

fn fixture_days(by_month: &[i64; 12]) -> Vec<i64> {
    const LENGTHS: [usize; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut days = vec![0; database::DAYS_IN_GRID];
    let mut start = 0;
    for (month, total) in by_month.iter().enumerate() {
        for k in 0..*total as usize {
            days[start + (k * 7 + month * 3 + k / 3) % LENGTHS[month]] += 1;
        }
        start += LENGTHS[month];
    }
    days
}

pub fn fixture() -> WrappedStats {
    let window = YearWindow::year(YEAR);
    let at = |days: i64| window.start + Duration::days(days);
    let mut s = WrappedStats {
        name: "racon".into(),
        window,
        tags: TagYear {
            placed: 142,
            active: 118,
            by_type: vec![
                ("sniper".into(), 61),
                ("blatant_cheater".into(), 44),
                ("closet_cheater".into(), 30),
                ("caution".into(), 7),
            ],
            by_month: [4, 6, 9, 12, 10, 15, 18, 14, 11, 16, 13, 14],
            by_weekday: [25, 18, 17, 19, 20, 21, 22],
            by_day: fixture_days(&[4, 6, 9, 12, 10, 15, 18, 14, 11, 16, 13, 14]),
            first_at: Some(at(8)),
            lifetime_before: 80,
            lifetime_after: 222,
        },
        reviews: ReviewYear {
            submitted: 38,
            accepted: 31,
            rejected: 5,
            votes_cast: 214,
            correct: 187,
            incorrect: 12,
            evidence_added: 23,
            first_review_at: Some(at(170)),
            first_vote_at: Some(at(172)),
            votes_by_month: [0, 0, 0, 0, 0, 9, 41, 33, 27, 38, 36, 30],
        },
        lookups: LookupYear {
            total: 12_431,
            by_month: [0, 0, 0, 0, 0, 900, 1800, 2100, 1900, 2000, 1900, 1831],
            by_weekday: [2100, 1500, 1600, 1700, 1800, 1731, 2000],
            by_hour: [
                300, 200, 120, 80, 40, 30, 60, 120, 240, 380, 460, 520, 600, 640, 700, 760, 820,
                900, 1000, 1100, 1060, 980, 760, 561,
            ],
        },
        standing: StandingReached {
            reviewer_at: Some(at(190)),
            trusted_at: Some(at(280)),
        },
        action_times: (0..400)
            .map(|i| at(i % 330) + Duration::hours(i % 24))
            .collect(),
        catches: [
            ("SomeCheater", "blatant_cheater", 1203),
            ("xX_Bhop_Xx", "sniper", 987),
            ("QuietKiller", "closet_cheater", 744),
            ("Reach4Days", "blatant_cheater", 612),
            ("AimAssisted", "sniper", 455),
        ]
        .into_iter()
        .map(|(name, tag_type, star)| Catch {
            uuid: name.to_lowercase(),
            name: name.into(),
            tag_type: tag_type.into(),
            star,
        })
        .collect(),
        most_viewed: [
            ("xX_Bhop_Xx", 412),
            ("SomeCheater", 388),
            ("LagSwitcher", 251),
            ("QuietKiller", 197),
            ("NotASniper", 164),
        ]
        .into_iter()
        .map(|(name, count)| Viewed {
            uuid: name.to_lowercase(),
            name: name.into(),
            count,
        })
        .collect(),
        views_exact: false,
        faces: HashMap::new(),
        bedwars: vec![
            BedwarsAccount {
                uuid: "8142bd741f604dab9bd9fff68da88c6e".into(),
                name: "racon".into(),
                year: super::bedwars::bedwars_year(
                    &fixture_player(
                        1_998_000, 9_100, 5_480, 3_620, 61_200, 48_900, 21_040, 10_020, 14_300,
                        6_100,
                    ),
                    window.start - Duration::days(3),
                    &fixture_player(
                        2_405_000, 11_420, 6_684, 4_130, 70_400, 54_800, 25_350, 10_830, 17_260,
                        6_600,
                    ),
                    window.end - Duration::days(1),
                    window.end,
                ),
            },
            BedwarsAccount {
                uuid: "8a3224705e894270a2b7cbc197c242ba".into(),
                name: "racon_alt".into(),
                year: None,
            },
        ],
        ranks: vec![
            RankLine {
                text: rank_line(12, 840, "taggers"),
                top_percent: top_percent(12, 840),
            },
            RankLine {
                text: rank_line(31, 402, "voters"),
                top_percent: top_percent(31, 402),
            },
            RankLine {
                text: rank_line(140, 5210, "requesters"),
                top_percent: top_percent(140, 5210),
            },
        ],
        milestones: Vec::new(),
        join_years: 2,
        community: CommunityYear {
            tags_placed: 18_204,
            reviews_resolved: 2_311,
            votes_cast: 19_870,
            requests: 41_200_000,
            by_type: vec![
                ("sniper".into(), 7_100),
                ("blatant_cheater".into(), 4_900),
                ("closet_cheater".into(), 3_800),
                ("confirmed_cheater".into(), 1_400),
                ("replays_needed".into(), 900),
                ("caution".into(), 104),
            ],
        },
        top_taggers: vec!["alpha".into(), "bravo".into(), "charlie".into()],
        top_voters: vec!["delta".into(), "echo".into(), "foxtrot".into()],
        coverage: Coverage {
            reviews_since: Some(at(165)),
            lookups_since: Some(at(160)),
            player_views_since: Some(at(339)),
        },
    };
    s.milestones = milestones(&s);
    s
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Duration, Utc};

    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn longest_streak_counts_consecutive_active_days() {
        assert_eq!(longest_streak(&[0, 1, 1, 0, 1, 1, 1, 0]), 3);
        assert_eq!(longest_streak(&[0, 0]), 0);
        assert_eq!(longest_streak(&[]), 0);
    }

    #[test]
    fn best_day_prefers_the_earliest_of_equal_days() {
        assert_eq!(best_day(&[0, 3, 5, 5]), Some((2, 5)));
        assert_eq!(best_day(&[0, 0]), None);
    }

    #[test]
    fn best_month_adds_tags_and_votes() {
        let mut s = WrappedStats::default();
        s.tags.by_month[3] = 10;
        s.tags.by_month[6] = 4;
        s.reviews.votes_by_month[6] = 9;
        assert_eq!(best_month(&s), Some((6, 4, 9)));
        assert_eq!(best_month(&WrappedStats::default()), None);
    }

    #[test]
    fn pace_reads_as_one_every_n_days_or_n_a_day() {
        assert_eq!(pace(142, 365).as_deref(), Some("1 every 2.6 days"));
        assert_eq!(pace(730, 365).as_deref(), Some("2.0 a day"));
        assert_eq!(pace(365, 365).as_deref(), Some("1.0 a day"));
        assert_eq!(pace(0, 365), None);
    }

    #[test]
    fn share_of_keeps_small_values_readable() {
        assert_eq!(share_of(142, 18_204), "0.8%");
        assert_eq!(share_of(1, 100_000), "<0.1%");
        assert_eq!(share_of(50, 100), "50%");
        assert_eq!(share_of(5, 0), "0%");
    }

    #[test]
    fn persona_reason_explains_the_title() {
        let streak = WrappedStats {
            tags: TagYear {
                by_day: vec![1; 14],
                ..TagYear::default()
            },
            ..WrappedStats::default()
        };
        assert_eq!(persona(&streak), Persona::StreakSuperstar);
        assert_eq!(persona(&streak).title(), "Streak Superstar");
        assert_eq!(
            persona_reason(&streak),
            "You added tags for 14 days in a row"
        );

        let specialist = WrappedStats {
            tags: TagYear {
                placed: 20,
                by_type: vec![("sniper".into(), 15), ("caution".into(), 5)],
                ..TagYear::default()
            },
            ..WrappedStats::default()
        };
        assert_eq!(
            persona_reason(&specialist),
            "75% of your tags were Sniper tags"
        );

        assert_eq!(
            persona_reason(&WrappedStats::default()),
            "A quieter year on Urchin"
        );
    }

    #[test]
    fn catches_slide_needs_catches_or_views() {
        let mut s = WrappedStats::default();
        assert!(!slides(&s).contains(&Slide::Catches));
        s.most_viewed.push(Viewed {
            uuid: "u".into(),
            name: "n".into(),
            count: 3,
        });
        assert!(slides(&s).contains(&Slide::Catches));
        assert_eq!(fixture().biggest_catch().map(|c| c.star), Some(1203));
    }

    #[test]
    fn rank_counts_strictly_greater_totals() {
        let rows = vec![(1, 10), (2, 8), (3, 8), (4, 5)];
        assert_eq!(rank_of(&rows, 3), Some((2, 4)));
        assert_eq!(rank_of(&rows, 4), Some((4, 4)));
        assert_eq!(rank_of(&rows, 9), None);
        assert_eq!(rank_of(&[(1, 0)], 1), None);
    }

    #[test]
    fn rank_line_formats() {
        assert_eq!(rank_line(12, 840, "taggers"), "#12 of 840 taggers (top 2%)");
        assert_eq!(rank_line(1, 3, "voters"), "#1 of 3 voters (top 34%)");
        assert_eq!(
            rank_line(840, 840, "taggers"),
            "#840 of 840 taggers (top 100%)"
        );
    }

    #[test]
    fn empty_user_gets_core_slides() {
        assert_eq!(
            slides(&WrappedStats::default()),
            vec![Slide::Intro, Slide::Community, Slide::Summary]
        );
    }

    #[test]
    fn fixture_has_every_slide() {
        assert_eq!(slides(&fixture()), Slide::ALL.to_vec());
    }

    fn with_times(start: &str, count: i64, step_days: i64) -> WrappedStats {
        let first = at(start);
        WrappedStats {
            action_times: (0..count)
                .map(|i| first + Duration::days(i * step_days))
                .collect(),
            ..WrappedStats::default()
        }
    }

    #[test]
    fn persona_priority() {
        let mut weekend_and_specialist = with_times("2026-03-07T20:00:00Z", 25, 7);
        weekend_and_specialist.tags.placed = 20;
        weekend_and_specialist.tags.by_type = vec![("sniper".to_string(), 20)];
        assert_eq!(persona(&weekend_and_specialist), Persona::WeekendWarrior);
        let mut weekend_and_streak = with_times("2026-03-07T20:00:00Z", 25, 7);
        weekend_and_streak.tags.by_day = vec![1; 14];
        assert_eq!(persona(&weekend_and_streak), Persona::WeekendWarrior);
        assert_eq!(
            persona(&with_times("2026-03-07T20:00:00Z", 19, 7)),
            Persona::Observer
        );

        let mut specialist = WrappedStats::default();
        specialist.tags.placed = 20;
        specialist.tags.by_type = vec![
            ("sniper".to_string(), 13),
            ("blatant_cheater".to_string(), 7),
        ];
        specialist.tags.by_day = vec![1; 14];
        assert_eq!(
            persona(&specialist),
            Persona::Specialist("Sniper".to_string())
        );
        assert_eq!(persona(&specialist).title(), "Sniper Specialist");

        let mut streak = WrappedStats::default();
        streak.tags.placed = 14;
        streak.reviews.votes_cast = 10;
        streak.reviews.evidence_added = 5;
        streak.tags.by_day = vec![1; 14];
        assert_eq!(persona(&streak), Persona::StreakSuperstar);

        let mut short_streak = WrappedStats::default();
        short_streak.tags.by_day = vec![1; 13];
        assert_eq!(persona(&short_streak), Persona::Observer);

        let mut all_rounder = WrappedStats::default();
        all_rounder.tags.placed = 10;
        all_rounder.reviews.votes_cast = 10;
        all_rounder.reviews.evidence_added = 5;
        assert_eq!(persona(&all_rounder), Persona::AllRounder);

        let mut reviewer = WrappedStats::default();
        reviewer.tags.placed = 3;
        reviewer.reviews.votes_cast = 15;
        assert_eq!(persona(&reviewer), Persona::Reviewer);
        assert_eq!(persona(&reviewer).title(), "Roaming Reviewer");
        assert_eq!(persona_reason(&reviewer), "You voted on 15 reviews");

        let mut investigator = WrappedStats::default();
        investigator.reviews.evidence_added = 12;
        assert_eq!(persona(&investigator), Persona::Investigator);
        assert_eq!(persona(&investigator).title(), "Intrepid Investigator");
        assert_eq!(
            persona_reason(&investigator),
            "You added 12 exhibits of evidence"
        );

        let mut tagger = WrappedStats::default();
        tagger.tags.placed = 12;
        tagger.tags.by_type = vec![
            ("sniper".to_string(), 6),
            ("blatant_cheater".to_string(), 6),
        ];
        assert_eq!(persona(&tagger), Persona::Tagger);
        assert_eq!(persona(&tagger).title(), "Tenacious Tagger");
        assert_eq!(persona_reason(&tagger), "You added 12 tags");

        let mut scout = WrappedStats::default();
        scout.lookups.total = 2000;
        assert_eq!(persona(&scout), Persona::Scout);
        assert_eq!(persona(&scout).title(), "Seasoned Scout");
        assert_eq!(persona_reason(&scout), "You made 2,000 lookups");

        assert_eq!(Persona::Observer.title(), "Ominous Observer");
    }

    #[test]
    fn milestones_from_history() {
        let mut s = WrappedStats::default();
        s.tags.lifetime_before = 90;
        s.tags.lifetime_after = 510;
        s.tags.first_at = Some(at("2026-01-09T15:00:00Z"));
        s.standing.reviewer_at = Some(at("2026-03-04T15:00:00Z"));
        s.join_years = 2;
        assert_eq!(
            milestones(&s),
            vec![
                "Reached Reviewer on 4 Mar".to_string(),
                "100th tag placed".to_string(),
                "500th tag placed".to_string(),
                "Member for 2 years".to_string(),
                "First tag of 2026: 9 Jan".to_string(),
            ]
        );
    }
}
