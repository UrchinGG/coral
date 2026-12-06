use image::RgbaImage;
use render::canvas::NamedColor;

use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{
    MONTHS, WEEKDAYS, bars, busiest, centered, frame, headline, line, note, number, since_note,
};

pub fn render(s: &WrappedStats) -> RgbaImage {
    let l = &s.lookups;
    let canvas = frame(Slide::Lookups, "Lookups", &s.name);
    let canvas = headline(
        canvas,
        130,
        &number(l.total),
        "lookups made",
        NamedColor::Yellow,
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
        320,
        line(pattern.join("   "), NamedColor::Gray),
        1.5,
    );
    let hours: Vec<String> = (0..24).map(|h| format!("{h:02}")).collect();
    let labels: Vec<&str> = hours.iter().map(String::as_str).collect();
    let canvas = bars(canvas, 380, 260, &l.by_hour, &labels, (255, 255, 85));
    let canvas = centered(
        canvas,
        650,
        line("Lookups by hour (Eastern)", NamedColor::DarkGray),
        1.25,
    );
    match since_note(s.coverage.lookups_since, s.window.start) {
        Some(text) => note(canvas, &text).build(),
        None => canvas.build(),
    }
}
