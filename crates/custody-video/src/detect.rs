//! YuNet (2023, MIT licence, from the OpenCV model zoo), run with tract: no native runtime.

use crate::net::{whole, Net};
use crate::Rect;
use anyhow::{ensure, Result};
use tract_onnx::prelude::*;

const SIDE: usize = 640;
const MODEL: &[u8] = include_bytes!("../model/face_detection_yunet_2023mar.onnx");
const STRIDES: [usize; 3] = [8, 16, 32];

/// The score the service asks for. Low on purpose: a person removes a wrong area with one click,
/// while a missed face is a disclosed identity. The measurement is in `bench/faces`.
pub const THRESHOLD: f32 = 0.3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Face {
    pub rect: Rect,
    pub score: f32,
}

/// A BGR image, rows from the top.
#[derive(Clone, Copy)]
pub struct Image<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
}

/// A part of an image, in pixels.
#[derive(Clone, Copy)]
pub(crate) struct Crop<'a> {
    image: Image<'a>,
    left: usize,
    top: usize,
    pub width: usize,
    pub height: usize,
}

impl<'a> Image<'a> {
    pub(crate) fn crop(self, part: Rect) -> Crop<'a> {
        let left = ((part.x * self.width as f32) as usize).min(self.width - 2);
        let top = ((part.y * self.height as f32) as usize).min(self.height - 2);
        Crop {
            image: self,
            left,
            top,
            width: ((part.w * self.width as f32) as usize).clamp(2, self.width - left),
            height: ((part.h * self.height as f32) as usize).clamp(2, self.height - top),
        }
    }
}

impl Crop<'_> {
    /// The input of a network, channel after channel: the crop scaled into the top left corner of
    /// `wide` by `tall`, `around` elsewhere, and each value passed through `value`.
    pub(crate) fn scaled(
        &self,
        scale: f32,
        wide: usize,
        tall: usize,
        around: f32,
        value: impl Fn(f32, usize) -> f32,
    ) -> Vec<f32> {
        let inner_w = ((self.width as f32 * scale) as usize).min(wide);
        let inner_h = ((self.height as f32 * scale) as usize).min(tall);
        let mut input = vec![around; 3 * wide * tall];
        for y in 0..inner_h {
            // Bilinear sampling at pixel centres.
            let fy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, self.height as f32 - 1.0);
            let (y0, wy) = (fy as usize, fy.fract());
            let y1 = (y0 + 1).min(self.height - 1);
            for x in 0..inner_w {
                let fx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, self.width as f32 - 1.0);
                let (x0, wx) = (fx as usize, fx.fract());
                let x1 = (x0 + 1).min(self.width - 1);
                let at = |x: usize, y: usize, c: usize| {
                    f32::from(
                        self.image.data
                            [((self.top + y) * self.image.width + self.left + x) * 3 + c],
                    )
                };
                for c in 0..3 {
                    let upper = at(x0, y0, c) * (1.0 - wx) + at(x1, y0, c) * wx;
                    let lower = at(x0, y1, c) * (1.0 - wx) + at(x1, y1, c) * wx;
                    input[c * wide * tall + y * wide + x] =
                        value(upper * (1.0 - wy) + lower * wy, c);
                }
            }
        }
        input
    }

    /// A box in pixels of the crop (left, top, right, bottom) as fractions of the whole image,
    /// if any of it is inside.
    pub(crate) fn place(&self, [x0, y0, x1, y1]: [f32; 4], image: Image) -> Option<Rect> {
        let across = |v: f32| ((self.left as f32 + v) / image.width as f32).clamp(0.0, 1.0);
        let down = |v: f32| ((self.top as f32 + v) / image.height as f32).clamp(0.0, 1.0);
        let rect = Rect {
            x: across(x0),
            y: down(y0),
            w: across(x1) - across(x0),
            h: down(y1) - down(y0),
        };
        rect.is_valid().then_some(rect)
    }
}

pub struct Detector {
    net: Net,
    pub threshold: f32,
    /// Also look at four overlapping quarters, to find small faces; five times the work.
    pub tiled: bool,
    /// The longer side of the input for the whole picture and each quarter, and for a closer
    /// look.
    pub side: usize,
    pub closer_side: usize,
    /// Pad the input to a square instead of only as far as the picture needs.
    pub square: bool,
}

impl Detector {
    pub fn new(threshold: f32, tiled: bool) -> Result<Self> {
        Ok(Self {
            net: Net::new(MODEL.to_vec(), SIDE, SIDE)?,
            threshold,
            tiled,
            side: SIDE,
            closer_side: SIDE,
            square: true,
        })
    }

    pub fn detect(&self, image: Image) -> Result<Vec<Face>> {
        ensure!(
            image.data.len() == image.width * image.height * 3
                && image.width > 1
                && image.height > 1,
            "bad image"
        );
        let mut faces = self.full(image)?;
        if self.tiled {
            faces.extend(self.quarters(image)?);
        }
        Ok(suppress(faces, 0.3))
    }

    /// What one look at the whole picture finds, before overlaps are removed.
    pub fn full(&self, image: Image) -> Result<Vec<Face>> {
        self.region(image, (0, 0, image.width, image.height), self.side, 1.0)
    }

    /// The same for four overlapping parts of three fifths of each side.
    pub fn quarters(&self, image: Image) -> Result<Vec<Face>> {
        let (w, h) = (image.width * 3 / 5, image.height * 3 / 5);
        let mut faces = Vec::new();
        for (x, y) in [
            (0, 0),
            (image.width - w, 0),
            (0, image.height - h),
            (image.width - w, image.height - h),
        ] {
            faces.extend(self.region(image, (x, y, w, h), self.side, 1.0)?);
        }
        Ok(faces)
    }

    /// Looks again at one part of the image, enlarged up to four times.
    pub fn detect_in(&self, image: Image, part: Rect) -> Result<Vec<Face>> {
        let left = ((part.x * image.width as f32) as usize).min(image.width - 2);
        let top = ((part.y * image.height as f32) as usize).min(image.height - 2);
        let width = ((part.w * image.width as f32) as usize).clamp(2, image.width - left);
        let height = ((part.h * image.height as f32) as usize).clamp(2, image.height - top);
        let faces = self.region(image, (left, top, width, height), self.closer_side, 4.0)?;
        Ok(suppress(faces, 0.3))
    }

    /// Scales a region into the input of the network and maps what it finds back.
    fn region(
        &self,
        image: Image,
        (left, top, width, height): (usize, usize, usize, usize),
        side: usize,
        enlarge: f32,
    ) -> Result<Vec<Face>> {
        let scale = (side as f32 / width.max(height) as f32).min(enlarge);
        let (inner_w, inner_h) = (
            (width as f32 * scale) as usize,
            (height as f32 * scale) as usize,
        );
        // A closer look keeps the square: its parts have every shape, and each shape is planned.
        let (across, down) = if self.square || enlarge > 1.0 {
            (side, side)
        } else {
            (whole(inner_w), whole(inner_h))
        };
        let plan = self.net.plan(across, down)?;
        let mut input = vec![0f32; 3 * across * down];
        for y in 0..inner_h {
            // Bilinear sampling at pixel centres.
            let fy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, height as f32 - 1.0);
            let (y0, wy) = (fy as usize, fy.fract());
            let y1 = (y0 + 1).min(height - 1);
            for x in 0..inner_w {
                let fx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, width as f32 - 1.0);
                let (x0, wx) = (fx as usize, fx.fract());
                let x1 = (x0 + 1).min(width - 1);
                let at = |x: usize, y: usize, c: usize| {
                    f32::from(image.data[((top + y) * image.width + left + x) * 3 + c])
                };
                for c in 0..3 {
                    let upper = at(x0, y0, c) * (1.0 - wx) + at(x1, y0, c) * wx;
                    let lower = at(x0, y1, c) * (1.0 - wx) + at(x1, y1, c) * wx;
                    input[c * across * down + y * across + x] = upper * (1.0 - wy) + lower * wy;
                }
            }
        }
        let tensor = Tensor::from_shape(&[1, 3, down, across], &input)?;
        let outputs = plan.run(tvec!(tensor.into()))?;
        let names: Vec<String> = plan
            .model()
            .output_outlets()?
            .iter()
            .map(|o| {
                plan.model()
                    .outlet_label(*o)
                    .map_or_else(|| plan.model().node(o.node).name.clone(), str::to_string)
            })
            .collect();
        let output = |name: &str| -> Result<&[f32]> {
            let i = names
                .iter()
                .position(|n| n.starts_with(name))
                .ok_or_else(|| anyhow::anyhow!("no output {name} in {names:?}"))?;
            outputs[i].as_slice::<f32>()
        };
        let mut faces = Vec::new();
        for stride in STRIDES {
            let cls = output(&format!("cls_{stride}"))?;
            let obj = output(&format!("obj_{stride}"))?;
            let boxes = output(&format!("bbox_{stride}"))?;
            let columns = across / stride;
            for (i, (&c, &o)) in cls.iter().zip(obj).enumerate() {
                let score = (c.clamp(0.0, 1.0) * o.clamp(0.0, 1.0)).sqrt();
                if score < self.threshold {
                    continue;
                }
                let b = &boxes[i * 4..i * 4 + 4];
                let s = stride as f32;
                let (cx, cy) = (
                    ((i % columns) as f32 + b[0]) * s,
                    ((i / columns) as f32 + b[1]) * s,
                );
                let (w, h) = (b[2].exp() * s, b[3].exp() * s);
                // Back to pixels of the whole image, then to fractions of it.
                let x0 = (left as f32 + (cx - w / 2.0) / scale) / image.width as f32;
                let y0 = (top as f32 + (cy - h / 2.0) / scale) / image.height as f32;
                let x1 = (left as f32 + (cx + w / 2.0) / scale) / image.width as f32;
                let y1 = (top as f32 + (cy + h / 2.0) / scale) / image.height as f32;
                let (x0, y0) = (x0.clamp(0.0, 1.0), y0.clamp(0.0, 1.0));
                let rect = Rect {
                    x: x0,
                    y: y0,
                    w: x1.clamp(0.0, 1.0) - x0,
                    h: y1.clamp(0.0, 1.0) - y0,
                };
                if rect.is_valid() {
                    faces.push(Face { rect, score });
                }
            }
        }
        Ok(faces)
    }
}

/// Non-maximum suppression: of boxes that overlap, keep the surest.
fn suppress(mut faces: Vec<Face>, overlap: f32) -> Vec<Face> {
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Face> = Vec::new();
    for face in faces {
        if kept.iter().all(|k| k.rect.iou(&face.rect) <= overlap) {
            kept.push(face);
        }
    }
    kept
}
