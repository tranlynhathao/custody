//! People, found by YOLOX (Apache-2.0, from Megvii) run with tract. A person whose face the face
//! detector does not see still has a head, and [`head`] says where it is likely to be.

use crate::detect::Image;
use crate::Rect;
use anyhow::{ensure, Result};
use tract_onnx::prelude::*;

/// YOLOX-s, chosen over the nano and tiny models by the measurement in `bench/faces`.
const SHIPPED: &[u8] = include_bytes!("../model/yolox_s.onnx");
const SHIPPED_SIDE: usize = 640;

/// The score from which a person's head is hidden, and the score from which the face detector
/// looks at that head again, enlarged. Both from the measurement, as are the three numbers in
/// [`head`].
pub const THRESHOLD: f32 = 0.2;
pub const LOOK_CLOSER: f32 = 0.3;

/// Where the head of a person is likely to be, for a picture of this width and height: at the
/// top of their box and in the middle of it, as tall as 0.24 of the box but no taller than 0.9 of
/// its width, and 0.8 as wide as tall.
pub fn head(person: Rect, width: usize, height: usize) -> Rect {
    let aspect = width as f32 / height as f32;
    let tall = (person.h * 0.24).min(person.w * aspect * 0.9);
    let wide = person.w.min(tall * 0.8 / aspect);
    Rect {
        x: person.x + (person.w - wide) / 2.0,
        y: person.y,
        w: wide,
        h: tall,
    }
}

/// Of the 80 classes of COCO, the first is a person.
const CLASSES: usize = 80;
const STRIDES: [usize; 3] = [8, 16, 32];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Person {
    pub rect: Rect,
    pub score: f32,
}

pub struct PersonDetector {
    model: TypedRunnableModel<TypedModel>,
    side: usize,
    pub threshold: f32,
}

impl PersonDetector {
    pub fn shipped() -> Result<Self> {
        Self::new(SHIPPED, SHIPPED_SIDE, THRESHOLD)
    }

    /// `side` is the square input of the network: 416 for the nano and tiny models, 640 above.
    pub fn new(model: &[u8], side: usize, threshold: f32) -> Result<Self> {
        let model = tract_onnx::onnx()
            .model_for_read(&mut &model[..])?
            .with_input_fact(0, f32::fact([1, 3, side, side]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(Self {
            model,
            side,
            threshold,
        })
    }

    pub fn detect(&self, image: Image) -> Result<Vec<Person>> {
        self.detect_from(image, self.threshold)
    }

    /// The same with another score from which a person counts.
    pub fn detect_from(&self, image: Image, threshold: f32) -> Result<Vec<Person>> {
        ensure!(
            image.data.len() == image.width * image.height * 3
                && image.width > 1
                && image.height > 1,
            "bad image"
        );
        let side = self.side;
        let scale = side as f32 / image.width.max(image.height) as f32;
        let inner_w = ((image.width as f32 * scale) as usize).min(side);
        let inner_h = ((image.height as f32 * scale) as usize).min(side);
        // The network was trained with the picture in the top left corner and grey around it.
        let mut input = vec![114f32; 3 * side * side];
        for y in 0..inner_h {
            let fy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, image.height as f32 - 1.0);
            let (y0, wy) = (fy as usize, fy.fract());
            let y1 = (y0 + 1).min(image.height - 1);
            for x in 0..inner_w {
                let fx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, image.width as f32 - 1.0);
                let (x0, wx) = (fx as usize, fx.fract());
                let x1 = (x0 + 1).min(image.width - 1);
                let at = |x: usize, y: usize, c: usize| {
                    f32::from(image.data[(y * image.width + x) * 3 + c])
                };
                for c in 0..3 {
                    let upper = at(x0, y0, c) * (1.0 - wx) + at(x1, y0, c) * wx;
                    let lower = at(x0, y1, c) * (1.0 - wx) + at(x1, y1, c) * wx;
                    input[c * side * side + y * side + x] = upper * (1.0 - wy) + lower * wy;
                }
            }
        }
        let tensor = Tensor::from_shape(&[1, 3, side, side], &input)?;
        let outputs = self.model.run(tvec!(tensor.into()))?;
        // One row for each cell of each grid: x, y, width, height, objectness, 80 classes.
        let rows = outputs[0].as_slice::<f32>()?;
        let cells: usize = STRIDES.iter().map(|s| (side / s).pow(2)).sum();
        ensure!(rows.len() == cells * (5 + CLASSES), "not a YOLOX network");
        let mut rows = rows.chunks_exact(5 + CLASSES);
        let mut people = Vec::new();
        for stride in STRIDES {
            let columns = side / stride;
            for (i, row) in rows.by_ref().take(columns * columns).enumerate() {
                let score = row[4] * row[5];
                if score < threshold {
                    continue;
                }
                let s = stride as f32;
                let cx = ((i % columns) as f32 + row[0]) * s;
                let cy = ((i / columns) as f32 + row[1]) * s;
                let (w, h) = (row[2].exp() * s, row[3].exp() * s);
                let across = image.width as f32 * scale;
                let down = image.height as f32 * scale;
                let x0 = ((cx - w / 2.0) / across).clamp(0.0, 1.0);
                let y0 = ((cy - h / 2.0) / down).clamp(0.0, 1.0);
                let rect = Rect {
                    x: x0,
                    y: y0,
                    w: ((cx + w / 2.0) / across).clamp(0.0, 1.0) - x0,
                    h: ((cy + h / 2.0) / down).clamp(0.0, 1.0) - y0,
                };
                if rect.is_valid() {
                    people.push(Person { rect, score });
                }
            }
        }
        people.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut kept: Vec<Person> = Vec::new();
        for person in people {
            if kept.iter().all(|k| k.rect.iou(&person.rect) <= 0.5) {
                kept.push(person);
            }
        }
        Ok(kept)
    }
}
