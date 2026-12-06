use image::RgbaImage;
use render::canvas::{MCText, NamedColor, Text};

use super::super::YEAR;
use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{
    CONTENT_WIDTH, MARGIN, Motion, Tile, frame, headline, line, number, tiles, type_breakdown,
};

pub fn render(s: &WrappedStats, m: Motion) -> RgbaImage {
    let c = &s.community;
    let canvas = frame(Slide::Community, &format!("Urchin in {YEAR}"), &s.name);
    let canvas = headline(
        canvas,
        120,
        &number(m.count(c.tags_placed)),
        "tags placed by everyone",
        NamedColor::Red,
    );
    let canvas = tiles(
        canvas,
        300,
        110,
        vec![
            Tile::new(
                number(m.count(c.reviews_resolved)),
                NamedColor::Aqua,
                "reviews resolved",
            ),
            Tile::new(
                number(m.count(c.votes_cast)),
                NamedColor::Gold,
                "votes cast",
            ),
            Tile::new(
                number(m.count(c.requests)),
                NamedColor::Yellow,
                "requests served",
            ),
        ],
    );

    let canvas = type_breakdown(canvas, 430, &c.by_type, 6, m);

    let column = |canvas: render::canvas::Canvas, x: i32, title: &str, names: &[String]| {
        let mut canvas = canvas.draw(x, 560, &Text::new(line(title, NamedColor::Gray)).scale(1.5));
        for (i, name) in names.iter().take(3).enumerate() {
            canvas = canvas.draw(
                x,
                596 + i as i32 * 34,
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
