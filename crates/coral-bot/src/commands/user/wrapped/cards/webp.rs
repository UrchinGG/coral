use anyhow::{Result, anyhow};
use image::RgbaImage;
use webp_animation::{
    AnimParams, Encoder, EncoderOptions, EncodingConfig, EncodingType, LossyEncodingConfig,
};

const PLAY_ONCE: i32 = 1;
const QUALITY: f32 = 85.0;
const METHOD: usize = 2;

pub fn encode(frames: &[RgbaImage], delays_ms: &[i32]) -> Result<Vec<u8>> {
    let first = frames
        .first()
        .ok_or_else(|| anyhow!("no frames to encode"))?;
    let options = EncoderOptions {
        anim_params: AnimParams {
            loop_count: PLAY_ONCE,
        },
        encoding_config: Some(EncodingConfig {
            encoding_type: EncodingType::Lossy(LossyEncodingConfig::default()),
            quality: QUALITY,
            method: METHOD,
        }),
        ..EncoderOptions::default()
    };
    let mut encoder = Encoder::new_with_options(first.dimensions(), options)?;
    let mut timestamp = 0;
    for (frame, delay) in frames.iter().zip(delays_ms) {
        encoder.add_frame(frame.as_raw(), timestamp)?;
        timestamp += delay;
    }
    Ok(encoder.finalize(timestamp)?.to_vec())
}

#[cfg(test)]
mod tests {
    use image::Rgba;
    use webp_animation::Decoder;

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
    fn frames_keep_their_timing_and_stay_visually_close() {
        let frames = vec![
            solid([20, 20, 30, 255], None),
            solid([20, 20, 30, 255], Some((4, [250, 80, 80, 255]))),
            solid([20, 20, 30, 255], Some((20, [80, 250, 80, 255]))),
        ];
        let bytes = encode(&frames, &[60, 60, 4000]).unwrap();
        let decoded: Vec<_> = Decoder::new(&bytes).unwrap().into_iter().collect();
        assert_eq!(decoded.len(), 3);
        let ends: Vec<i32> = decoded.iter().map(|frame| frame.timestamp()).collect();
        assert_eq!(ends, [60, 120, 4120]);
        for (decoded, frame) in decoded.iter().zip(&frames) {
            let raw = decoded.data();
            let expected = frame.as_raw().as_slice();
            assert_eq!(raw.len(), expected.len());
            let mean_diff: f64 = raw
                .iter()
                .zip(expected)
                .map(|(a, b)| a.abs_diff(*b) as f64)
                .sum::<f64>()
                / raw.len() as f64;
            assert!(mean_diff < 5.0, "mean channel diff too high: {mean_diff}");
        }
        assert_ne!(decoded[0].data(), decoded[1].data());
        assert_ne!(decoded[1].data(), decoded[2].data());
    }
}
