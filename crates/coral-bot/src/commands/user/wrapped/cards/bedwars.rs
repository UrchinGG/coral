use image::RgbaImage;
use render::canvas::NamedColor;
use render::cards::format_ratio;

use database::to_eastern;

use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{Tile, centered, frame, headline, line, note, number, tiles};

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
    let canvas = headline(
        canvas,
        130,
        &format!("+{}", number(year.stars_gained() as i64)),
        "stars gained",
        NamedColor::Gold,
    );
    let canvas = centered(
        canvas,
        300,
        line(
            format!("[{}*] -> [{}*]", year.star_before, year.star_after),
            NamedColor::Gray,
        ),
        2.0,
    );
    let canvas = tiles(
        canvas,
        370,
        130,
        vec![
            Tile::new(number(year.wins as i64), NamedColor::Green, "wins"),
            Tile::new(
                number(year.final_kills as i64),
                NamedColor::Red,
                "final kills",
            ),
        ],
    );
    let canvas = tiles(
        canvas,
        516,
        130,
        vec![Tile::new(
            format!(
                "{} -> {}",
                format_ratio(year.fkdr_before),
                format_ratio(year.fkdr_after)
            ),
            NamedColor::Aqua,
            "FKDR",
        )],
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
