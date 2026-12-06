use image::RgbaImage;
use render::canvas::NamedColor;

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats, share_of};
use super::{
    MONTHS, Motion, WEEKDAYS, accent, bars, busiest, centered, frame, headline, highlight, line,
    note, number, since_note,
};

pub fn render(s: &WrappedStats, m: Motion) -> RgbaImage {
    let l = &s.lookups;
    let canvas = frame(Slide::Lookups, "Lookups", &s.name);
    let canvas = headline(
        canvas,
        118,
        &number(m.count(l.total)),
        "lookups made",
        NamedColor::Yellow,
    );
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
    let canvas = bars(
        canvas,
        380,
        270,
        &l.by_hour,
        &labels,
        accent(Slide::Lookups),
        m,
    );
    let canvas = centered(
        canvas,
        660,
        line("Lookups by hour (Eastern)", NamedColor::DarkGray),
        1.25,
    );
    match since_note(s.coverage.lookups_since, s.window.start) {
        Some(text) => note(canvas, &text).build(),
        None => canvas.build(),
    }
}
