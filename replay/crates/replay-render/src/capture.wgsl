struct Mark {
    origin: vec2<i32>,
    size: vec2<i32>,
}

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var mark: texture_2d<f32>;
@group(0) @binding(2) var<uniform> placed: Mark;

const LUMA = vec3<f32>(0.2126, 0.7152, 0.0722);
const LIMITED = vec2<f32>(219.0, 224.0) / 255.0;
const BLACK = 16.0 / 255.0;
const GRAY = 128.0 / 255.0;

@vertex
fn cover(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let corner = vec2<f32>(vec2<u32>(index << 1u, index) & vec2<u32>(2u));
    return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

fn encoded(linear: vec3<f32>) -> vec3<f32> {
    let low = linear * 12.92;
    let high = 1.055 * pow(max(linear, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, low, linear <= vec3<f32>(0.0031308));
}

fn pixel(at: vec2<i32>) -> vec3<f32> {
    let color = encoded(textureLoad(picture, at, 0).rgb);
    let inside = at - placed.origin;
    if any(inside < vec2<i32>(0)) || any(inside >= placed.size) {
        return color;
    }
    let stamp = textureLoad(mark, inside, 0);
    return mix(color, stamp.rgb, stamp.a);
}

fn luma(at: vec2<i32>) -> f32 {
    return BLACK + LIMITED.x * dot(pixel(at), LUMA);
}

fn chroma(at: vec2<i32>, plane: i32) -> f32 {
    let corner = at * 2;
    let color = (pixel(corner) + pixel(corner + vec2<i32>(1, 0)) + pixel(corner + vec2<i32>(0, 1))
        + pixel(corner + vec2<i32>(1, 1))) / 4.0;
    let y = dot(color, LUMA);
    let difference = select((color.r - y) / 1.5748, (color.b - y) / 1.8556, plane == 0);
    return GRAY + LIMITED.y * difference;
}

// Packs I420 into an RGBA texture a quarter as wide as the picture: every texel holds four bytes in
// a row. The luma rows come first, then the U rows and the V rows, two of them to a texture row.
@fragment
fn pack(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(picture));
    let texel = vec2<i32>(position.xy);
    let x = texel.x * 4;
    if texel.y < size.y {
        return vec4<f32>(
            luma(vec2<i32>(x, texel.y)),
            luma(vec2<i32>(x + 1, texel.y)),
            luma(vec2<i32>(x + 2, texel.y)),
            luma(vec2<i32>(x + 3, texel.y)),
        );
    }
    let below = texel.y - size.y;
    let plane = below / (size.y / 4);
    let half = size.x / 2;
    let row = (below % (size.y / 4)) * 2 + x / half;
    let column = x % half;
    return vec4<f32>(
        chroma(vec2<i32>(column, row), plane),
        chroma(vec2<i32>(column + 1, row), plane),
        chroma(vec2<i32>(column + 2, row), plane),
        chroma(vec2<i32>(column + 3, row), plane),
    );
}
