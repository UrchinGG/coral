use image::{DynamicImage, RgbaImage};
use render::canvas::{MCText, NamedColor, Text};
use render::cards::format_ratio;

use crate::commands::stats::bedwars::cards::prestiges::render_prestige;

use super::super::YEAR;
use super::super::stats::{
    Slide, WrappedStats, best_month, longest_streak, persona, persona_reason,
};
use super::{
    CARD_SIZE, MARGIN, MONTH_NAMES, Tile, centered, frame, join, line, number, pill, skin_image,
    tiles,
};

const SKIN_HEIGHT: u32 = 300;

pub fn render(s: &WrappedStats, account: usize, skin: Option<&DynamicImage>) -> RgbaImage {
    let canvas = frame(Slide::Summary, &format!("{YEAR} Wrapped"), &s.name);
    let canvas = skin_image(canvas, MARGIN, 136, SKIN_HEIGHT, skin);
    let text_x = if skin.is_some() { MARGIN + 230 } else { MARGIN };
    let text_width = CARD_SIZE - text_x as u32 - MARGIN as u32;
    let title = line(persona(s).title(), NamedColor::White);
    let pill_width = super::text_width(&title, 1.6) as i32 + 40;
    let canvas = canvas.draw(
        text_x,
        146,
        &Text::new(line(&s.name, NamedColor::White))
            .scale(3.5)
            .max_width(text_width),
    );
    let canvas = pill(
        canvas,
        text_x + pill_width / 2,
        206,
        title,
        1.6,
        Slide::Summary,
    )
    .draw(
        text_x,
        262,
        &Text::new(line(persona_reason(s), NamedColor::Gray))
            .scale(1.3)
            .max_width(text_width),
    );
    let mut details: Vec<MCText> = Vec::new();
    if let Some(rank) = s.best_rank() {
        details.push(line(&rank.text, NamedColor::Gold));
    }
    if let Some(catch) = s.biggest_catch() {
        details.push(join(vec![
            line("Biggest catch: ", NamedColor::Gray),
            line(format!("{} ", catch.name), NamedColor::White),
            render_prestige(catch.star, &hypixel::Cosmetics::default()),
        ]));
    }
    let bedwars = s
        .bedwars
        .get(account)
        .and_then(|a| a.year.as_ref())
        .or_else(|| s.bedwars.iter().find_map(|a| a.year.as_ref()));
    if let Some(year) = bedwars {
        details.push(join(vec![
            line("Bedwars: ", NamedColor::Gray),
            line(format!("+{} stars", year.stars_gained()), NamedColor::Gold),
            line(", ", NamedColor::Gray),
            line(
                format!(
                    "{} -> {} FKDR",
                    format_ratio(year.before.fkdr()),
                    format_ratio(year.after.fkdr())
                ),
                NamedColor::Yellow,
            ),
        ]));
    }
    let mut canvas = canvas;
    for (i, text) in details.into_iter().enumerate() {
        canvas = canvas.draw(
            text_x,
            304 + i as i32 * 34,
            &Text::new(text).scale(1.5).max_width(text_width),
        );
    }
    let canvas = tiles(
        canvas,
        466,
        140,
        vec![
            Tile::new(number(s.tags.placed), NamedColor::Red, "tags placed"),
            Tile::new(
                number(s.reviews.submitted + s.reviews.votes_cast),
                NamedColor::Aqua,
                "reviews & votes",
            ),
            Tile::new(number(s.lookups.total), NamedColor::Yellow, "lookups"),
        ],
    );
    let mut facts = Vec::new();
    let streak = longest_streak(&s.tags.by_day);
    if streak > 1 {
        facts.push(format!("Longest streak: {streak} days"));
    }
    if let Some((month, _, _)) = best_month(s) {
        facts.push(format!("Best month: {}", MONTH_NAMES[month]));
    }
    if s.tags.active > 0 {
        facts.push(format!("{} tags still active", number(s.tags.active)));
    }
    centered(canvas, 640, line(facts.join("   "), NamedColor::Gray), 1.4).build()
}
