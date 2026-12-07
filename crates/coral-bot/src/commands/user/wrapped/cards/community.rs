use image::RgbaImage;
use render::canvas::{Canvas, MCText, NamedColor, Text};

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats};
use super::{
    CONTENT_WIDTH, MARGIN, Motion, frame, headline_label, headline_value, line, number, tile_boxes,
    tile_values, type_breakdown_bar, type_breakdown_legend,
};

const LABELS: [&str; 3] = ["reviews resolved", "votes cast", "requests served"];

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    let c = &s.community;
    let canvas = frame(Slide::Community, &format!("Urchin in {YEAR}"), &s.name);
    let canvas = headline_label(canvas, 120, "tags placed by everyone");
    let canvas = tile_boxes(canvas, 300, 110, &LABELS);
    let canvas = type_breakdown_legend(canvas, 430, &c.by_type, 6);

    let column = |canvas: Canvas, x: i32, title: &str, names: &[String]| {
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
    column(
        canvas,
        MARGIN + CONTENT_WIDTH as i32 / 2,
        "Top reviewers",
        &s.top_voters,
    )
    .build()
}

pub fn render(canvas: Canvas, s: &WrappedStats, m: Motion) -> RgbaImage {
    let c = &s.community;
    let canvas = headline_value(
        canvas,
        120,
        &number(m.count(c.tags_placed)),
        NamedColor::Red,
    );
    let canvas = tile_values(
        canvas,
        300,
        110,
        vec![
            line(number(m.count(c.reviews_resolved)), NamedColor::Aqua),
            line(number(m.count(c.votes_cast)), NamedColor::Gold),
            line(number(m.count(c.requests)), NamedColor::Yellow),
        ],
    );
    type_breakdown_bar(canvas, 430, &c.by_type, m).build()
}
