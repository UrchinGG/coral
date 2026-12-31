use glam::{Vec2, Vec3, vec2};
use replay_protocol::legacy_segments;

use crate::draw::Draw;
use crate::text;

/// Text, top and scale. Stacked to fit across a phone or a vertical clip, where a wider mark would
/// be cut down to "VERIFI".
const LINES: [(&str, f32, f32); 3] = [
    ("LOCAL", 0.0, 2.0),
    ("FILE", 20.0, 2.0),
    ("UNVERIFIED", 40.0, 1.0),
];
const MIDDLE: Vec2 = vec2(30.0, 24.0);
const DISTANCE: f32 = 8.0;
const ANGLE: f32 = 0.25;
/// Color, opacity and offset of the shadow and of the text on it.
const LAYERS: [(u32, u32, f32); 2] = [(0x000000, 0x50, 2.0), (0xFFFFFF, 0x38, 0.0)];

// In halves of the picture's height.
const PIXEL: f32 = 0.0145;
const SPACING: Vec2 = vec2(1.6, 0.95);
const REACH: f32 = 4.0;

/// Marks the picture of a replay from somebody's own file, which they could have edited.
pub fn mark(draw: &mut Draw) {
    let half = DISTANCE * (draw.camera.fov_y / 2.0).tan();
    let view = draw.camera.billboard();
    let center = draw.camera.position - view.z_axis * DISTANCE;
    let turn = Vec2::from_angle(ANGLE);
    for (color, alpha, shift) in LAYERS {
        for spot in spots() {
            for (line, top, scale) in LINES {
                let corner = vec2(shift, shift + top) - MIDDLE;
                let at = |x: f32, y: f32| -> Vec3 {
                    let pixel = (corner + vec2(x, y) * scale) * vec2(1.0, -1.0) * PIXEL;
                    let place = turn.rotate(spot + pixel) * half;
                    center + view.x_axis * place.x + view.y_axis * place.y
                };
                let segments = legacy_segments(line, color);
                text::write(
                    &mut draw.scene.xray,
                    &draw.assets.glyphs,
                    &segments,
                    alpha,
                    at,
                );
            }
        }
    }
}

/// Every other row is moved half a step, so that no straight cut misses the text.
fn spots() -> impl Iterator<Item = Vec2> {
    let steps = (REACH / SPACING).ceil().as_ivec2();
    (-steps.y..=steps.y).flat_map(move |row| {
        (-steps.x..=steps.x).map(move |column| {
            let stagger = 0.5 * (row & 1) as f32;
            vec2(column as f32 + stagger, row as f32) * SPACING
        })
    })
}
