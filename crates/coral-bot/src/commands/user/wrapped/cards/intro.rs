use image::{DynamicImage, RgbaImage};
use render::canvas::NamedColor;

use super::super::YEAR;
use super::super::stats::Slide;
use super::super::stats::{WrappedStats, persona};
use super::{CARD_SIZE, centered, frame, line, skin_image};

pub fn render(s: &WrappedStats, skin: Option<&DynamicImage>) -> RgbaImage {
    let skin_height = 330;
    let canvas = frame(Slide::Intro, "Your year", &s.name);
    let canvas = skin_image(
        canvas,
        (CARD_SIZE as i32 - skin_height as i32 * 2 / 3) / 2,
        150,
        skin_height,
        skin,
    );
    let text_y = if skin.is_some() { 510 } else { 250 };
    let canvas = centered(canvas, text_y, line(&s.name, NamedColor::White), 4.0);
    let canvas = centered(
        canvas,
        text_y + 80,
        line(format!("Your {YEAR} on Urchin"), NamedColor::Gold),
        2.5,
    );
    centered(
        canvas,
        text_y + 130,
        line(persona(s).title(), NamedColor::Aqua),
        2.0,
    )
    .build()
}
