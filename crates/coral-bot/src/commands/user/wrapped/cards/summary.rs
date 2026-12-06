use image::{DynamicImage, RgbaImage};
use render::canvas::{NamedColor, Text};
use render::cards::format_ratio;

use super::super::YEAR;
use super::super::stats::Slide;
use super::super::stats::{WrappedStats, persona};
use super::{MARGIN, Tile, frame, line, number, skin_image, tiles};

pub fn render(s: &WrappedStats, account: usize, skin: Option<&DynamicImage>) -> RgbaImage {
    let canvas = frame(Slide::Summary, &format!("{YEAR} Wrapped"), &s.name);
    let canvas = skin_image(canvas, MARGIN, 140, 270, skin);
    let text_x = if skin.is_some() { MARGIN + 210 } else { MARGIN };
    let canvas = canvas
        .draw(
            text_x,
            170,
            &Text::new(line(&s.name, NamedColor::White)).scale(3.5),
        )
        .draw(
            text_x,
            235,
            &Text::new(line(persona(s).title(), NamedColor::Aqua)).scale(2.5),
        );
    let mut details = Vec::new();
    if let Some(rank) = s.best_rank() {
        details.push((rank.text.clone(), NamedColor::Gold));
    }
    if let Some((name, star)) = &s.biggest_catch {
        details.push((format!("Biggest catch: {name} [{star}*]"), NamedColor::Red));
    }
    let bedwars = s
        .bedwars
        .get(account)
        .and_then(|a| a.year.as_ref())
        .or_else(|| s.bedwars.iter().find_map(|a| a.year.as_ref()));
    if let Some(year) = bedwars {
        details.push((
            format!(
                "Bedwars: +{} stars, {} -> {} FKDR",
                year.stars_gained(),
                format_ratio(year.before.fkdr()),
                format_ratio(year.after.fkdr())
            ),
            NamedColor::Yellow,
        ));
    }
    let mut canvas = canvas;
    for (i, (text, color)) in details.iter().enumerate() {
        canvas = canvas.draw(
            text_x,
            290 + i as i32 * 34,
            &Text::new(line(text, *color))
                .scale(1.6)
                .max_width(super::CARD_SIZE - text_x as u32 - MARGIN as u32),
        );
    }
    tiles(
        canvas,
        460,
        150,
        vec![
            Tile::new(number(s.tags.placed), NamedColor::Red, "tags placed"),
            Tile::new(
                number(s.reviews.submitted + s.reviews.votes_cast),
                NamedColor::Aqua,
                "reviews & votes",
            ),
            Tile::new(number(s.lookups.total), NamedColor::Yellow, "lookups"),
        ],
    )
    .build()
}
