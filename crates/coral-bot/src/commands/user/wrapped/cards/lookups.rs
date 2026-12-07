use image::RgbaImage;
use render::canvas::{Canvas, NamedColor};

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats, share_of};
use super::{
    MONTHS, Motion, WEEKDAYS, accent, bar_columns, bar_labels, busiest, centered, frame,
    headline_label, headline_value, highlight, line, note, number, since_note,
};

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    let l = &s.lookups;
    let canvas = frame(Slide::Lookups, "Lookups", &s.name);
    let canvas = headline_label(canvas, 118, "lookups made");
    let share = share_of(l.total, s.community.requests);
    let canvas = centered(
        canvas,
        282,
        highlight(&[
            (&share, true),
            (&format!(" of all requests served in {YEAR}"), false),
        ]),
        1.5,
    );
    let mut pattern = Vec::new();
    if let Some(month) = busiest(&l.by_month) {
        pattern.push(format!("Busiest month: {}", MONTHS[month]));
    }
    if let Some(day) = busiest(&l.by_weekday) {
        pattern.push(format!("Busiest day: {}", WEEKDAYS[day]));
    }
    if let Some(hour) = busiest(&l.by_hour) {
        pattern.push(format!("Peak hour: {hour:02}:00"));
    }
    let canvas = centered(
        canvas,
        326,
        line(pattern.join("   "), NamedColor::Gray),
        1.4,
    );
    let hours: Vec<String> = (0..24).map(|h| format!("{h:02}")).collect();
    let labels: Vec<&str> = hours.iter().map(String::as_str).collect();
    let canvas = bar_labels(canvas, 380, 270, l.by_hour.len(), &labels);
    let canvas = centered(
        canvas,
        660,
        line("Lookups by hour (UTC)", NamedColor::DarkGray),
        1.25,
    );
    match since_note(s.coverage.lookups_since, s.window.start) {
        Some(text) => note(canvas, &text).build(),
        None => canvas.build(),
    }
}

pub fn render(canvas: Canvas, s: &WrappedStats, m: Motion) -> RgbaImage {
    let l = &s.lookups;
    let canvas = headline_value(canvas, 118, &number(m.count(l.total)), NamedColor::Yellow);
    bar_columns(canvas, 380, 270, &l.by_hour, accent(Slide::Lookups), m).build()
}
