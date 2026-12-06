use image::RgbaImage;
use render::canvas::NamedColor;

use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{Tile, frame, headline, note, number, percent, since_note, tiles};

pub fn render(s: &WrappedStats) -> RgbaImage {
    let r = &s.reviews;
    let canvas = frame(Slide::Reviews, "Reviews", &s.name);
    let canvas = if r.votes_cast > 0 {
        headline(
            canvas,
            130,
            &number(r.votes_cast),
            "reviews voted on",
            NamedColor::Aqua,
        )
    } else {
        headline(
            canvas,
            130,
            &number(r.submitted),
            "reviews submitted",
            NamedColor::Aqua,
        )
    };
    let canvas = tiles(
        canvas,
        320,
        130,
        vec![
            Tile::new(number(r.submitted), NamedColor::White, "submitted"),
            Tile::new(
                percent(r.accepted, r.accepted + r.rejected),
                NamedColor::Green,
                "accepted",
            ),
        ],
    );
    let canvas = tiles(
        canvas,
        466,
        130,
        vec![
            Tile::new(
                percent(r.correct, r.correct + r.incorrect),
                NamedColor::Gold,
                "vote accuracy",
            ),
            Tile::new(
                number(r.evidence_added),
                NamedColor::LightPurple,
                "evidence added",
            ),
        ],
    );
    match since_note(s.coverage.reviews_since, s.window.start) {
        Some(text) => note(canvas, &text).build(),
        None => canvas.build(),
    }
}
