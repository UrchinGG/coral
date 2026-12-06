use image::RgbaImage;
use render::canvas::NamedColor;

use super::super::stats::Slide;
use super::super::stats::{WrappedStats, tag_display_name};
use super::{
    MONTHS, Tile, WEEKDAYS, bars, busiest, centered, frame, headline, line, note, number,
    tag_color, tiles,
};

pub fn render(s: &WrappedStats) -> RgbaImage {
    let t = &s.tags;
    let canvas = frame(Slide::Tagging, "Tagging", &s.name);
    let canvas = headline(
        canvas,
        130,
        &number(t.placed),
        "tags placed",
        NamedColor::Red,
    );
    let favourite = t.by_type.first();
    let mut row = vec![Tile::new(
        number(t.active),
        NamedColor::Green,
        "still active",
    )];
    if let Some((tag_type, count)) = favourite {
        row.push(Tile::new(
            tag_display_name(tag_type),
            tag_color(tag_type),
            if *count == 1 {
                "favourite type"
            } else {
                "most used type"
            },
        ));
    }
    if let Some((name, star)) = &s.biggest_catch {
        row.push(Tile::new(
            format!("{name} [{star}]"),
            NamedColor::Gold,
            "biggest catch",
        ));
    }
    let canvas = tiles(canvas, 310, 120, row);
    let mut pattern = Vec::new();
    if let Some(month) = busiest(&t.by_month) {
        pattern.push(format!("Busiest month: {}", MONTHS[month]));
    }
    if let Some(day) = busiest(&t.by_weekday) {
        pattern.push(format!("Favourite day: {}", WEEKDAYS[day]));
    }
    let canvas = centered(
        canvas,
        460,
        line(pattern.join("   "), NamedColor::Gray),
        1.5,
    );
    let canvas = bars(canvas, 510, 170, &t.by_month, &MONTHS, (255, 85, 85));
    note(canvas, "Includes tags carried over from the previous bot.").build()
}
