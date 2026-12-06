use std::borrow::Cow;
use std::collections::HashMap;

use anyhow::{Result, anyhow};
use color_quant::NeuQuant;
use gif::{DisposalMethod, Encoder, Frame};
use image::RgbaImage;

const SAMPLE_FACTOR: i32 = 10;
const COLORS: usize = 255;
const EXACT_COLORS: usize = 112;
const EXACT_MIN_PIXELS: u32 = 24;
const TRANSPARENT: u8 = 255;

struct Palette {
    exact: HashMap<[u8; 3], u8>,
    quant: NeuQuant,
    rgb: Vec<u8>,
}

impl Palette {
    fn new(image: &RgbaImage) -> Self {
        let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
        for pixel in image.pixels() {
            *counts.entry([pixel[0], pixel[1], pixel[2]]).or_default() += 1;
        }
        let mut frequent: Vec<([u8; 3], u32)> = counts
            .into_iter()
            .filter(|(_, count)| *count >= EXACT_MIN_PIXELS)
            .collect();
        frequent.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        frequent.truncate(EXACT_COLORS);
        let exact: HashMap<[u8; 3], u8> = frequent
            .iter()
            .enumerate()
            .map(|(i, (color, _))| (*color, i as u8))
            .collect();
        let mut rest: Vec<u8> = image
            .pixels()
            .filter(|pixel| !exact.contains_key(&[pixel[0], pixel[1], pixel[2]]))
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect();
        if rest.is_empty() {
            rest.extend([0, 0, 0, 255]);
        }
        let quant = NeuQuant::new(SAMPLE_FACTOR, COLORS - exact.len(), &rest);
        let mut rgb: Vec<u8> = frequent.iter().flat_map(|(color, _)| *color).collect();
        rgb.extend(quant.color_map_rgb());
        rgb.resize(COLORS * 3, 0);
        rgb.extend([0, 0, 0]);
        Self { exact, quant, rgb }
    }

    fn index(&self, pixel: &[u8; 4]) -> u8 {
        match self.exact.get(&[pixel[0], pixel[1], pixel[2]]) {
            Some(index) => *index,
            None => {
                (self.exact.len() + self.quant.index_of(&[pixel[0], pixel[1], pixel[2], 255])) as u8
            }
        }
    }
}

pub fn encode(frames: &[RgbaImage], delays: &[u16]) -> Result<Vec<u8>> {
    let last = frames
        .last()
        .ok_or_else(|| anyhow!("no frames to encode"))?;
    let (width, height) = last.dimensions();
    let palette = Palette::new(last);
    let mut out = Vec::new();
    {
        let mut encoder = Encoder::new(&mut out, width as u16, height as u16, &palette.rgb)?;
        let mut previous: Option<&RgbaImage> = None;
        for (image, delay) in frames
            .iter()
            .zip(delays.iter().chain(std::iter::repeat(&0)))
        {
            let (x0, y0, x1, y1) = match previous {
                None => (0, 0, width, height),
                Some(previous) => changed(previous, image).unwrap_or((0, 0, 1, 1)),
            };
            let mut buffer = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize);
            for y in y0..y1 {
                for x in x0..x1 {
                    let pixel = image.get_pixel(x, y);
                    let same = previous.is_some_and(|previous| previous.get_pixel(x, y) == pixel);
                    buffer.push(match same {
                        true => TRANSPARENT,
                        false => palette.index(&pixel.0),
                    });
                }
            }
            let frame = Frame {
                left: x0 as u16,
                top: y0 as u16,
                width: (x1 - x0) as u16,
                height: (y1 - y0) as u16,
                buffer: Cow::Owned(buffer),
                transparent: previous.map(|_| TRANSPARENT),
                delay: *delay,
                dispose: DisposalMethod::Keep,
                ..Frame::default()
            };
            encoder.write_frame(&frame)?;
            previous = Some(image);
        }
    }
    Ok(out)
}

fn changed(a: &RgbaImage, b: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for (x, y, pixel) in b.enumerate_pixels() {
        if a.get_pixel(x, y) != pixel {
            bounds = Some(match bounds {
                None => (x, y, x + 1, y + 1),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
            });
        }
    }
    bounds
}

#[cfg(test)]
mod tests {
    use image::{AnimationDecoder, Rgba, codecs::gif::GifDecoder};

    use super::*;

    fn solid(color: [u8; 4], square: Option<(u32, [u8; 4])>) -> RgbaImage {
        let mut image = RgbaImage::from_pixel(40, 40, Rgba(color));
        if let Some((at, color)) = square {
            for y in at..at + 8 {
                for x in at..at + 8 {
                    image.put_pixel(x, y, Rgba(color));
                }
            }
        }
        image
    }

    #[test]
    fn frames_play_once_and_end_on_the_last_image() {
        let frames = vec![
            solid([20, 20, 30, 255], None),
            solid([20, 20, 30, 255], Some((4, [250, 80, 80, 255]))),
            solid([20, 20, 30, 255], Some((20, [80, 250, 80, 255]))),
        ];
        let bytes = encode(&frames, &[5, 5, 300]).unwrap();
        assert!(!bytes.windows(11).any(|w| w == b"NETSCAPE2.0"));
        let decoded: Vec<_> = GifDecoder::new(std::io::Cursor::new(bytes))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(decoded.len(), 3);
        let last = decoded.last().unwrap().buffer();
        let close = |a: &Rgba<u8>, b: &Rgba<u8>| (0..3).all(|i| a[i].abs_diff(b[i]) < 24);
        assert!(close(last.get_pixel(24, 24), &Rgba([80, 250, 80, 255])));
        assert!(close(last.get_pixel(6, 6), &Rgba([20, 20, 30, 255])));
        assert_eq!(last.get_pixel(24, 24), &Rgba([80, 250, 80, 255]));
        assert!(close(last.get_pixel(35, 35), &Rgba([20, 20, 30, 255])));
    }
}
