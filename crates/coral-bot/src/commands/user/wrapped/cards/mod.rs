mod bedwars;
mod community;
mod intro;
mod lookups;
mod milestones;
mod rankings;
mod reviews;
mod summary;
mod tagging;

use chrono::{DateTime, Datelike, Utc};
use image::{DynamicImage, RgbaImage};

use database::to_eastern;
use render::canvas::{Align, Canvas, Image, MCText, NamedColor, RoundedRect, Text, rgb, rgba};
use render::cards::format_number;

use super::YEAR;
use super::stats::{Slide, WrappedStats};

pub const CARD_SIZE: u32 = 800;
pub const WATERMARK: &str = "discord.gg/urchin";

const MARGIN: i32 = 40;
const CONTENT_WIDTH: u32 = CARD_SIZE - 2 * MARGIN as u32;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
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

fn background() -> image::Rgba<u8> {
    rgb(17, 17, 22)
}

fn tile_color() -> image::Rgba<u8> {
    rgba(255, 255, 255, 16)
}

pub fn render_slide(
    slide: Slide,
    s: &WrappedStats,
    account: usize,
    skin: Option<&DynamicImage>,
) -> RgbaImage {
    match slide {
        Slide::Intro => intro::render(s, skin),
        Slide::Tagging => tagging::render(s),
        Slide::Reviews => reviews::render(s),
        Slide::Lookups => lookups::render(s),
        Slide::Bedwars => bedwars::render(s, account),
        Slide::Rankings => rankings::render(s),
        Slide::Milestones => milestones::render(s),
        Slide::Community => community::render(s),
        Slide::Summary => summary::render(s, account, skin),
    }
}

fn line(text: impl Into<String>, color: impl Into<mctext::TextColor>) -> MCText {
    MCText::new().span(text).color(color).build()
}

fn tag_color(tag_type: &str) -> (u8, u8, u8) {
    let hex = blacklist::lookup(tag_type)
        .map(|tag| tag.color)
        .unwrap_or(0xAAAAAA);
    ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn frame(title: &str, name: &str) -> Canvas {
    Canvas::new(CARD_SIZE, CARD_SIZE)
        .background(background())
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
            0,
            CARD_SIZE as i32 - 46,
            &Text::new(line(WATERMARK, NamedColor::DarkGray))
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

struct Tile<'a> {
    value: MCText,
    label: &'a str,
}

impl<'a> Tile<'a> {
    fn new(value: impl Into<String>, color: impl Into<mctext::TextColor>, label: &'a str) -> Self {
        Self {
            value: line(value, color),
            label,
        }
    }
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

fn bars(
    mut canvas: Canvas,
    y: i32,
    height: u32,
    values: &[i64],
    labels: &[&str],
    color: (u8, u8, u8),
) -> Canvas {
    let count = values.len().max(1) as u32;
    let gap = 6;
    let width = (CONTENT_WIDTH - gap * (count - 1)) / count;
    let max = values.iter().copied().max().unwrap_or(0).max(1);
    let label_every = count.div_ceil(12) as usize;
    for (i, value) in values.iter().enumerate() {
        let x = MARGIN + (i as u32 * (width + gap)) as i32;
        let bar = ((height - 24) as i64 * value / max).max(4) as u32;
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

fn skin_image(canvas: Canvas, x: i32, y: i32, height: u32, skin: Option<&DynamicImage>) -> Canvas {
    match skin {
        Some(skin) => canvas.draw(x, y, &Image::new(skin).size(height * 2 / 3, height)),
        None => canvas,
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

pub fn preview(slide: Slide, player: &crate::preview::PlayerData) -> RgbaImage {
    let mut s = super::stats::fixture();
    if !player.username.is_empty() {
        s.name = player.username.clone();
    }
    render_slide(slide, &s, 0, player.skin.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::user::wrapped::stats::{WrappedStats, fixture, slides};

    #[test]
    fn every_slide_renders_square() {
        ::render::init_canvas();
        let s = fixture();
        for slide in slides(&s) {
            let img = render_slide(slide, &s, 0, None);
            assert_eq!(
                (img.width(), img.height()),
                (CARD_SIZE, CARD_SIZE),
                "{slide:?}"
            );
        }
    }

    #[test]
    fn empty_stats_render_without_panicking() {
        ::render::init_canvas();
        let s = WrappedStats::default();
        for slide in slides(&s) {
            render_slide(slide, &s, 0, None);
        }
    }

    #[test]
    fn watermark_corner_is_drawn() {
        ::render::init_canvas();
        let s = fixture();
        let img = render_slide(Slide::Intro, &s, 0, None);
        let corner =
            image::imageops::crop_imm(&img, CARD_SIZE - 260, CARD_SIZE - 50, 250, 40).to_image();
        let background = img.get_pixel(CARD_SIZE - 5, CARD_SIZE - 5);
        assert!(corner.pixels().any(|p| p != background));
    }
}
