use glam::{Vec2, Vec3, vec2};
use replay_assets::{GLYPH_HEIGHT, Glyphs, TEXELS_PER_PIXEL};
use replay_protocol::Segment;
use replay_render::{MeshVertex, PLAIN, SHEET, quad};

use crate::draw::Draw;

const SCALE: f32 = 1.6 / 60.0;
const RANGE: f32 = 64.0;
const SNEAKING_RANGE: f32 = 32.0;
const SNEAKING_DROP: f32 = 9.374999;
const LINE: f32 = 8.0;
const BACKGROUND: u32 = 0x0000_0040;
const FAINT: u32 = 0x20;
const OPAQUE: u32 = 0xFF;

pub fn name_tag(draw: &mut Draw, anchor: Vec3, text: &str, color: u32, sneaking: bool) {
    let range = if sneaking { SNEAKING_RANGE } else { RANGE };
    if text.is_empty() || anchor.distance_squared(draw.camera.position) > range * range {
        return;
    }
    let billboard = draw.camera.billboard();
    let (right, down) = (billboard.x_axis * SCALE, billboard.y_axis * -SCALE);
    let drop = if sneaking { SNEAKING_DROP } else { 0.0 };
    let at = |x: f32, y: f32| anchor + right * x + down * (y + drop);
    let segments = replay_protocol::legacy_segments(text, color);
    let half = (width(&draw.assets.glyphs, &segments) / 2) as f32;
    let background = quad(
        [
            at(-half - 1.0, -1.0),
            at(half + 1.0, -1.0),
            at(half + 1.0, LINE),
            at(-half - 1.0, LINE),
        ],
        [Vec2::ZERO; 4],
        PLAIN,
        BACKGROUND,
    );
    let scene = &mut *draw.scene;
    let (faint, solid) = if sneaking {
        (&mut scene.blended, None)
    } else {
        (&mut scene.xray, Some(&mut scene.blended))
    };
    faint.extend(background);
    let first = faint.len();
    write(faint, &draw.assets.glyphs, &segments, FAINT, |x, y| {
        at(x - half, y)
    });
    if let Some(solid) = solid {
        solid.extend(faint[first..].iter().map(|vertex| MeshVertex {
            tint: vertex.tint | OPAQUE,
            ..*vertex
        }));
    }
}

/// Writes text from the origin of `at`, which places the font's pixels in the world.
pub fn write(
    out: &mut Vec<MeshVertex>,
    glyphs: &Glyphs,
    segments: &[Segment],
    alpha: u32,
    at: impl Fn(f32, f32) -> Vec3,
) {
    let mut x = 0.0;
    for segment in segments {
        let style = segment.style;
        for c in segment.text.chars() {
            let Some(glyph) = glyphs.get(c, style.bold) else {
                continue;
            };
            let width = f32::from(glyph.width) / TEXELS_PER_PIXEL as f32;
            let corners = [
                at(x, 0.0),
                at(x + width, 0.0),
                at(x + width, LINE),
                at(x, LINE),
            ];
            let [u, v] = [glyph.x, glyph.y].map(f32::from);
            let [u1, v1] = [u + f32::from(glyph.width), v + GLYPH_HEIGHT as f32];
            let uv = [vec2(u, v), vec2(u1, v), vec2(u1, v1), vec2(u, v1)];
            out.extend(quad(corners, uv, SHEET, style.color << 8 | alpha));
            x += f32::from(glyph.advance) / TEXELS_PER_PIXEL as f32;
        }
    }
}

fn width(glyphs: &Glyphs, segments: &[Segment]) -> u32 {
    segments
        .iter()
        .flat_map(|segment| segment.text.chars().map(|c| (c, segment.style.bold)))
        .filter_map(|(c, bold)| glyphs.get(c, bold))
        .map(|glyph| u32::from(glyph.advance) / TEXELS_PER_PIXEL)
        .sum()
}
