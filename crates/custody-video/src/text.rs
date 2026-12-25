//! Writing, found by the text detector of PP-OCRv3 (Apache-2.0, from PaddleOCR, as shipped in
//! the OpenCV model zoo). It says where letters are and reads nothing: a number plate is writing
//! on a vehicle, whatever country it is from.

use crate::detect::Image;
use crate::net::{shape, Net};
use crate::Rect;
use anyhow::{ensure, Result};
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("../model/text_detection_en_ppocrv3_2023may.onnx");
/// How each colour was centred and scaled in training, blue first.
const MEAN: [f32; 3] = [123.675, 116.28, 103.53];
const SPREAD: [f32; 3] = [58.395, 57.12, 57.375];
/// How far the found shape is grown: the network is trained to mark the middle of each word.
const UNCLIP: f32 = 2.0;

pub struct TextDetector {
    net: Net,
    /// The average certainty over a word from which it is reported.
    pub threshold: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Writing {
    pub rect: Rect,
    pub score: f32,
}

impl TextDetector {
    pub fn new(threshold: f32) -> Result<Self> {
        Ok(Self {
            net: Net::new(MODEL.to_vec(), 320, 256)?,
            threshold,
        })
    }

    /// Looks at one part of the image, scaled so that its longer side is `side` pixels, enlarged
    /// at most four times.
    pub fn detect_in(&self, image: Image, part: Rect, side: usize) -> Result<Vec<Writing>> {
        ensure!(
            image.data.len() == image.width * image.height * 3
                && image.width > 1
                && image.height > 1,
            "bad image"
        );
        let crop = image.crop(part);
        let scale = (side as f32 / crop.width.max(crop.height) as f32).min(4.0);
        let scaled = |v: usize| (v as f32 * scale) as usize;
        let (wide, tall) = shape(scaled(crop.width), scaled(crop.height), side);
        let input = crop.scaled(scale, wide, tall, 0.0, |v, c| (v - MEAN[c]) / SPREAD[c]);
        let tensor = Tensor::from_shape(&[1, 3, tall, wide], &input)?;
        let outputs = self.net.plan(wide, tall)?.run(tvec!(tensor.into()))?;
        let map = outputs[0].as_slice::<f32>()?;
        ensure!(map.len() == wide * tall, "not a text detection network");
        let mut found = Vec::new();
        let mut marked: Vec<bool> = map.iter().map(|&p| p > 0.3).collect();
        let mut stack = Vec::new();
        for start in 0..marked.len() {
            if !marked[start] {
                continue;
            }
            // One connected patch of marked pixels is one word.
            marked[start] = false;
            stack.push(start);
            let (mut x0, mut y0, mut x1, mut y1) = (wide, tall, 0, 0);
            let (mut sum, mut count) = (0.0, 0usize);
            while let Some(i) = stack.pop() {
                let (x, y) = (i % wide, i / wide);
                (x0, y0) = (x0.min(x), y0.min(y));
                (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
                sum += map[i];
                count += 1;
                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx < wide && ny < tall && marked[ny * wide + nx] {
                        marked[ny * wide + nx] = false;
                        stack.push(ny * wide + nx);
                    }
                }
            }
            let score = sum / count as f32;
            if score < self.threshold || count < 4 {
                continue;
            }
            let (w, h) = ((x1 - x0) as f32, (y1 - y0) as f32);
            let grow = w * h * UNCLIP / (2.0 * (w + h));
            let pixels = [
                x0 as f32 - grow,
                y0 as f32 - grow,
                x1 as f32 + grow,
                y1 as f32 + grow,
            ];
            if let Some(rect) = crop.place(pixels.map(|p| p / scale), image) {
                found.push(Writing { rect, score });
            }
        }
        Ok(found)
    }
}
