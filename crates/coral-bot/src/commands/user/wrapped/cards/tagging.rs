use chrono::Utc;
use image::RgbaImage;
use render::canvas::{NamedColor, RoundedRect};

use super::super::YEAR;
use super::super::stats::{
    Slide, WrappedStats, best_day, best_month, days_elapsed, longest_streak, pace, share_of,
};
use super::{
    CONTENT_WIDTH, MARGIN, MONTH_NAMES, Motion, accent, centered, day_label, frame, headline,
    heatmap, highlight, line, note, number, tile_color, type_breakdown, window_year,
};

pub fn render(s: &WrappedStats, m: Motion) -> RgbaImage {
    let t = &s.tags;
    let canvas = frame(Slide::Tagging, "Tagging", &s.name);
    let canvas = headline(
        canvas,
        118,
        &number(m.count(t.placed)),
        "tags placed",
        NamedColor::Red,
    );
    let share = share_of(t.placed, s.community.tags_placed);
    let suffix = format!(" of all tags placed in {YEAR}");
    let comparison = match pace(t.placed, days_elapsed(s.window, Utc::now())) {
        Some(pace) => highlight(&[
            ("That's ", false),
            (&pace, true),
            (" - ", false),
            (&share, true),
            (&suffix, false),
        ]),
        None => highlight(&[(&share, true), (&suffix, false)]),
    };
    let canvas = centered(canvas, 282, comparison, 1.5);
    let canvas = type_breakdown(canvas, 322, &t.by_type, 3, m);
    let canvas = heatmap(
        canvas,
        404,
        window_year(s),
        &t.by_day,
        accent(Slide::Tagging),
        m,
    );
    let mut facts = vec![format!("{} still active", number(t.active))];
    let streak = longest_streak(&t.by_day);
    if streak > 1 {
        facts.push(format!("Longest streak: {streak} days"));
    }
    if let Some((day, count)) = best_day(&t.by_day) {
        facts.push(format!(
            "Most in a day: {count} ({})",
            day_label(window_year(s), day)
        ));
    }
    let canvas = centered(canvas, 530, line(facts.join("   "), NamedColor::Gray), 1.35);
    let canvas = match best_month(s) {
        Some((month, tags, votes)) if m.shown(1, 1) => {
            let mut detail = vec![format!("{} tags", number(tags))];
            if votes > 0 {
                detail.push(format!("{} votes", number(votes)));
            }
            let canvas = canvas.draw(
                MARGIN,
                570,
                &RoundedRect::new(CONTENT_WIDTH, 64)
                    .corner_radius(18)
                    .background(tile_color()),
            );
            centered(
                canvas,
                590,
                highlight(&[
                    (MONTH_NAMES[month], true),
                    (" was your month: ", false),
                    (&detail.join(", "), true),
                ]),
                1.75,
            )
        }
        _ => canvas,
    };
    note(canvas, "Includes tags carried over from the previous bot.").build()
}
