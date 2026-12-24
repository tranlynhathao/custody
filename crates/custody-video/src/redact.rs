//! Detection over a whole video, and the hidden copy made from the reviewed areas.

use crate::detect::{Detector, Image};
use crate::ffmpeg::{probe, Encoder, Frames, Limits};
use crate::track::{Regions, Tracker};
use crate::Rect;
use anyhow::Result;
use std::path::Path;

/// Frames per second that are searched; the areas move in straight lines in between.
pub const DETECT_FPS: f64 = 10.0;
/// Added around each area before it is hidden.
pub const MARGIN: f32 = 0.15;
/// Blocks across the shorter side of an area: too few to recognise a face.
const BLOCKS: usize = 5;

/// The longer side is at most `max`, and both sides are even.
fn fit(width: u32, height: u32, max: u32) -> (u32, u32) {
    let scale = (f64::from(max) / f64::from(width.max(height))).min(1.0);
    let even = |v: u32| ((f64::from(v) * scale) as u32 & !1).max(2);
    (even(width), even(height))
}

pub fn find_faces(source: &Path, detector: &Detector, limits: Limits) -> Result<Regions> {
    let info = probe(source)?;
    let fps = info.fps.min(DETECT_FPS);
    let (width, height) = fit(info.width, info.height, 1280);
    let mut frames = Frames::open(source, width, height, fps, limits)?;
    let mut tracker = Tracker::default();
    let mut frame = Vec::new();
    let mut n = 0u32;
    while frames.next_into(&mut frame)? {
        let image = Image {
            data: &frame,
            width: width as usize,
            height: height as usize,
        };
        tracker.push((f64::from(n) / fps) as f32, &detector.detect(image)?);
        n += 1;
    }
    frames.finish()?;
    Ok(tracker.finish())
}

/// Replaces the area with a few blocks of its average colour.
pub fn pixelate(frame: &mut [u8], width: usize, height: usize, area: Rect) {
    let left = (area.x * width as f32).floor() as usize;
    let top = (area.y * height as f32).floor() as usize;
    let right = (((area.x + area.w) * width as f32).ceil() as usize).min(width);
    let bottom = (((area.y + area.h) * height as f32).ceil() as usize).min(height);
    if left >= right || top >= bottom {
        return;
    }
    let block = ((right - left).min(bottom - top) / BLOCKS).max(8);
    for y0 in (top..bottom).step_by(block) {
        for x0 in (left..right).step_by(block) {
            let (x1, y1) = ((x0 + block).min(right), (y0 + block).min(bottom));
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    for c in 0..3 {
                        sum[c] += u64::from(frame[(y * width + x) * 3 + c]);
                    }
                }
            }
            let count = ((x1 - x0) * (y1 - y0)) as u64;
            let mean = sum.map(|s| (s / count) as u8);
            for y in y0..y1 {
                for x in x0..x1 {
                    frame[(y * width + x) * 3..][..3].copy_from_slice(&mean);
                }
            }
        }
    }
}

/// Writes a copy of `source` with every switched-on area hidden.
pub fn render(source: &Path, target: &Path, regions: &Regions, limits: Limits) -> Result<()> {
    let info = probe(source)?;
    let (width, height) = fit(info.width, info.height, u32::MAX);
    let mut frames = Frames::open(source, width, height, info.fps, limits)?;
    let mut encoder = Encoder::open(target, source, width, height, info.fps, limits)?;
    let mut frame = Vec::new();
    let mut n = 0u64;
    while frames.next_into(&mut frame)? {
        for area in regions.at((n as f64 / info.fps) as f32) {
            pixelate(
                &mut frame,
                width as usize,
                height as usize,
                area.grown(MARGIN),
            );
        }
        encoder.write(&frame)?;
        n += 1;
    }
    frames.finish()?;
    encoder.finish()
}
