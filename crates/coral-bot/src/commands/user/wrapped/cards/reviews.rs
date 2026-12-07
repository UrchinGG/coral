use image::RgbaImage;
use render::canvas::{Canvas, NamedColor};

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats, share_of};
use super::{
    MONTHS, Motion, accent, bar_columns, bar_labels, centered, frame, headline_label,
    headline_value, highlight, line, note, number, percent, since_note, tile_boxes, tile_values,
};

const LABELS: [&str; 4] = ["submitted", "accepted", "vote accuracy", "evidence"];

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    let r = &s.reviews;
    let canvas = frame(Slide::Reviews, "Reviews", &s.name);
    let canvas = if r.votes_cast > 0 {
        let canvas = headline_label(canvas, 118, "reviews voted on");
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
        headline_label(canvas, 118, "reviews submitted")
    };
    let canvas = tile_boxes(canvas, 326, 110, &LABELS);
    let canvas = if r.votes_by_month.iter().any(|v| *v > 0) {
        let canvas = bar_labels(canvas, 470, 190, r.votes_by_month.len(), &MONTHS);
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

pub fn render(canvas: Canvas, s: &WrappedStats, m: Motion) -> RgbaImage {
    let r = &s.reviews;
    let headline = if r.votes_cast > 0 {
        r.votes_cast
    } else {
        r.submitted
    };
    let canvas = headline_value(canvas, 118, &number(m.count(headline)), NamedColor::Aqua);
    let canvas = tile_values(
        canvas,
        326,
        110,
        vec![
            line(number(m.count(r.submitted)), NamedColor::White),
            line(
                percent(m.count(r.accepted), r.accepted + r.rejected),
                NamedColor::Green,
            ),
            line(
                percent(m.count(r.correct), r.correct + r.incorrect),
                NamedColor::Gold,
            ),
            line(number(m.count(r.evidence_added)), NamedColor::LightPurple),
        ],
    );
    let canvas = if r.votes_by_month.iter().any(|v| *v > 0) {
        bar_columns(
            canvas,
            470,
            190,
            &r.votes_by_month,
            accent(Slide::Reviews),
            m,
        )
    } else {
        canvas
    };
    canvas.build()
}
