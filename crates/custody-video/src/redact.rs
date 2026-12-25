//! Detection over a whole video, and the hidden copy made from the reviewed areas.

use crate::detect::{Detector, Image};
use crate::ffmpeg::{probe, samples, Audio, Encoder, Frames, Limits, Sound};
use crate::person::{self, PersonDetector};
use crate::plate::PlateDetector;
use crate::text::TextDetector;
use crate::track::{around, join, Body, Kind, Regions, Seen, Span};
use crate::Rect;
use anyhow::{ensure, Result};
use std::io::Write;
use std::path::Path;

/// Frames per second that are searched; the areas move in straight lines in between.
pub const DETECT_FPS: f64 = 10.0;
/// How a video is searched. The detectors see the same thing whatever these say; they decide on
/// how many cores, and how often a picture that hardly changes is searched again.
#[derive(Clone, Copy, Debug)]
pub struct Search {
    /// Pictures searched side by side.
    pub threads: usize,
    /// A picture is searched at least every so many, however still; in between only when it
    /// differs from the last one searched. What is found moves in straight lines in between.
    pub every: u32,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(8)),
            every: 3,
        }
    }
}

/// The small grey copy by which two frames are compared, and how much of it must have changed
/// for the camera, or much of what it sees, to have moved.
const COPY: (usize, usize) = (64, 36);
const LEVELS: u8 = 12;
const MOVED: f32 = 0.15;

fn small(frame: &[u8], width: usize, height: usize) -> Vec<u8> {
    let (across, down) = COPY;
    let mut copy = Vec::with_capacity(across * down);
    for row in 0..down {
        let y = (row * height + height / 2) / down;
        for column in 0..across {
            let x = (column * width + width / 2) / across;
            // The mean of a few pixels around the point, so that grain does not count as motion.
            let mut sum = 0u32;
            for dy in 0..4 {
                for dx in 0..4 {
                    let at = ((y + dy).min(height - 1) * width + (x + dx).min(width - 1)) * 3;
                    sum += u32::from(frame[at + 1]);
                }
            }
            copy.push((sum / 16) as u8);
        }
    }
    copy
}

fn moved(a: &[u8], b: &[u8]) -> bool {
    let changed = a.iter().zip(b).filter(|(a, b)| a.abs_diff(**b) > LEVELS);
    changed.count() as f32 > MOVED * a.len() as f32
}

/// The score from which a screen is hidden, and from which a vehicle is searched for its plate.
/// Both from the measurement in `bench/things`.
const SCREEN: f32 = 0.02;
const VEHICLE: f32 = 0.2;
const PLATE: f32 = 0.5;
const WRITING: f32 = 0.7;
/// The longer side, in pixels, to which a vehicle is scaled for each of the two searches.
const PLATE_SIDE: usize = 640;
const WRITING_SIDE: usize = 640;
/// No more vehicles than this are searched in one picture, the surest first.
const VEHICLES_SEARCHED: usize = 20;

/// Finds number plates on a vehicle: one detector trained on plates, and one that finds writing
/// of any kind, for the plates of countries the first has not seen.
pub struct Plates {
    plates: PlateDetector,
    writing: TextDetector,
}

impl Plates {
    pub fn shipped() -> Result<Self> {
        Ok(Self {
            plates: PlateDetector::new(PLATE)?,
            writing: TextDetector::new(WRITING)?,
        })
    }

    fn search(&self, image: Image, vehicle: Rect) -> Result<Vec<Rect>> {
        let plates = self.plates.detect_in(image, vehicle, PLATE_SIDE)?;
        let writing = self.writing.detect_in(image, vehicle, WRITING_SIDE)?;
        let both = plates.into_iter().map(|p| p.rect);
        Ok(both.chain(writing.into_iter().map(|w| w.rect)).collect())
    }
}

/// What is looked for besides faces. Both need the person detector, which finds these too.
#[derive(Default)]
pub struct Also {
    pub screens: bool,
    pub plates: Option<Plates>,
}

/// A picture darker than this on average is multiplied up, towards `LIT` and at most `MOST`
/// times, smoothed to take out the grain that this enlarges, and searched with lower scores.
/// Chosen by the measurement in `bench/conditions`.
const DARK: f32 = 60.0;
const LIT: f32 = 100.0;
const MOST: f32 = 8.0;
const DARK_FACE: f32 = 0.25;
const DARK_PERSON: f32 = 0.1;

/// By how much a dark picture is multiplied before it is searched; nothing for one that is not.
fn gain(data: &[u8]) -> Option<f32> {
    let sum: u64 = data.iter().map(|&v| u64::from(v)).sum();
    let mean = sum as f32 / data.len().max(1) as f32;
    (mean < DARK).then(|| MOST.min(LIT / mean.max(1.0)))
}

/// The picture multiplied up and then smoothed: each pixel the mean of itself and its eight
/// neighbours, those of the edge repeated outwards.
fn lit(data: &[u8], width: usize, height: usize, gain: f32) -> Vec<u8> {
    let bright: Vec<u8> = data
        .iter()
        .map(|&v| (f32::from(v) * gain + 0.5).min(255.0) as u8)
        .collect();
    // Summed along the rows, then down the columns.
    let row = width * 3;
    let mut across = vec![0u16; bright.len()];
    for (sums, line) in across.chunks_exact_mut(row).zip(bright.chunks_exact(row)) {
        for (i, sum) in sums.iter_mut().enumerate() {
            let left = if i >= 3 { i - 3 } else { i };
            let right = if i + 3 < row { i + 3 } else { i };
            *sum = u16::from(line[left]) + u16::from(line[i]) + u16::from(line[right]);
        }
    }
    let mut smooth = Vec::with_capacity(bright.len());
    for y in 0..height {
        let above = y.saturating_sub(1) * row;
        let below = (y + 1).min(height - 1) * row;
        for i in 0..row {
            let sum = across[above + i] + across[y * row + i] + across[below + i];
            smooth.push(((sum + 4) / 9) as u8);
        }
    }
    smooth
}

/// Added around each area before it is hidden.
pub const MARGIN: f32 = 0.15;
/// Blocks across the shorter side of an area: too few to recognise a face, and for a plate or a
/// screen fewer still, as letters are read from less.
fn blocks(kind: Kind) -> usize {
    match kind {
        Kind::Face => 5,
        Kind::Screen | Kind::Plate => 3,
    }
}

/// The longer side is at most `max`, and both sides are even.
fn fit(width: u32, height: u32, max: u32) -> (u32, u32) {
    let scale = (f64::from(max) / f64::from(width.max(height))).min(1.0);
    let even = |v: u32| ((f64::from(v) * scale) as u32 & !1).max(2);
    (even(width), even(height))
}

/// What one frame shows. With a person detector, the face detector also looks again, closer, at
/// the upper part of each person.
fn look(
    detector: &Detector,
    people: Option<&PersonDetector>,
    also: &Also,
    image: Image,
) -> Result<Seen> {
    let lightened = gain(image.data).map(|g| lit(image.data, image.width, image.height, g));
    let (image, face_score, person_score) = match &lightened {
        Some(data) => (
            Image { data, ..image },
            detector.threshold.min(DARK_FACE),
            people.map(|p| p.threshold.min(DARK_PERSON)),
        ),
        None => (image, detector.threshold, people.map(|p| p.threshold)),
    };
    let mut faces = detector.detect_from(image, face_score)?;
    let mut bodies = Vec::new();
    let mut screens = Vec::new();
    let mut plates = Vec::new();
    if let Some(people) = people {
        // One look finds people, screens and vehicles alike.
        let kinds = [
            (person::PEOPLE, person_score.unwrap_or(people.threshold)),
            (person::SCREENS, SCREEN),
            (person::VEHICLES, VEHICLE),
        ];
        let mut lists = people.detect_kinds(image, &kinds)?.into_iter();
        let mut next = || lists.next().unwrap_or_default();
        let (found, shown, vehicles) = (next(), next(), next());
        if also.screens {
            screens = shown.iter().map(|s| s.rect).collect();
        }
        if let Some(finder) = &also.plates {
            for vehicle in vehicles.iter().take(VEHICLES_SEARCHED) {
                plates.extend(finder.search(image, vehicle.rect)?);
            }
        }
        for person in found
            .iter()
            .filter(|p| p.score >= person::LOOK_CLOSER)
            .take(30)
        {
            let upper = Rect {
                h: person.rect.h * 0.5,
                ..person.rect
            };
            faces.extend(detector.detect_in_from(image, upper, face_score)?);
        }
        bodies = found
            .iter()
            .map(|p| Body {
                rect: p.rect,
                head: person::head(p.rect, image.width, image.height),
            })
            .filter(|b| b.head.is_valid())
            .collect();
    }
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(Seen {
        t: 0.0,
        faces: merged(faces.into_iter().map(|f| f.rect)),
        people: bodies,
        screens,
        plates: merged(plates),
    })
}

/// One box for each thing that was found more than once: the box around all the finds, so that
/// nothing any of them would hide is left out.
fn merged(found: impl IntoIterator<Item = Rect>) -> Vec<Rect> {
    let mut kept: Vec<Rect> = Vec::new();
    for one in found {
        match kept.iter_mut().find(|k| k.iou(&one) > 0.3) {
            Some(k) => *k = around(*k, one),
            None => kept.push(one),
        }
    }
    kept
}

/// Searches a whole video for what to hide.
pub fn find_faces(
    source: &Path,
    detector: &Detector,
    people: Option<&PersonDetector>,
    also: &Also,
    search: Search,
    limits: Limits,
) -> Result<Regions> {
    ensure!(
        people.is_some() || (!also.screens && also.plates.is_none()),
        "screens and vehicles are found by the person detector"
    );
    let info = probe(source)?;
    let fps = info.fps.min(DETECT_FPS);
    let (width, height) = fit(info.width, info.height, 1280);
    let mut frames = Frames::open(source, width, height, fps, limits)?;
    let (width, height) = (width as usize, height as usize);
    let threads = search.threads.max(1);

    let mut seen = std::thread::scope(|scope| -> Result<Vec<Seen>> {
        // Short, so that only a few frames are ever held.
        let (send, receive) = std::sync::mpsc::sync_channel::<(u32, Vec<u8>)>(threads);
        let receive = std::sync::Arc::new(std::sync::Mutex::new(receive));
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                let receive = receive.clone();
                scope.spawn(move || -> Result<Vec<Seen>> {
                    let mut found = Vec::new();
                    loop {
                        let next = receive.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok((n, frame)) = next else {
                            return Ok(found);
                        };
                        let image = Image {
                            data: &frame,
                            width,
                            height,
                        };
                        let mut seen = look(detector, people, also, image)?;
                        seen.t = (f64::from(n) / fps) as f32;
                        found.push(seen);
                    }
                })
            })
            .collect();
        drop(receive);

        let mut frame = Vec::new();
        let mut searched: Option<(u32, Vec<u8>)> = None;
        // The newest frame that was passed over: the last one of the video is searched anyway.
        let mut passed: Option<(u32, Vec<u8>)> = None;
        let mut n = 0u32;
        while frames.next_into(&mut frame)? {
            let mut copy = small(&frame, width, height);
            // In the dark every difference is small: compared as it will be searched.
            if let Some(g) = gain(&copy) {
                copy.iter_mut()
                    .for_each(|v| *v = (f32::from(*v) * g).min(255.0) as u8);
            }
            let due = searched
                .as_ref()
                .is_none_or(|(at, then)| n - at >= search.every || moved(then, &copy));
            if due {
                searched = Some((n, copy));
                passed = None;
                // Workers that all failed have dropped their end; their error is reported below.
                if send.send((n, frame.clone())).is_err() {
                    break;
                }
            } else {
                passed = Some((n, frame.clone()));
            }
            n += 1;
        }
        if let Some(last) = passed {
            let _ = send.send(last);
        }
        drop(send);
        let mut seen = Vec::new();
        for worker in workers {
            seen.extend(worker.join().expect("a search does not panic")?);
        }
        Ok(seen)
    })?;
    frames.finish()?;
    seen.sort_by(|a, b| a.t.total_cmp(&b.t));
    Ok(join(&seen))
}

/// Replaces the area with a few blocks of its average colour.
pub fn pixelate(frame: &mut [u8], width: usize, height: usize, area: Rect, kind: Kind) {
    let left = (area.x * width as f32).floor() as usize;
    let top = (area.y * height as f32).floor() as usize;
    let right = (((area.x + area.w) * width as f32).ceil() as usize).min(width);
    let bottom = (((area.y + area.h) * height as f32).ceil() as usize).min(height);
    if left >= right || top >= bottom {
        return;
    }
    let block = ((right - left).min(bottom - top) / blocks(kind)).max(8);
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

/// The tone that stands in for a stretch of sound, and how loud it is.
pub const BEEP_HZ: f64 = 1000.0;
const BEEP_LEVEL: f64 = 0.2;

/// Replaces every sample inside a span. `first` is the number of the first frame of `piece`.
pub fn silence(piece: &mut [i16], first: u64, audio: Audio, spans: &[Span]) {
    let channels = usize::from(audio.channels);
    let rate = f64::from(audio.rate);
    let end = first + (piece.len() / channels) as u64;
    for span in spans {
        // Outwards to whole samples: a boundary never leaves a sliver to be heard.
        let from = ((span.from * rate).floor() as u64).max(first);
        let to = ((span.to * rate).ceil() as u64).min(end);
        for n in from..to {
            let value = if span.beep {
                let turn = n as f64 / rate * BEEP_HZ * std::f64::consts::TAU;
                (turn.sin() * BEEP_LEVEL * f64::from(i16::MAX)).round() as i16
            } else {
                0
            };
            let at = (n - first) as usize * channels;
            piece[at..at + channels].fill(value);
        }
    }
}

/// Writes a copy of `source` with every switched-on area hidden and every span of sound taken out.
pub fn render(source: &Path, target: &Path, regions: &Regions, limits: Limits) -> Result<()> {
    let info = probe(source)?;
    // Refused rather than copied: a stretch that was to be taken out must never get through.
    ensure!(
        regions.sound.is_empty() || info.audio.is_some() || !info.has_sound,
        "the sound track of this file cannot be edited, so no copy was made"
    );
    let (width, height) = fit(info.width, info.height, u32::MAX);
    let mut frames = Frames::open(source, width, height, info.fps, limits)?;
    // Named after the target, so it lies in the folder this run may write to.
    let taken_out = target.with_extension("pcm");
    let sound = match info.audio {
        Some(audio) if !regions.sound.is_empty() => {
            let mut file = std::io::BufWriter::new(std::fs::File::create(&taken_out)?);
            let mut at = 0;
            samples(source, audio, limits, |piece| {
                silence(piece, at, audio, &regions.sound);
                at += (piece.len() / usize::from(audio.channels)) as u64;
                for sample in piece.iter() {
                    file.write_all(&sample.to_le_bytes())?;
                }
                Ok(())
            })?;
            file.flush()?;
            Sound::Samples(&taken_out, audio)
        }
        _ => Sound::Of(source),
    };
    let mut encoder = Encoder::open(target, sound, width, height, info.fps, limits)?;
    let mut frame = Vec::new();
    let mut n = 0u64;
    while frames.next_into(&mut frame)? {
        for (kind, area) in regions.areas((n as f64 / info.fps) as f32) {
            let area = area.grown(MARGIN);
            pixelate(&mut frame, width as usize, height as usize, area, kind);
        }
        encoder.write(&frame)?;
        n += 1;
    }
    frames.finish()?;
    encoder.finish()?;
    if let Sound::Samples(path, _) = sound {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

/// The loudest sample of each of at most `buckets` equal stretches, from 0 to 1. Empty when there
/// is no sound. For the timeline on which a person picks what to take out.
pub fn peaks(source: &Path, buckets: usize, limits: Limits) -> Result<(f64, Vec<f32>)> {
    let info = probe(source)?;
    ensure!(
        info.audio.is_some() || !info.has_sound,
        "the sound track of this file cannot be edited"
    );
    let mut peaks = Vec::new();
    if info.audio.is_none() {
        return Ok((info.seconds, peaks));
    }
    let audio = Audio {
        rate: 8000,
        channels: 1,
    };
    let each = ((info.seconds * f64::from(audio.rate)) as usize)
        .div_ceil(buckets.max(1))
        .max(1);
    let (mut loudest, mut held, mut total) = (0u16, 0, 0u64);
    samples(source, audio, limits, |piece| {
        for &sample in piece.iter() {
            loudest = loudest.max(sample.unsigned_abs());
            held += 1;
            total += 1;
            if held == each {
                peaks.push(f32::from(loudest) / 32768.0);
                (loudest, held) = (0, 0);
            }
        }
        Ok(())
    })?;
    if held > 0 {
        peaks.push(f32::from(loudest) / 32768.0);
    }
    Ok((total as f64 / f64::from(audio.rate), peaks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_moving_camera_is_told_from_a_still_one() {
        let (width, height) = (640usize, 360usize);
        let picture = |shift: usize| -> Vec<u8> {
            (0..width * height * 3)
                .map(|i| {
                    let x = (i / 3) % width + shift;
                    if x / 40 % 2 == 0 {
                        40
                    } else {
                        200
                    }
                })
                .collect()
        };
        let still = small(&picture(0), width, height);
        assert!(!moved(&still, &small(&picture(0), width, height)));
        assert!(moved(&still, &small(&picture(40), width, height)));
    }
}
