use image::RgbaImage;
use render::canvas::{MCText, NamedColor, RoundedRect, Text, rgb};

use super::super::YEAR;
use super::super::stats::Slide;
use super::super::stats::{WrappedStats, tag_display_name};
use super::{CONTENT_WIDTH, MARGIN, Tile, frame, headline, line, number, tag_color, tiles};

pub fn render(s: &WrappedStats) -> RgbaImage {
    let c = &s.community;
    let canvas = frame(Slide::Community, &format!("Urchin in {YEAR}"), &s.name);
    let canvas = headline(
        canvas,
        120,
        &number(c.tags_placed),
        "tags placed by everyone",
        NamedColor::Red,
    );
    let mut canvas = tiles(
        canvas,
        300,
        110,
        vec![
            Tile::new(
                number(c.reviews_resolved),
                NamedColor::Aqua,
                "reviews resolved",
            ),
            Tile::new(number(c.votes_cast), NamedColor::Gold, "votes cast"),
            Tile::new(number(c.requests), NamedColor::Yellow, "requests served"),
        ],
    );

    let total: i64 = c.by_type.iter().map(|(_, n)| n).sum::<i64>().max(1);
    let mut x = MARGIN;
    for (i, (tag_type, count)) in c.by_type.iter().enumerate() {
        let last = i + 1 == c.by_type.len();
        let width = if last {
            (MARGIN + CONTENT_WIDTH as i32 - x).max(0) as u32
        } else {
            (CONTENT_WIDTH as i64 * count / total) as u32
        };
        if width == 0 {
            continue;
        }
        let (r, g, b) = tag_color(tag_type);
        canvas = canvas.draw(
            x,
            430,
            &RoundedRect::new(width, 28)
                .corner_radius(0)
                .background(rgb(r, g, b)),
        );
        x += width as i32;
    }
    for (i, (tag_type, count)) in c.by_type.iter().take(6).enumerate() {
        let col = (i % 3) as i32;
        let row = (i / 3) as i32;
        canvas = canvas.draw(
            MARGIN + col * (CONTENT_WIDTH as i32 / 3),
            472 + row * 28,
            &Text::new(
                MCText::new()
                    .span(format!("{} ", tag_display_name(tag_type)))
                    .color(tag_color(tag_type))
                    .then(share_label(*count, total))
                    .color(NamedColor::Gray)
                    .build(),
            )
            .scale(1.25),
        );
    }

    let column = |canvas: render::canvas::Canvas, x: i32, title: &str, names: &[String]| {
        let mut canvas = canvas.draw(x, 550, &Text::new(line(title, NamedColor::Gray)).scale(1.5));
        for (i, name) in names.iter().take(3).enumerate() {
            canvas = canvas.draw(
                x,
                586 + i as i32 * 34,
                &Text::new(
                    MCText::new()
                        .span(format!("{}. ", i + 1))
                        .color(NamedColor::Gold)
                        .then(name.as_str())
                        .color(NamedColor::White)
                        .build(),
                )
                .scale(1.75)
                .max_width(CONTENT_WIDTH / 2 - 20),
            );
        }
        canvas
    };
    let canvas = column(canvas, MARGIN, "Top taggers", &s.top_taggers);
    let canvas = column(
        canvas,
        MARGIN + CONTENT_WIDTH as i32 / 2,
        "Top reviewers",
        &s.top_voters,
    );
    canvas.build()
}

fn share_label(count: i64, total: i64) -> String {
    match count * 100 / total {
        0 if count > 0 => "<1%".into(),
        share => format!("{share}%"),
    }
}
