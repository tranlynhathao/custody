//! Number plates, found by LPD-YuNet (Apache-2.0, from the OpenCV model zoo), run with tract. It
//! was trained on Chinese plates; how often it misses others is measured in `bench/things`.

use crate::detect::Image;
use crate::net::Net;
use crate::Rect;
use anyhow::{ensure, Result};
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("../model/license_plate_detection_lpd_yunet_2023mar.onnx");
/// The network looks at every eighth, sixteenth, thirty-second and sixty-fourth pixel, for boxes
/// of these sizes in pixels of its input.
const STEPS: [(usize, &[f32]); 4] = [
    (8, &[10.0, 16.0, 24.0]),
    (16, &[32.0, 48.0]),
    (32, &[64.0, 96.0]),
    (64, &[128.0, 192.0, 256.0]),
];

pub struct PlateDetector {
    net: Net,
    pub threshold: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plate {
    pub rect: Rect,
    pub score: f32,
}

impl PlateDetector {
    pub fn new(threshold: f32) -> Result<Self> {
        Ok(Self {
            net: Net::new(MODEL.to_vec(), 320, 256)?,
            threshold,
        })
    }

    /// Looks at one part of the image, scaled so that its longer side is `side` pixels, enlarged
    /// at most four times.
    pub fn detect_in(&self, image: Image, part: Rect, side: usize) -> Result<Vec<Plate>> {
        ensure!(
            image.data.len() == image.width * image.height * 3
                && image.width > 1
                && image.height > 1,
            "bad image"
        );
        let crop = image.crop(part);
        let scale = (side as f32 / crop.width.max(crop.height) as f32).min(4.0);
        // The boxes the network knows are laid out in multiples of 64.
        let fit = |v: usize| ((v as f32 * scale) as usize).div_ceil(64).max(1) * 64;
        let (wide, tall) = (fit(crop.width), fit(crop.height));
        let input = crop.scaled(scale, wide, tall, 0.0, |v, _| v);
        let tensor = Tensor::from_shape(&[1, 3, tall, wide], &input)?;
        let outputs = self.net.plan(wide, tall)?.run(tvec!(tensor.into()))?;
        let (location, class, overlap) = (
            outputs[0].as_slice::<f32>()?,
            outputs[1].as_slice::<f32>()?,
            outputs[2].as_slice::<f32>()?,
        );
        let mut plates = Vec::new();
        let mut i = 0;
        for (step, sizes) in STEPS {
            for row in 0..tall / step {
                for column in 0..wide / step {
                    for &size in sizes {
                        ensure!(i < overlap.len(), "not an LPD-YuNet network");
                        let score = (class[i * 2 + 1] * overlap[i].clamp(0.0, 1.0)).sqrt();
                        if score >= self.threshold {
                            let cx = (column as f32 + 0.5) * step as f32;
                            let cy = (row as f32 + 0.5) * step as f32;
                            // Four corners, and the box around them.
                            let corner = |k: usize| {
                                let l = &location[i * 14 + k..i * 14 + k + 2];
                                (cx + l[0] * 0.1 * size, cy + l[1] * 0.1 * size)
                            };
                            let corners = [corner(4), corner(6), corner(10), corner(12)];
                            let pixels = corners
                                .iter()
                                .fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, &(x, y)| {
                                    [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)]
                                });
                            let back = pixels.map(|p| p / scale);
                            if let Some(rect) = crop.place(back, image) {
                                plates.push(Plate { rect, score });
                            }
                        }
                        i += 1;
                    }
                }
            }
        }
        ensure!(i == overlap.len(), "not an LPD-YuNet network");
        plates.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut kept: Vec<Plate> = Vec::new();
        for plate in plates {
            if kept.iter().all(|k| k.rect.iou(&plate.rect) <= 0.3) {
                kept.push(plate);
            }
        }
        Ok(kept)
    }
}
