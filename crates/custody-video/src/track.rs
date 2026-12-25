//! Detections of successive frames joined into tracks: what a person reviews and corrects.

use crate::detect::Face;
use crate::Rect;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// Seconds from the start.
    pub t: f32,
    #[serde(flatten)]
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: u32,
    /// A person switches off an area that is not a face, or that may be shown.
    pub on: bool,
    pub keys: Vec<Key>,
}

/// The areas to hide in one video.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Regions {
    pub tracks: Vec<Track>,
    /// Stretches of the sound to take out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sound: Vec<Span>,
}

/// From and to in seconds from the start of the video.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub from: f64,
    pub to: f64,
    /// A tone instead of silence, so that a listener knows something was taken out.
    #[serde(default)]
    pub beep: bool,
}

/// How long before the first and after the last key of a track its area stays hidden.
pub const PAD_SECONDS: f32 = 0.25;

impl Regions {
    pub fn check(&self) -> Result<(), &'static str> {
        if self.tracks.len() > 2000
            || self.tracks.iter().map(|t| t.keys.len()).sum::<usize>() > 200_000
        {
            return Err("too many areas");
        }
        if self.sound.len() > 2000 {
            return Err("too many stretches of sound");
        }
        if !self
            .sound
            .iter()
            .all(|s| s.from >= 0.0 && s.from < s.to && s.to <= crate::ffmpeg::MAX_SECONDS)
        {
            return Err("a stretch of sound must end after it starts");
        }
        for track in &self.tracks {
            if track.keys.is_empty()
                || !track
                    .keys
                    .iter()
                    .all(|k| k.rect.is_valid() && k.t.is_finite() && k.t >= 0.0)
            {
                return Err("an area is empty or outside the frame");
            }
            if !track.keys.windows(2).all(|w| w[0].t < w[1].t) {
                return Err("the times of a track must increase");
            }
        }
        Ok(())
    }

    /// The areas hidden at time `t`, moving in a straight line between keys.
    pub fn at(&self, t: f32) -> impl Iterator<Item = Rect> + '_ {
        self.tracks
            .iter()
            .filter(|track| track.on)
            .filter_map(move |track| {
                let (first, last) = (track.keys.first()?, track.keys.last()?);
                if t < first.t - PAD_SECONDS || t > last.t + PAD_SECONDS {
                    return None;
                }
                let next = track.keys.partition_point(|k| k.t <= t);
                if next == 0 {
                    return Some(first.rect);
                }
                let Some(b) = track.keys.get(next) else {
                    return Some(last.rect);
                };
                let a = &track.keys[next - 1];
                let f = (t - a.t) / (b.t - a.t);
                let mix = |p: f32, q: f32| p + (q - p) * f;
                Some(Rect {
                    x: mix(a.rect.x, b.rect.x),
                    y: mix(a.rect.y, b.rect.y),
                    w: mix(a.rect.w, b.rect.w),
                    h: mix(a.rect.h, b.rect.h),
                })
            })
    }
}

/// A track not seen for this long is over.
const LOST_AFTER: f32 = 1.0;

#[derive(Default)]
pub struct Tracker {
    tracks: Vec<Track>,
}

impl Tracker {
    /// Frames must come in order of time.
    pub fn push(&mut self, t: f32, faces: &[Face]) {
        let mut pairs = Vec::new();
        for (i, track) in self.tracks.iter().enumerate() {
            let Some(last) = track.keys.last().filter(|k| t - k.t <= LOST_AFTER) else {
                continue;
            };
            for (j, face) in faces.iter().enumerate() {
                let overlap = last.rect.grown(0.25).iou(&face.rect.grown(0.25));
                if overlap > 0.2 {
                    pairs.push((overlap, i, j));
                }
            }
        }
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut used_tracks = vec![false; self.tracks.len()];
        let mut used_faces = vec![false; faces.len()];
        for (_, i, j) in pairs {
            if !used_tracks[i] && !used_faces[j] {
                (used_tracks[i], used_faces[j]) = (true, true);
                self.tracks[i].keys.push(Key {
                    t,
                    rect: faces[j].rect,
                });
            }
        }
        for (face, used) in faces.iter().zip(used_faces) {
            if !used {
                let id = self.tracks.len() as u32 + 1;
                self.tracks.push(Track {
                    id,
                    on: true,
                    keys: vec![Key { t, rect: face.rect }],
                });
            }
        }
    }

    pub fn finish(self) -> Regions {
        Regions {
            tracks: self.tracks,
            sound: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x: f32) -> Face {
        Face {
            rect: Rect {
                x,
                y: 0.4,
                w: 0.1,
                h: 0.2,
            },
            score: 0.9,
        }
    }

    #[test]
    fn a_moving_face_stays_one_track_and_a_missed_frame_stays_hidden() {
        let mut tracker = Tracker::default();
        tracker.push(0.0, &[face(0.10), face(0.70)]);
        tracker.push(0.1, &[face(0.71), face(0.12)]);
        tracker.push(0.2, &[]);
        tracker.push(0.3, &[face(0.16)]);
        tracker.push(3.0, &[face(0.16)]);
        let regions = tracker.finish();
        assert_eq!(
            regions
                .tracks
                .iter()
                .map(|t| t.keys.len())
                .collect::<Vec<_>>(),
            [3, 2, 1]
        );
        assert_eq!(regions.check(), Ok(()));
        let between: Vec<Rect> = regions.at(0.2).collect();
        assert!((between[0].x - 0.14).abs() < 1e-5, "{between:?}");
        assert_eq!(regions.at(1.5).count(), 0);
    }

    #[test]
    fn a_track_switched_off_hides_nothing() {
        let mut tracker = Tracker::default();
        tracker.push(0.0, &[face(0.1)]);
        let mut regions = tracker.finish();
        regions.tracks[0].on = false;
        assert_eq!(regions.at(0.0).count(), 0);
    }
}
