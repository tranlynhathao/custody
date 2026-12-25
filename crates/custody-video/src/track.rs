//! Detections of successive frames joined into tracks: what a person reviews and corrects.

use crate::Rect;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key {
    /// Seconds from the start.
    pub t: f32,
    #[serde(flatten)]
    pub rect: Rect,
}

/// What an area is there to hide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A face, a head, or whatever a person drew.
    #[default]
    Face,
    /// A television, computer or telephone screen.
    Screen,
    /// A number plate, or other writing on a vehicle.
    Plate,
}

impl Kind {
    fn is_face(&self) -> bool {
        *self == Kind::Face
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: u32,
    /// A person switches off an area that is not a face, or that may be shown.
    pub on: bool,
    pub keys: Vec<Key>,
    /// The head of a person who was found, kept hidden whether or not a face is seen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub person: bool,
    #[serde(default, skip_serializing_if = "Kind::is_face")]
    pub kind: Kind,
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
        self.areas(t).map(|(_, rect)| rect)
    }

    /// The same with what each area hides.
    pub fn areas(&self, t: f32) -> impl Iterator<Item = (Kind, Rect)> + '_ {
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
                    return Some((track.kind, first.rect));
                }
                let Some(b) = track.keys.get(next) else {
                    return Some((track.kind, last.rect));
                };
                let a = &track.keys[next - 1];
                let f = (t - a.t) / (b.t - a.t);
                let mix = |p: f32, q: f32| p + (q - p) * f;
                let rect = Rect {
                    x: mix(a.rect.x, b.rect.x),
                    y: mix(a.rect.y, b.rect.y),
                    w: mix(a.rect.w, b.rect.w),
                    h: mix(a.rect.h, b.rect.h),
                };
                Some((track.kind, rect))
            })
    }
}

/// A face not seen for this long is over, and so is a person, who is found more steadily and
/// whose longer absence is worth bridging.
const FACE_LOST_AFTER: f32 = 2.0;
const PERSON_LOST_AFTER: f32 = 2.0;

/// Boxes of successive frames joined into tracks by how much they overlap.
pub struct Tracker {
    tracks: Vec<Track>,
    lost_after: f32,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new(FACE_LOST_AFTER)
    }
}

impl Tracker {
    pub fn new(lost_after: f32) -> Self {
        Self {
            tracks: Vec::new(),
            lost_after,
        }
    }

    /// Frames must come in order of time. Returns the track each box went to.
    pub fn push(&mut self, t: f32, boxes: &[Rect]) -> Vec<usize> {
        let mut pairs = Vec::new();
        for (i, track) in self.tracks.iter().enumerate() {
            let Some(last) = track.keys.last().filter(|k| t - k.t <= self.lost_after) else {
                continue;
            };
            for (j, rect) in boxes.iter().enumerate() {
                let overlap = last.rect.grown(0.25).iou(&rect.grown(0.25));
                if overlap > 0.2 {
                    pairs.push((overlap, i, j));
                }
            }
        }
        pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut used_tracks = vec![false; self.tracks.len()];
        let mut went_to = vec![None; boxes.len()];
        for (_, i, j) in pairs {
            if !used_tracks[i] && went_to[j].is_none() {
                used_tracks[i] = true;
                went_to[j] = Some(i);
                self.tracks[i].keys.push(Key { t, rect: boxes[j] });
            }
        }
        boxes
            .iter()
            .zip(went_to)
            .map(|(&rect, to)| {
                to.unwrap_or_else(|| {
                    let id = self.tracks.len() as u32 + 1;
                    self.tracks.push(Track {
                        id,
                        on: true,
                        keys: vec![Key { t, rect }],
                        person: false,
                        kind: Kind::Face,
                    });
                    self.tracks.len() - 1
                })
            })
            .collect()
    }

    pub fn finish(self) -> Regions {
        Regions {
            tracks: self.tracks,
            sound: Vec::new(),
        }
    }
}

/// A person in one frame: their box, and where their head should be in it.
#[derive(Clone, Copy, Debug)]
pub struct Body {
    pub rect: Rect,
    pub head: Rect,
}

/// What was found in one frame.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    pub t: f32,
    pub faces: Vec<Rect>,
    pub people: Vec<Body>,
    pub screens: Vec<Rect>,
    pub plates: Vec<Rect>,
}

/// Is the middle of this face where the head of this person should be?
fn belongs(face: &Rect, body: &Rect) -> bool {
    let (x, y) = (face.x + face.w / 2.0, face.y + face.h / 2.0);
    (body.x..=body.x + body.w).contains(&x)
        && (body.y - 0.1 * body.h..=body.y + 0.45 * body.h).contains(&y)
}

/// The smallest box around both.
pub fn around(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        w: (a.x + a.w).max(b.x + b.w) - x,
        h: (a.y + a.h).max(b.y + b.h) - y,
    }
}

/// The areas to hide in a video, from everything seen in it. Faces are followed by themselves.
/// Every person also has their head hidden for as long as they are followed; where their face was
/// seen once, the place it had in their box is used for the frames before and after in which it is
/// not.
pub fn join(frames: &[Seen]) -> Regions {
    let mut faces = Tracker::new(FACE_LOST_AFTER);
    let mut people = Tracker::new(PERSON_LOST_AFTER);
    // For each person followed: in which frames, as which body, with which face.
    let mut sightings: Vec<Vec<(f32, Body, Option<Rect>)>> = Vec::new();
    for frame in frames {
        faces.push(frame.t, &frame.faces);
        let boxes: Vec<Rect> = frame.people.iter().map(|b| b.rect).collect();
        let went_to = people.push(frame.t, &boxes);

        // Each face to the one person whose head it is nearest.
        let mut owned: Vec<Option<(f32, Rect)>> = vec![None; frame.people.len()];
        for face in &frame.faces {
            let apart = |b: &Body| {
                (face.x + face.w / 2.0 - b.head.x - b.head.w / 2.0)
                    .hypot(face.y + face.h / 2.0 - b.head.y - b.head.h / 2.0)
            };
            let nearest = frame
                .people
                .iter()
                .enumerate()
                .filter(|(_, b)| belongs(face, &b.rect))
                .min_by(|a, b| apart(a.1).total_cmp(&apart(b.1)));
            if let Some((i, body)) = nearest {
                let far = apart(body);
                if owned[i].is_none_or(|(d, _)| far < d) {
                    owned[i] = Some((far, *face));
                }
            }
        }
        for ((body, track), face) in frame.people.iter().zip(went_to).zip(owned) {
            if track == sightings.len() {
                sightings.push(Vec::new());
            }
            sightings[track].push((frame.t, *body, face.map(|(_, f)| f)));
        }
    }

    let mut regions = faces.finish();
    for seen in sightings {
        // Where the face was in the box, whenever it was seen.
        let places: Vec<(f32, [f32; 4])> = seen
            .iter()
            .filter_map(|(t, body, face)| {
                let (f, b) = ((*face)?, body.rect);
                let place = [(f.x - b.x) / b.w, (f.y - b.y) / b.h, f.w / b.w, f.h / b.h];
                Some((*t, place))
            })
            .collect();
        let keys = seen
            .iter()
            .map(|&(t, body, face)| {
                let nearest = places
                    .iter()
                    .min_by(|a, b| (a.0 - t).abs().total_cmp(&(b.0 - t).abs()));
                let rect = match (face, nearest) {
                    (None, Some(&(_, [x, y, w, h]))) => {
                        let b = body.rect;
                        let left = (b.x + x * b.w).clamp(0.0, 1.0);
                        let top = (b.y + y * b.h).clamp(0.0, 1.0);
                        let placed = Rect {
                            x: left,
                            y: top,
                            w: (w * b.w).min(1.0 - left),
                            h: (h * b.h).min(1.0 - top),
                        };
                        around(body.head, placed)
                    }
                    _ => body.head,
                };
                Key { t, rect }
            })
            .collect();
        regions.tracks.push(Track {
            id: regions.tracks.len() as u32 + 1,
            on: true,
            keys,
            person: true,
            kind: Kind::Face,
        });
    }
    // Screens stand still, as people nearly do; a plate that is lost for a second is gone.
    for (kind, lost_after) in [
        (Kind::Screen, PERSON_LOST_AFTER),
        (Kind::Plate, FACE_LOST_AFTER),
    ] {
        let mut followed = Tracker::new(lost_after);
        for frame in frames {
            let boxes = match kind {
                Kind::Screen => &frame.screens,
                _ => &frame.plates,
            };
            followed.push(frame.t, boxes);
        }
        for track in followed.finish().tracks {
            regions.tracks.push(Track {
                id: regions.tracks.len() as u32 + 1,
                kind,
                ..track
            });
        }
    }
    regions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x: f32) -> Rect {
        Rect {
            x,
            y: 0.4,
            w: 0.1,
            h: 0.2,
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

    fn body(x: f32) -> Body {
        let rect = Rect {
            x,
            y: 0.2,
            w: 0.2,
            h: 0.7,
        };
        Body {
            rect,
            head: Rect {
                x: x + 0.05,
                y: 0.2,
                w: 0.1,
                h: 0.15,
            },
        }
    }

    #[test]
    fn a_face_seen_once_stays_hidden_before_and_after_while_the_person_is_there() {
        // A person walks across; for one frame the face shows, to the right of where a head
        // is looked for.
        let frames: Vec<Seen> = (0..30)
            .map(|n| {
                let x = 0.1 + 0.02 * n as f32;
                let face = Rect {
                    x: x + 0.13,
                    y: 0.25,
                    w: 0.06,
                    h: 0.1,
                };
                Seen {
                    t: n as f32 * 0.1,
                    faces: if n == 15 { vec![face] } else { vec![] },
                    people: vec![body(x)],
                    ..Seen::default()
                }
            })
            .collect();
        let regions = join(&frames);
        assert_eq!(regions.check(), Ok(()));
        for n in 0..30 {
            let x = 0.1 + 0.02 * n as f32;
            let (cx, cy) = (x + 0.16, 0.3);
            assert!(
                regions
                    .at(n as f32 * 0.1)
                    .any(|r| (r.x..=r.x + r.w).contains(&cx) && (r.y..=r.y + r.h).contains(&cy)),
                "frame {n}: the face is not hidden"
            );
        }
        assert_eq!(regions.tracks.iter().filter(|t| t.person).count(), 1);
    }

    #[test]
    fn screens_and_plates_are_followed_apart_and_can_be_switched_off() {
        let frames: Vec<Seen> = (0..3)
            .map(|n| Seen {
                t: n as f32 * 0.1,
                faces: vec![face(0.1)],
                screens: vec![face(0.4)],
                plates: vec![face(0.7)],
                ..Seen::default()
            })
            .collect();
        let mut regions = join(&frames);
        assert_eq!(regions.check(), Ok(()));
        let kinds: Vec<(u32, Kind)> = regions.tracks.iter().map(|t| (t.id, t.kind)).collect();
        assert_eq!(
            kinds,
            [(1, Kind::Face), (2, Kind::Screen), (3, Kind::Plate)]
        );
        let text = serde_json::to_string(&regions).unwrap();
        // A face is written as it always was, so what was saved before reads the same.
        assert_eq!(text.matches("\"kind\"").count(), 2, "{text}");
        assert_eq!(serde_json::from_str::<Regions>(&text).unwrap(), regions);
        regions.tracks[2].on = false;
        assert_eq!(regions.at(0.1).count(), 2);
    }

    #[test]
    fn a_person_without_any_face_still_has_the_head_hidden() {
        let frames = [Seen {
            t: 0.0,
            faces: vec![],
            people: vec![body(0.3)],
            ..Seen::default()
        }];
        let regions = join(&frames);
        assert_eq!(regions.at(0.0).collect::<Vec<_>>(), [body(0.3).head]);
    }
}
