use std::collections::HashMap;

use image::{DynamicImage, RgbaImage};
use render::canvas::{Align, Canvas, NamedColor, RoundedRect, Text};

use crate::commands::stats::bedwars::cards::prestiges::render_prestige;

use super::super::stats::{Slide, WrappedStats, tag_display_name};
use super::{CONTENT_WIDTH, MARGIN, Motion, face, frame, line, number, tag_color, tile_color};

const CATCH_ROW: i32 = 62;
const VIEWED_ROW: i32 = 46;
pub(super) const VIEWED_ROWS: usize = 3;

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    let mut canvas = frame(Slide::Catches, "Catches", &s.name);
    let mut y = 132;
    if !s.catches.is_empty() {
        canvas = canvas.draw(
            MARGIN,
            y,
            &Text::new(line("Top catches", NamedColor::Gray)).scale(1.5),
        );
        y += 34 + s.catches.len() as i32 * CATCH_ROW + 14;
    }
    if !s.most_viewed.is_empty() {
        canvas = canvas.draw(
            MARGIN,
            y,
            &Text::new(line("Most checked tags", NamedColor::Gray)).scale(1.5),
        );
    }
    canvas.build()
}

pub fn render(
    mut canvas: Canvas,
    s: &WrappedStats,
    faces: &HashMap<String, DynamicImage>,
    m: Motion,
) -> RgbaImage {
    let total = s.catches.len() + s.most_viewed.len().min(VIEWED_ROWS);
    let mut y = 132;
    let mut shown = 0;
    if !s.catches.is_empty() {
        y += 34;
        for catch in &s.catches {
            if m.shown(shown, total) {
                canvas = canvas
                    .draw(
                        MARGIN,
                        y,
                        &RoundedRect::new(CONTENT_WIDTH, 54)
                            .corner_radius(14)
                            .background(tile_color()),
                    )
                    .draw(
                        MARGIN + 12,
                        y + 15,
                        &Text::new(line(format!("{}.", shown + 1), NamedColor::Gold)).scale(1.5),
                    );
                canvas = face(canvas, MARGIN + 44, y + 9, 36, faces.get(&catch.uuid));
                canvas = canvas
                    .draw(
                        MARGIN + 92,
                        y + 15,
                        &Text::new(line(&catch.name, NamedColor::White))
                            .scale(1.75)
                            .max_width(260),
                    )
                    .draw(
                        MARGIN + 370,
                        y + 18,
                        &Text::new(line(
                            tag_display_name(&catch.tag_type),
                            tag_color(&catch.tag_type),
                        ))
                        .scale(1.35)
                        .max_width(190),
                    )
                    .draw(
                        MARGIN,
                        y + 15,
                        &Text::new(render_prestige(catch.star, &hypixel::Cosmetics::default()))
                            .scale(1.75)
                            .align_x(Align::Right)
                            .max_width(CONTENT_WIDTH - 16),
                    );
            }
            shown += 1;
            y += CATCH_ROW;
        }
        y += 14;
    }
    if !s.most_viewed.is_empty() {
        let unit = if s.views_exact { "lookups" } else { "checks" };
        y += 34;
        for viewed in s.most_viewed.iter().take(VIEWED_ROWS) {
            if m.shown(shown, total) {
                canvas = canvas.draw(
                    MARGIN,
                    y,
                    &RoundedRect::new(CONTENT_WIDTH, 38)
                        .corner_radius(12)
                        .background(tile_color()),
                );
                canvas = face(canvas, MARGIN + 12, y + 5, 28, faces.get(&viewed.uuid));
                canvas = canvas
                    .draw(
                        MARGIN + 52,
                        y + 10,
                        &Text::new(line(&viewed.name, NamedColor::White))
                            .scale(1.4)
                            .max_width(360),
                    )
                    .draw(
                        MARGIN,
                        y + 10,
                        &Text::new(line(
                            format!("{} {unit}", number(m.count(viewed.count))),
                            NamedColor::Aqua,
                        ))
                        .scale(1.4)
                        .align_x(Align::Right)
                        .max_width(CONTENT_WIDTH - 16),
                    );
            }
            shown += 1;
            y += VIEWED_ROW;
        }
    }
    canvas.build()
}
