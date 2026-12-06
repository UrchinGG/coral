mod bedwars;
mod catches;
mod community;
mod gif;
mod intro;
mod lookups;
mod milestones;
mod rankings;
mod reviews;
mod summary;
mod tagging;

use std::sync::LazyLock;

use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use color_quant::NeuQuant;
use image::{DynamicImage, RgbaImage};

use database::to_eastern;
use render::canvas::{
    Align, Canvas, Image, MCText, NamedColor, RoundedRect, Text, TextRenderer, blend, rgb, rgba,
};
use render::cards::format_number;

use super::YEAR;
use super::stats::{Slide, WrappedStats};

pub const CARD_SIZE: u32 = 800;
pub const WATERMARK: &str = "discord.gg/urchin";
pub const FRAMES: usize = 15;

const FRAME_DELAY: u16 = 6;
const HOLD_DELAY: u16 = 400;
const MARGIN: i32 = 40;
const CONTENT_WIDTH: u32 = CARD_SIZE - 2 * MARGIN as u32;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const SHADE: [u8; 4] = [10, 10, 14, 175];
const ACCENT_HEIGHT: u32 = 8;
const LOGO_SIZE: u32 = 300;
const LOGO_ALPHA: f32 = 0.07;
const CELL: u32 = 10;
const CELL_PITCH: u32 = 13;
const BACKDROP_COLORS: usize = 64;
const LEGEND_SCALE: f32 = 1.25;
const LEGEND_GAP: i32 = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Motion(f64);

impl Motion {
    pub const DONE: Self = Self(1.0);

    pub fn at(frame: usize, frames: usize) -> Self {
        let t = frame as f64 / frames.saturating_sub(1).max(1) as f64;
        Self(1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3))
    }

    fn count(self, n: i64) -> i64 {
        (n as f64 * self.0).round() as i64
    }

    fn scale(self, n: f64) -> f64 {
        n * self.0
    }

    fn part(self, i: usize, n: usize) -> f64 {
        let start = i as f64 / n.max(1) as f64 * 0.5;
        ((self.0 - start) / 0.5).clamp(0.0, 1.0)
    }

    fn shown(self, i: usize, n: usize) -> bool {
        self.part(i, n) > 0.0 || self.0 >= 1.0
    }
}

pub struct SlideFile {
    pub bytes: Vec<u8>,
    pub name: &'static str,
}

pub fn is_animated(slide: Slide) -> bool {
    !matches!(slide, Slide::Intro | Slide::Summary)
}

pub fn file_name(slide: Slide) -> &'static str {
    match is_animated(slide) {
        true => "wrapped.gif",
        false => "wrapped.png",
    }
}

pub fn render_file(
    slide: Slide,
    s: &WrappedStats,
    account: usize,
    skin: Option<&DynamicImage>,
) -> Result<SlideFile> {
    let name = file_name(slide);
    if !is_animated(slide) {
        let image = render_slide(slide, s, account, skin, Motion::DONE);
        return Ok(SlideFile {
            bytes: crate::commands::stats::encode_png(&image)?,
            name,
        });
    }
    let frames: Vec<RgbaImage> = (0..FRAMES)
        .map(|frame| render_slide(slide, s, account, skin, Motion::at(frame, FRAMES)))
        .collect();
    let mut delays = vec![FRAME_DELAY; FRAMES];
    if let Some(last) = delays.last_mut() {
        *last = HOLD_DELAY;
    }
    Ok(SlideFile {
        bytes: gif::encode(&frames, &delays)?,
        name,
    })
}

pub fn accent(slide: Slide) -> (u8, u8, u8) {
    match slide {
        Slide::Intro | Slide::Summary => (255, 170, 0),
        Slide::Tagging => (255, 85, 85),
        Slide::Catches => (255, 85, 255),
        Slide::Reviews => (85, 255, 255),
        Slide::Lookups => (255, 255, 85),
        Slide::Bedwars => (255, 140, 60),
        Slide::Rankings => (85, 255, 85),
        Slide::Milestones => (170, 120, 255),
        Slide::Community => (85, 150, 255),
    }
}

static BACKDROPS: LazyLock<Vec<(Slide, DynamicImage)>> = LazyLock::new(|| {
    let logo = faint_logo();
    Slide::ALL
        .into_iter()
        .map(|slide| (slide, compose_backdrop(slide, &logo)))
        .collect()
});

fn backdrop_bytes(slide: Slide) -> &'static [u8] {
    match slide {
        Slide::Intro => include_bytes!("../../../../../assets/wrapped/intro.jpg"),
        Slide::Tagging => include_bytes!("../../../../../assets/wrapped/tagging.jpg"),
        Slide::Catches => include_bytes!("../../../../../assets/wrapped/catches.jpg"),
        Slide::Reviews => include_bytes!("../../../../../assets/wrapped/reviews.jpg"),
        Slide::Lookups => include_bytes!("../../../../../assets/wrapped/lookups.jpg"),
        Slide::Bedwars => include_bytes!("../../../../../assets/wrapped/bedwars.jpg"),
        Slide::Rankings => include_bytes!("../../../../../assets/wrapped/rankings.jpg"),
        Slide::Milestones => include_bytes!("../../../../../assets/wrapped/milestones.jpg"),
        Slide::Community => include_bytes!("../../../../../assets/wrapped/community.jpg"),
        Slide::Summary => include_bytes!("../../../../../assets/wrapped/summary.jpg"),
    }
}

fn faint_logo() -> RgbaImage {
    let mut logo = render::icons::urchin(LOGO_SIZE, LOGO_SIZE / 5).to_rgba8();
    for pixel in logo.pixels_mut() {
        pixel[3] = (pixel[3] as f32 * LOGO_ALPHA) as u8;
    }
    logo
}

fn compose_backdrop(slide: Slide, logo: &RgbaImage) -> DynamicImage {
    let mut image = image::load_from_memory(backdrop_bytes(slide))
        .map(|img| img.to_rgba8())
        .unwrap_or_else(|_| RgbaImage::from_pixel(CARD_SIZE, CARD_SIZE, rgb(17, 17, 22)));
    let shade = rgba(SHADE[0], SHADE[1], SHADE[2], SHADE[3]);
    for pixel in image.pixels_mut() {
        *pixel = blend(*pixel, shade);
    }
    image::imageops::overlay(
        &mut image,
        logo,
        -(LOGO_SIZE as i64) / 5,
        CARD_SIZE as i64 - LOGO_SIZE as i64 * 4 / 5,
    );
    posterize(&mut image);
    let (r, g, b) = accent(slide);
    for y in 0..ACCENT_HEIGHT {
        for x in 0..CARD_SIZE {
            image.put_pixel(x, y, rgb(r, g, b));
        }
    }
    DynamicImage::ImageRgba8(image)
}

fn posterize(image: &mut RgbaImage) {
    let quant = NeuQuant::new(1, BACKDROP_COLORS, image.as_raw());
    for pixel in image.pixels_mut() {
        quant.map_pixel(&mut pixel.0);
        pixel[3] = 255;
    }
}

fn backdrop(slide: Slide) -> &'static DynamicImage {
    BACKDROPS
        .iter()
        .find(|(s, _)| *s == slide)
        .map(|(_, image)| image)
        .expect("every slide has a backdrop")
}

fn tile_color() -> image::Rgba<u8> {
    rgba(8, 8, 12, 150)
}

fn accent_color(slide: Slide, alpha: u8) -> image::Rgba<u8> {
    let (r, g, b) = accent(slide);
    rgba(r, g, b, alpha)
}

pub fn render_slide(
    slide: Slide,
    s: &WrappedStats,
    account: usize,
    skin: Option<&DynamicImage>,
    m: Motion,
) -> RgbaImage {
    match slide {
        Slide::Intro => intro::render(s, skin),
        Slide::Tagging => tagging::render(s, m),
        Slide::Catches => catches::render(s, m),
        Slide::Reviews => reviews::render(s, m),
        Slide::Lookups => lookups::render(s, m),
        Slide::Bedwars => bedwars::render(s, account, m),
        Slide::Rankings => rankings::render(s, m),
        Slide::Milestones => milestones::render(s, m),
        Slide::Community => community::render(s, m),
        Slide::Summary => summary::render(s, account, skin),
    }
}

fn line(text: impl Into<String>, color: impl Into<mctext::TextColor>) -> MCText {
    MCText::new().span(text).color(color).build()
}

fn join(parts: Vec<MCText>) -> MCText {
    parts.into_iter().flat_map(MCText::into_spans).collect()
}

fn text_width(text: &MCText, scale: f32) -> u32 {
    TextRenderer::new().measure(text, scale * 16.0).0.ceil() as u32
}

fn tag_color(tag_type: &str) -> (u8, u8, u8) {
    let hex = blacklist::lookup(tag_type)
        .map(|tag| tag.color)
        .unwrap_or(0xAAAAAA);
    ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn tag_icon(tag_type: &str, size: u32) -> Option<DynamicImage> {
    let tag = blacklist::lookup(tag_type)?;
    render::icons::tag_icon(tag.icon, size, tag.color)
}

fn frame(slide: Slide, title: &str, name: &str) -> Canvas {
    Canvas::new(CARD_SIZE, CARD_SIZE)
        .draw(0, 0, &Image::new(backdrop(slide)))
        .draw(
            MARGIN,
            36,
            &Text::new(line(format!("{YEAR} WRAPPED"), NamedColor::Gold)).scale(1.5),
        )
        .draw(
            0,
            36,
            &Text::new(line(name, NamedColor::Gray))
                .scale(1.5)
                .align_x(Align::Right)
                .max_width(CARD_SIZE - MARGIN as u32),
        )
        .draw(
            MARGIN,
            66,
            &Text::new(line(title, NamedColor::White)).scale(3.0),
        )
        .draw(
            MARGIN,
            112,
            &RoundedRect::new(64, 5)
                .corner_radius(2)
                .background(accent_color(slide, 255)),
        )
        .draw(
            0,
            CARD_SIZE as i32 - 46,
            &Text::new(line(WATERMARK, NamedColor::Gray))
                .scale(1.5)
                .align_x(Align::Right)
                .max_width(CARD_SIZE - MARGIN as u32),
        )
}

fn centered(canvas: Canvas, y: i32, text: MCText, scale: f32) -> Canvas {
    canvas.draw(
        MARGIN,
        y,
        &Text::new(text)
            .scale(scale)
            .align_x(Align::Center)
            .max_width(CONTENT_WIDTH),
    )
}

fn headline(canvas: Canvas, y: i32, value: &str, label: &str, color: NamedColor) -> Canvas {
    let canvas = centered(canvas, y + 8, line(value, color), 6.0);
    centered(canvas, y + 124, line(label, NamedColor::Gray), 2.0)
}

fn note(canvas: Canvas, text: &str) -> Canvas {
    canvas.draw(
        MARGIN,
        CARD_SIZE as i32 - 80,
        &Text::new(line(text, NamedColor::DarkGray))
            .scale(1.25)
            .max_width(CONTENT_WIDTH),
    )
}

fn highlight(parts: &[(&str, bool)]) -> MCText {
    join(
        parts
            .iter()
            .map(|(text, strong)| match strong {
                true => line(*text, NamedColor::White),
                false => line(*text, NamedColor::Gray),
            })
            .collect(),
    )
}

fn pill(canvas: Canvas, center_x: i32, y: i32, text: MCText, scale: f32, slide: Slide) -> Canvas {
    let width = text_width(&text, scale) + 40;
    let height = (scale * 16.0) as u32 + 20;
    let x = center_x - width as i32 / 2;
    canvas
        .draw(
            x,
            y,
            &RoundedRect::new(width, height)
                .corner_radius(height / 2)
                .background(accent_color(slide, 70)),
        )
        .draw(
            x + 20,
            y + 11,
            &Text::new(text).scale(scale).max_width(width - 40),
        )
}

struct Tile<'a> {
    value: MCText,
    label: &'a str,
}

impl<'a> Tile<'a> {
    fn text(value: MCText, label: &'a str) -> Self {
        Self { value, label }
    }

    fn new(value: impl Into<String>, color: impl Into<mctext::TextColor>, label: &'a str) -> Self {
        Self {
            value: line(value, color),
            label,
        }
    }
}

fn tile_grid(mut canvas: Canvas, y: i32, height: u32, columns: usize, all: Vec<Tile>) -> Canvas {
    let mut rest = all;
    let mut row = 0;
    while !rest.is_empty() {
        let tail = rest.split_off(columns.min(rest.len()));
        canvas = tiles(canvas, y + row * (height as i32 + 12), height, rest);
        rest = tail;
        row += 1;
    }
    canvas
}

fn tiles(mut canvas: Canvas, y: i32, height: u32, tiles: Vec<Tile>) -> Canvas {
    let count = tiles.len().max(1) as u32;
    let gap = 16;
    let width = (CONTENT_WIDTH - gap * (count - 1)) / count;
    for (i, tile) in tiles.into_iter().enumerate() {
        let x = MARGIN + (i as u32 * (width + gap)) as i32;
        canvas = canvas
            .draw(
                x,
                y,
                &RoundedRect::new(width, height)
                    .corner_radius(18)
                    .background(tile_color()),
            )
            .draw(
                x + 12,
                y + (height as i32 / 2) - 30,
                &Text::new(tile.value)
                    .scale(2.75)
                    .align_x(Align::Center)
                    .max_width(width - 24),
            )
            .draw(
                x + 12,
                y + height as i32 - 34,
                &Text::new(line(tile.label, NamedColor::Gray))
                    .scale(1.25)
                    .align_x(Align::Center)
                    .max_width(width - 24),
            );
    }
    canvas
}

#[allow(clippy::too_many_arguments)]
fn bars(
    mut canvas: Canvas,
    y: i32,
    height: u32,
    values: &[i64],
    labels: &[&str],
    color: (u8, u8, u8),
    m: Motion,
) -> Canvas {
    let count = values.len().max(1) as u32;
    let gap = 6;
    let width = (CONTENT_WIDTH - gap * (count - 1)) / count;
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    let label_every = count.div_ceil(12) as usize;
    for (i, value) in values.iter().enumerate() {
        let x = MARGIN + (i as u32 * (width + gap)) as i32;
        let full = (height - 24) as f64 * *value as f64 / max as f64;
        let bar = (full * m.part(i, values.len())).max(4.0) as u32;
        let fill = if *value > 0 {
            rgb(color.0, color.1, color.2)
        } else {
            tile_color()
        };
        canvas = canvas.draw(
            x,
            y + (height - 24 - bar) as i32,
            &RoundedRect::new(width, bar)
                .corner_radius(4.min(width / 2))
                .background(fill),
        );
        if i % label_every == 0
            && let Some(label) = labels.get(i)
        {
            canvas = canvas.draw(
                x - 10,
                y + height as i32 - 18,
                &Text::new(line(*label, NamedColor::Gray))
                    .scale(1.0)
                    .align_x(Align::Center)
                    .max_width(width + 20),
            );
        }
    }
    canvas
}

fn type_breakdown(
    mut canvas: Canvas,
    y: i32,
    by_type: &[(String, i64)],
    legend: usize,
    m: Motion,
) -> Canvas {
    let total: i64 = by_type.iter().map(|(_, n)| n).sum::<i64>().max(1);
    let shown = m.scale(CONTENT_WIDTH as f64) as i32;
    let mut x = MARGIN;
    let mut starts = Vec::with_capacity(by_type.len());
    for (i, (tag_type, count)) in by_type.iter().enumerate() {
        starts.push(x);
        let last = i + 1 == by_type.len();
        let full = if last {
            (MARGIN + CONTENT_WIDTH as i32 - x).max(0)
        } else {
            (CONTENT_WIDTH as i64 * count / total) as i32
        };
        let width = full.min(MARGIN + shown - x).max(0) as u32;
        if width > 0 {
            let (r, g, b) = tag_color(tag_type);
            canvas = canvas.draw(
                x,
                y,
                &RoundedRect::new(width, 22)
                    .corner_radius(0)
                    .background(rgb(r, g, b)),
            );
        }
        x += full;
    }
    let column = CONTENT_WIDTH as i32 / 3;
    let single_row = legend <= 3;
    let right = MARGIN + CONTENT_WIDTH as i32;
    let mut next_free = MARGIN;
    for (i, (tag_type, count)) in by_type.iter().take(legend).enumerate() {
        let label = join(vec![
            line(
                format!("{} ", super::stats::tag_display_name(tag_type)),
                tag_color(tag_type),
            ),
            line(super::stats::share_of(*count, total), NamedColor::Gray),
        ]);
        let icon = tag_icon(tag_type, 20);
        let icon_width = if icon.is_some() { 26 } else { 0 };
        let (lx, ly, max_width) = if single_row {
            let width = icon_width + text_width(&label, LEGEND_SCALE) as i32;
            let lx = starts[i].max(next_free).min(right - width).max(MARGIN);
            if lx < next_free {
                break;
            }
            next_free = lx + width + LEGEND_GAP;
            (lx, y + 36, (right - lx - icon_width) as u32)
        } else {
            let lx = MARGIN + (i as i32 % 3) * column;
            (
                lx,
                y + 36 + (i as i32 / 3) * 30,
                (column - icon_width - 8) as u32,
            )
        };
        if let Some(icon) = icon {
            canvas = canvas.draw(lx, ly - 2, &Image::new(&icon));
        }
        canvas = canvas.draw(
            lx + icon_width,
            ly,
            &Text::new(label).scale(LEGEND_SCALE).max_width(max_width),
        );
    }
    canvas
}

fn heatmap(
    mut canvas: Canvas,
    y: i32,
    year: i32,
    by_day: &[i64],
    color: (u8, u8, u8),
    m: Motion,
) -> Canvas {
    let jan_first = NaiveDate::from_ymd_opt(year, 1, 1).unwrap_or_default();
    let offset = jan_first.weekday().num_days_from_sunday() as usize;
    let days = if NaiveDate::from_ymd_opt(year, 12, 31).is_some_and(|d| d.ordinal() == 366) {
        366
    } else {
        365
    };
    let grid_x = MARGIN + 34;
    let columns = (days + offset).div_ceil(7);
    let max = by_day.iter().take(days).copied().max().unwrap_or(0).max(1);
    for (row, label) in [(1, "Mon"), (3, "Wed"), (5, "Fri")] {
        canvas = canvas.draw(
            MARGIN,
            y + 22 + row * CELL_PITCH as i32 - 1,
            &Text::new(line(label, NamedColor::DarkGray)).scale(0.75),
        );
    }
    for (month, label) in MONTHS.iter().enumerate() {
        let first = NaiveDate::from_ymd_opt(year, month as u32 + 1, 1)
            .map(|d| d.ordinal0() as usize)
            .unwrap_or(0);
        let column = (first + offset) / 7;
        canvas = canvas.draw(
            grid_x + (column as u32 * CELL_PITCH) as i32,
            y,
            &Text::new(line(*label, NamedColor::Gray)).scale(0.85),
        );
    }
    let reveal = m.scale(columns as f64).ceil() as usize;
    for day in 0..days {
        let slot = day + offset;
        let (column, row) = (slot / 7, slot % 7);
        let count = by_day.get(day).copied().unwrap_or(0);
        let fill = if count == 0 || column >= reveal {
            rgba(255, 255, 255, 18)
        } else {
            let level = ((count * 4 + max - 1) / max).clamp(1, 4);
            rgba(
                color.0,
                color.1,
                color.2,
                [0, 90, 140, 200, 255][level as usize],
            )
        };
        canvas = canvas.draw(
            grid_x + (column as u32 * CELL_PITCH) as i32,
            y + 22 + (row as u32 * CELL_PITCH) as i32,
            &RoundedRect::new(CELL, CELL)
                .corner_radius(2)
                .background(fill),
        );
    }
    canvas
}

fn skin_image(canvas: Canvas, x: i32, y: i32, height: u32, skin: Option<&DynamicImage>) -> Canvas {
    match skin {
        Some(skin) => canvas.draw(x, y, &Image::new(skin).size(height * 2 / 3, height)),
        None => canvas,
    }
}

fn face(canvas: Canvas, x: i32, y: i32, size: u32, face: Option<&DynamicImage>) -> Canvas {
    match face {
        Some(face) => canvas.draw(x, y, &Image::new(face).size(size, size)),
        None => canvas.draw(
            x,
            y,
            &RoundedRect::new(size, size)
                .corner_radius(4)
                .background(rgba(255, 255, 255, 30)),
        ),
    }
}

fn busiest(values: &[i64]) -> Option<usize> {
    values
        .iter()
        .enumerate()
        .filter(|(_, v)| **v > 0)
        .max_by_key(|(i, v)| (**v, std::cmp::Reverse(*i)))
        .map(|(i, _)| i)
}

fn since_note(since: Option<DateTime<Utc>>, window_start: DateTime<Utc>) -> Option<String> {
    let since = since.filter(|since| *since > window_start)?;
    let eastern = to_eastern(since);
    Some(format!(
        "Tracked since {} {}",
        MONTHS[eastern.month0() as usize],
        eastern.year()
    ))
}

fn number(n: i64) -> String {
    format_number(n.max(0) as u64)
}

fn percent(part: i64, whole: i64) -> String {
    if whole <= 0 {
        return "-".into();
    }
    format!("{}%", (part * 100 + whole / 2) / whole)
}

fn window_year(s: &WrappedStats) -> i32 {
    to_eastern(s.window.start).year()
}

fn day_label(year: i32, day: usize) -> String {
    NaiveDate::from_ymd_opt(year, 1, 1)
        .and_then(|d| d.checked_add_days(chrono::Days::new(day as u64)))
        .map(|d| d.format("%b %-d").to_string())
        .unwrap_or_default()
}

fn preview_stats(player: &crate::preview::PlayerData) -> WrappedStats {
    let mut s = super::stats::fixture();
    if !player.username.is_empty() {
        s.name = player.username.clone();
    }
    s
}

pub fn preview(slide: Slide, player: &crate::preview::PlayerData) -> RgbaImage {
    render_slide(
        slide,
        &preview_stats(player),
        0,
        player.skin.as_ref(),
        Motion::DONE,
    )
}

pub fn preview_file(slide: Slide, player: &crate::preview::PlayerData) -> Result<SlideFile> {
    render_file(slide, &preview_stats(player), 0, player.skin.as_ref())
}

#[cfg(test)]
mod tests {
    use image::AnimationDecoder;
    use image::codecs::gif::GifDecoder;

    use super::*;
    use crate::commands::user::wrapped::stats::{WrappedStats, fixture, slides};

    #[test]
    fn every_slide_renders_square() {
        ::render::init_canvas();
        let s = fixture();
        for slide in slides(&s) {
            for m in [Motion::at(0, FRAMES), Motion::DONE] {
                let img = render_slide(slide, &s, 0, None, m);
                assert_eq!(
                    (img.width(), img.height()),
                    (CARD_SIZE, CARD_SIZE),
                    "{slide:?}"
                );
            }
        }
    }

    #[test]
    fn animated_slides_encode_nearly_pixel_exact() {
        ::render::init_canvas();
        let s = fixture();
        for slide in slides(&s).into_iter().filter(|slide| is_animated(*slide)) {
            let file = render_file(slide, &s, 0, None).unwrap();
            let frames: Vec<_> = GifDecoder::new(std::io::Cursor::new(file.bytes))
                .unwrap()
                .into_frames()
                .collect_frames()
                .unwrap();
            let decoded = frames.last().unwrap().buffer();
            let rendered = render_slide(slide, &s, 0, None, Motion::DONE);
            let same = decoded
                .pixels()
                .zip(rendered.pixels())
                .filter(|(a, b)| a.0[..3] == b.0[..3])
                .count();
            let share = same as f64 / (CARD_SIZE * CARD_SIZE) as f64;
            assert!(share >= 0.98, "{slide:?} only {share:.4} exact");
        }
    }

    #[test]
    fn empty_stats_render_without_panicking() {
        ::render::init_canvas();
        let s = WrappedStats::default();
        for slide in Slide::ALL {
            render_slide(slide, &s, 0, None, Motion::at(3, FRAMES));
            render_slide(slide, &s, 0, None, Motion::DONE);
        }
    }

    #[test]
    fn slides_have_their_own_background() {
        ::render::init_canvas();
        let s = fixture();
        let intro = render_slide(Slide::Intro, &s, 0, None, Motion::DONE);
        let tagging = render_slide(Slide::Tagging, &s, 0, None, Motion::DONE);
        let region = |img: &RgbaImage| {
            image::imageops::crop_imm(img, 0, 300, 30, 200)
                .to_image()
                .pixels()
                .copied()
                .collect::<Vec<_>>()
        };
        assert_ne!(region(&intro), region(&tagging));
        assert!(region(&intro).windows(2).any(|w| w[0] != w[1]));
        assert_eq!(*intro.get_pixel(400, 2), rgb(255, 170, 0));
        assert_eq!(*tagging.get_pixel(400, 2), rgb(255, 85, 85));
    }

    #[test]
    fn watermark_corner_is_drawn() {
        ::render::init_canvas();
        let s = fixture();
        let img = render_slide(Slide::Intro, &s, 0, None, Motion::DONE);
        let corner =
            image::imageops::crop_imm(&img, CARD_SIZE - 260, CARD_SIZE - 50, 250, 40).to_image();
        let background = img.get_pixel(CARD_SIZE - 5, CARD_SIZE - 5);
        assert!(corner.pixels().any(|p| p != background));
    }

    #[test]
    fn motion_eases_from_zero_to_done() {
        assert_eq!(Motion::at(0, FRAMES), Motion(0.0));
        assert_eq!(Motion::at(FRAMES - 1, FRAMES), Motion::DONE);
        assert!(Motion::at(FRAMES / 2, FRAMES).0 > 0.5);
        assert_eq!(Motion(0.5).count(142), 71);
        assert_eq!(Motion::DONE.part(9, 10), 1.0);
        assert_eq!(Motion(0.0).part(0, 10), 0.0);
    }

    #[test]
    fn animated_slides_are_gifs_that_count_up_and_static_slides_are_pngs() {
        ::render::init_canvas();
        let s = fixture();
        let summary = render_file(Slide::Summary, &s, 0, None).unwrap();
        assert_eq!(summary.name, "wrapped.png");
        assert!(summary.bytes.starts_with(b"\x89PNG"));

        let tagging = render_file(Slide::Tagging, &s, 0, None).unwrap();
        assert_eq!(tagging.name, "wrapped.gif");
        let frames: Vec<_> = GifDecoder::new(std::io::Cursor::new(tagging.bytes))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), FRAMES);
        let first = frames[0].buffer();
        let last = frames[FRAMES - 1].buffer();
        let expected = render_slide(Slide::Tagging, &s, 0, None, Motion::DONE);
        let diff = |a: &RgbaImage, b: &RgbaImage| {
            a.pixels()
                .zip(b.pixels())
                .map(|(p, q)| (0..3).map(|i| p[i].abs_diff(q[i]) as u64).sum::<u64>())
                .sum::<u64>()
                / (CARD_SIZE as u64 * CARD_SIZE as u64)
        };
        assert!(diff(last, &expected) < 12, "{}", diff(last, &expected));
        assert!(diff(first, last) > 0);
    }
}
