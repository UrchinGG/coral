use image::RgbaImage;
use render::canvas::{Canvas, MCText, NamedColor};
use render::cards::format_ratio;

use super::super::bedwars::{BedwarsTotals, BedwarsYear};
use super::super::stats::{BedwarsAccount, Slide, WrappedStats};
use super::{Motion, centered, frame, join, line, note, number, tile_grid_boxes, tile_grid_values};

const LABELS: [&str; 9] = [
    "games played",
    "wins",
    "final kills",
    "beds broken",
    "kills",
    "WLR",
    "FKDR",
    "BBLR",
    "KDR",
];

fn selected_account(s: &WrappedStats, account: usize) -> Option<&BedwarsAccount> {
    s.bedwars
        .get(account)
        .filter(|a| a.year.is_some())
        .or_else(|| s.bedwars.iter().find(|a| a.year.is_some()))
}

fn gained(
    year: &BedwarsYear,
    m: Motion,
    color: NamedColor,
    field: fn(&BedwarsTotals) -> u64,
) -> MCText {
    line(
        format!("+{}", number(m.count(year.gained(field) as i64))),
        color,
    )
}

fn ratio_value(year: &BedwarsYear, m: Motion, field: fn(&BedwarsTotals) -> f64) -> MCText {
    let (old, new) = (field(&year.before), field(&year.after));
    let shown = old + m.scale(new - old);
    let color = if new > old + 0.005 {
        NamedColor::Green
    } else if new + 0.005 < old {
        NamedColor::Red
    } else {
        NamedColor::White
    };
    join(vec![
        line(format_ratio(old), NamedColor::Gray),
        line(" -> ", NamedColor::DarkGray),
        line(format_ratio(shown), color),
    ])
}

pub fn static_frame(s: &WrappedStats, account: usize) -> RgbaImage {
    let Some((name, year)) =
        selected_account(s, account).and_then(|a| a.year.as_ref().map(|y| (&a.name, y)))
    else {
        return frame(Slide::Bedwars, "Bedwars", &s.name).build();
    };
    let canvas = frame(Slide::Bedwars, "Bedwars", name);
    let canvas = centered(
        canvas,
        140,
        join(vec![
            year.prestige_before.clone(),
            line("  ->  ", NamedColor::DarkGray),
            year.prestige_after.clone(),
        ]),
        4.5,
    );
    let canvas = tile_grid_boxes(canvas, 290, 112, 3, &LABELS);
    let mut notes = Vec::new();
    if year.short_window {
        notes.push(format!("Since {}", year.since.format("%-d %b")));
    }
    if year.stale {
        notes.push(format!("through {}", year.until.format("%-d %b")));
    }
    match notes.is_empty() {
        true => canvas.build(),
        false => note(
            canvas,
            &format!(
                "{} - may not cover the whole year",
                capitalized(&notes.join(" "))
            ),
        )
        .build(),
    }
}

pub fn render(canvas: Canvas, s: &WrappedStats, account: usize, m: Motion) -> RgbaImage {
    let Some(year) = selected_account(s, account).and_then(|a| a.year.as_ref()) else {
        return canvas.build();
    };
    let canvas = centered(
        canvas,
        225,
        join(vec![
            line(
                format!("+{}", number(m.count(year.stars_gained() as i64))),
                NamedColor::Gold,
            ),
            line(" stars this year", NamedColor::Gray),
        ]),
        2.25,
    );
    tile_grid_values(
        canvas,
        290,
        112,
        3,
        vec![
            gained(year, m, NamedColor::White, |t| t.games_played),
            gained(year, m, NamedColor::Green, |t| t.wins),
            gained(year, m, NamedColor::Red, |t| t.final_kills),
            gained(year, m, NamedColor::Yellow, |t| t.beds_broken),
            gained(year, m, NamedColor::Gold, |t| t.kills),
            ratio_value(year, m, BedwarsTotals::wlr),
            ratio_value(year, m, BedwarsTotals::fkdr),
            ratio_value(year, m, BedwarsTotals::bblr),
            ratio_value(year, m, BedwarsTotals::kdr),
        ],
    )
    .build()
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
