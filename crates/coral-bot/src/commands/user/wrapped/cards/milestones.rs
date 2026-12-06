use image::RgbaImage;
use render::canvas::{NamedColor, RoundedRect, Text};

use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{CONTENT_WIDTH, MARGIN, frame, line, tile_color};

const MAX_ROWS: usize = 7;

pub fn render(s: &WrappedStats) -> RgbaImage {
    let mut canvas = frame(Slide::Milestones, "Milestones", &s.name);
    for (i, milestone) in s.milestones.iter().take(MAX_ROWS).enumerate() {
        let y = 150 + i as i32 * 82;
        canvas = canvas
            .draw(
                MARGIN,
                y,
                &RoundedRect::new(CONTENT_WIDTH, 68)
                    .corner_radius(18)
                    .background(tile_color()),
            )
            .draw(
                MARGIN + 24,
                y + 22,
                &Text::new(line(milestone, NamedColor::White))
                    .scale(1.75)
                    .max_width(CONTENT_WIDTH - 48),
            );
    }
    canvas.build()
}
