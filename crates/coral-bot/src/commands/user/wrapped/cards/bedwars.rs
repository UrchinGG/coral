use image::RgbaImage;
use render::canvas::NamedColor;
use render::cards::format_ratio;

use database::to_eastern;

use super::super::bedwars::{BedwarsTotals, BedwarsYear};
use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{Tile, centered, frame, join, line, note, number, tile_grid};

fn gained(
    year: &BedwarsYear,
    label: &'static str,
    color: NamedColor,
    field: fn(&BedwarsTotals) -> u64,
) -> Tile<'static> {
    Tile::new(
        format!("+{}", number(year.gained(field) as i64)),
        color,
        label,
    )
}

fn ratio_tile(
    year: &BedwarsYear,
    label: &'static str,
    field: fn(&BedwarsTotals) -> f64,
) -> Tile<'static> {
    let (old, new) = (field(&year.before), field(&year.after));
    let color = if new > old + 0.005 {
        NamedColor::Green
    } else if new + 0.005 < old {
        NamedColor::Red
    } else {
        NamedColor::White
    };
    Tile::text(
        join(vec![
            line(format_ratio(old), NamedColor::Gray),
            line(" -> ", NamedColor::DarkGray),
            line(format_ratio(new), color),
        ]),
        label,
    )
}

pub fn render(s: &WrappedStats, account: usize) -> RgbaImage {
    let selected = s
        .bedwars
        .get(account)
        .filter(|a| a.year.is_some())
        .or_else(|| s.bedwars.iter().find(|a| a.year.is_some()));
    let Some((name, year)) = selected.and_then(|a| a.year.as_ref().map(|y| (&a.name, y))) else {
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
    let canvas = centered(
        canvas,
        225,
        join(vec![
            line(
                format!("+{}", number(year.stars_gained() as i64)),
                NamedColor::Gold,
            ),
            line(" stars this year", NamedColor::Gray),
        ]),
        2.25,
    );
    let canvas = tile_grid(
        canvas,
        290,
        112,
        3,
        vec![
            gained(year, "games played", NamedColor::White, |t| t.games_played),
            gained(year, "wins", NamedColor::Green, |t| t.wins),
            gained(year, "final kills", NamedColor::Red, |t| t.final_kills),
            gained(year, "beds broken", NamedColor::Yellow, |t| t.beds_broken),
            gained(year, "kills", NamedColor::Gold, |t| t.kills),
            ratio_tile(year, "WLR", BedwarsTotals::wlr),
            ratio_tile(year, "FKDR", BedwarsTotals::fkdr),
            ratio_tile(year, "BBLR", BedwarsTotals::bblr),
            ratio_tile(year, "KDR", BedwarsTotals::kdr),
        ],
    );
    if year.short_window {
        let since = to_eastern(year.since).format("%b %-d");
        note(
            canvas,
            &format!("Since {since} - may not cover the whole year"),
        )
        .build()
    } else {
        canvas.build()
    }
}
