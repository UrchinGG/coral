use image::RgbaImage;
use render::canvas::{Align, Canvas, NamedColor, RoundedRect, Text, rgba};

use super::super::stats::{Slide, WrappedStats};
use super::{CONTENT_WIDTH, MARGIN, Motion, accent_color, frame, line, tile_color};

const MAX_ROWS: usize = 6;
const ROW: i32 = 98;

pub fn static_frame(s: &WrappedStats) -> RgbaImage {
    let mut canvas = frame(Slide::Rankings, "Rankings", &s.name);
    let mut ranks: Vec<_> = s.ranks.iter().collect();
    ranks.sort_by_key(|rank| rank.top_percent);
    let track = CONTENT_WIDTH - 48;
    for (i, rank) in ranks.into_iter().take(MAX_ROWS).enumerate() {
        let y = 146 + i as i32 * ROW;
        let color = match rank.top_percent {
            0..=5 => NamedColor::Gold,
            6..=25 => NamedColor::Green,
            _ => NamedColor::White,
        };
        canvas = canvas
            .draw(
                MARGIN,
                y,
                &RoundedRect::new(CONTENT_WIDTH, 84)
                    .corner_radius(18)
                    .background(tile_color()),
            )
            .draw(
                MARGIN + 24,
                y + 16,
                &Text::new(line(&rank.text, color))
                    .scale(1.9)
                    .align_x(Align::Left)
                    .max_width(CONTENT_WIDTH - 48),
            )
            .draw(
                MARGIN + 24,
                y + 56,
                &RoundedRect::new(track, 12)
                    .corner_radius(6)
                    .background(rgba(255, 255, 255, 22)),
            );
    }
    canvas.build()
}

pub fn render(mut canvas: Canvas, s: &WrappedStats, m: Motion) -> RgbaImage {
    let mut ranks: Vec<_> = s.ranks.iter().collect();
    ranks.sort_by_key(|rank| rank.top_percent);
    let rows = ranks.len().min(MAX_ROWS);
    let track = CONTENT_WIDTH - 48;
    for (i, rank) in ranks.into_iter().take(MAX_ROWS).enumerate() {
        let y = 146 + i as i32 * ROW;
        let full = track as f64 * (101 - rank.top_percent.min(100)) as f64 / 100.0;
        let fill = (full * m.part(i, rows)) as u32;
        if fill >= 12 {
            canvas = canvas.draw(
                MARGIN + 24,
                y + 56,
                &RoundedRect::new(fill, 12)
                    .corner_radius(6)
                    .background(accent_color(Slide::Rankings, 230)),
            );
        }
    }
    canvas.build()
}
