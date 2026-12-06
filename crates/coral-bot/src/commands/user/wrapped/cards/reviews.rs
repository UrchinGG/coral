use image::RgbaImage;
use render::canvas::NamedColor;

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats, share_of};
use super::{
    MONTHS, Motion, Tile, accent, bars, centered, frame, headline, highlight, line, note, number,
    percent, since_note, tiles,
};

pub fn render(s: &WrappedStats, m: Motion) -> RgbaImage {
    let r = &s.reviews;
    let canvas = frame(Slide::Reviews, "Reviews", &s.name);
    let canvas = if r.votes_cast > 0 {
        let canvas = headline(
            canvas,
            118,
            &number(m.count(r.votes_cast)),
            "reviews voted on",
            NamedColor::Aqua,
        );
        let share = share_of(r.votes_cast, s.community.votes_cast);
        centered(
            canvas,
            282,
            highlight(&[
                (&share, true),
                (&format!(" of all votes cast in {YEAR}"), false),
            ]),
            1.5,
        )
    } else {
        headline(
            canvas,
            118,
            &number(m.count(r.submitted)),
            "reviews submitted",
            NamedColor::Aqua,
        )
    };
    let canvas = tiles(
        canvas,
        326,
        110,
        vec![
            Tile::new(number(m.count(r.submitted)), NamedColor::White, "submitted"),
            Tile::new(
                percent(m.count(r.accepted), r.accepted + r.rejected),
                NamedColor::Green,
                "accepted",
            ),
            Tile::new(
                percent(m.count(r.correct), r.correct + r.incorrect),
                NamedColor::Gold,
                "vote accuracy",
            ),
            Tile::new(
                number(m.count(r.evidence_added)),
                NamedColor::LightPurple,
                "evidence",
            ),
        ],
    );
    let canvas = if r.votes_by_month.iter().any(|v| *v > 0) {
        let canvas = bars(
            canvas,
            470,
            190,
            &r.votes_by_month,
            &MONTHS,
            accent(Slide::Reviews),
            m,
        );
        centered(
            canvas,
            668,
            line("Reviews voted on by month", NamedColor::DarkGray),
            1.25,
        )
    } else {
        canvas
    };
    match since_note(s.coverage.reviews_since, s.window.start) {
        Some(text) => note(canvas, &text).build(),
        None => canvas.build(),
    }
}
