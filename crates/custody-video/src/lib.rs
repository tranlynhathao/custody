//! Everything that touches the pixels of evidence.

pub mod detect;
pub mod ffmpeg;
pub mod jail;
mod net;
pub mod person;
pub mod plate;
pub mod redact;
pub mod speech;
pub mod text;
pub mod track;

use serde::{Deserialize, Serialize};

/// A rectangle in fractions of the frame, so that it holds at any resolution.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn iou(&self, o: &Rect) -> f32 {
        let w = (self.x + self.w).min(o.x + o.w) - self.x.max(o.x);
        let h = (self.y + self.h).min(o.y + o.h) - self.y.max(o.y);
        let both = w.max(0.0) * h.max(0.0);
        let either = self.w * self.h + o.w * o.h - both;
        if either > 0.0 {
            both / either
        } else {
            0.0
        }
    }

    /// Larger by `margin` of its size on every side, cut to the frame.
    pub fn grown(&self, margin: f32) -> Rect {
        let x = (self.x - self.w * margin).max(0.0);
        let y = (self.y - self.h * margin).max(0.0);
        let right = (self.x + self.w * (1.0 + margin)).min(1.0);
        let bottom = (self.y + self.h * (1.0 + margin)).min(1.0);
        Rect {
            x,
            y,
            w: (right - x).max(0.0),
            h: (bottom - y).max(0.0),
        }
    }

    pub fn is_valid(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| (0.0..=1.0).contains(v))
            && self.w > 0.0
            && self.h > 0.0
    }
}
