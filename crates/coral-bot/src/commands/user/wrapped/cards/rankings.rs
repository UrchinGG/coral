use image::RgbaImage;
use render::canvas::{Align, NamedColor, RoundedRect, Text};

use super::super::stats::Slide;
use super::super::stats::WrappedStats;
use super::{CONTENT_WIDTH, MARGIN, frame, line, tile_color};

const MAX_ROWS: usize = 6;

pub fn render(s: &WrappedStats) -> RgbaImage {
    let mut canvas = frame(Slide::Rankings, "Rankings", &s.name);
    let mut ranks: Vec<_> = s.ranks.iter().collect();
    ranks.sort_by_key(|rank| rank.top_percent);
    for (i, rank) in ranks.into_iter().take(MAX_ROWS).enumerate() {
        let y = 150 + i as i32 * 96;
        let color = match rank.top_percent {
            0..=5 => NamedColor::Gold,
            6..=25 => NamedColor::Green,
            _ => NamedColor::White,
        };
        canvas = canvas
            .draw(
                MARGIN,
                y,
                &RoundedRect::new(CONTENT_WIDTH, 80)
                    .corner_radius(18)
                    .background(tile_color()),
            )
            .draw(
                MARGIN + 24,
                y + 26,
                &Text::new(line(&rank.text, color))
                    .scale(2.0)
                    .align_x(Align::Left)
                    .max_width(CONTENT_WIDTH - 48),
            );
    }
    canvas.build()
}
