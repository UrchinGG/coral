use image::{DynamicImage, RgbaImage};
use render::canvas::NamedColor;

use super::super::YEAR;
use super::super::stats::{Slide, WrappedStats, persona, persona_reason};
use super::{CARD_SIZE, centered, frame, line, pill, skin_image};

const SKIN_HEIGHT: u32 = 390;

pub fn render(s: &WrappedStats, skin: Option<&DynamicImage>) -> RgbaImage {
    let canvas = frame(Slide::Intro, "Your year", &s.name);
    let canvas = skin_image(
        canvas,
        (CARD_SIZE as i32 - SKIN_HEIGHT as i32 * 2 / 3) / 2,
        128,
        SKIN_HEIGHT,
        skin,
    );
    let text_y = if skin.is_some() { 528 } else { 250 };
    let canvas = centered(canvas, text_y, line(&s.name, NamedColor::White), 4.0);
    let canvas = centered(
        canvas,
        text_y + 70,
        line(format!("Your {YEAR} on Urchin"), NamedColor::Gold),
        2.25,
    );
    let canvas = pill(
        canvas,
        CARD_SIZE as i32 / 2,
        text_y + 116,
        line(persona(s).title(), NamedColor::White),
        1.75,
        Slide::Intro,
    );
    centered(
        canvas,
        text_y + 178,
        line(persona_reason(s), NamedColor::Gray),
        1.35,
    )
    .build()
}
