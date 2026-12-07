use image::RgbaImage;
use render::canvas::{Canvas, NamedColor, RoundedRect, Text};

use super::super::stats::{Slide, WrappedStats};
use super::{CONTENT_WIDTH, MARGIN, Motion, accent_color, frame, line, tile_color};

const MAX_ROWS: usize = 7;

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    frame(Slide::Milestones, "Milestones", &s.name).build()
}

pub fn render(mut canvas: Canvas, s: &WrappedStats, m: Motion) -> RgbaImage {
    let rows = s.milestones.len().min(MAX_ROWS);
    for (i, milestone) in s.milestones.iter().take(MAX_ROWS).enumerate() {
        if !m.shown(i, rows) {
            continue;
        }
        let y = 146 + i as i32 * 82;
        canvas = canvas
            .draw(
                MARGIN,
                y,
                &RoundedRect::new(CONTENT_WIDTH, 68)
                    .corner_radius(18)
                    .background(tile_color()),
            )
            .draw(
                MARGIN + 16,
                y + 18,
                &RoundedRect::new(6, 32)
                    .corner_radius(3)
                    .background(accent_color(Slide::Milestones, 255)),
            )
            .draw(
                MARGIN + 38,
                y + 22,
                &Text::new(line(milestone, NamedColor::White))
                    .scale(1.75)
                    .max_width(CONTENT_WIDTH - 62),
            );
    }
    canvas.build()
}
