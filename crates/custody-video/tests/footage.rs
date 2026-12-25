//! What the service would hide in the demo footage, against what the renderer says is there. It
//! wrote down where each computer-generated person's eyes are in every frame, so this is measured
//! and not judged by eye: a person counts as hidden when the point between the eyes would be
//! pixelated. Needs ffmpeg.

use custody_video::detect::{Detector, THRESHOLD};
use custody_video::ffmpeg::Limits;
use custody_video::person::PersonDetector;
use custody_video::redact::{find_faces, MARGIN};
use custody_video::track::Regions;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// Frames of the footage in a second; the truth has one record for each.
const FPS: f64 = 15.0;

#[derive(serde::Deserialize)]
struct Moment {
    /// Who, to the point between the eyes across and down the picture, and its distance.
    faces: BTreeMap<String, [f32; 3]>,
}

/// Per person, frames hidden and frames in view; and the average share of the picture hidden.
fn score(truth: &[Moment], regions: &Regions) -> (BTreeMap<String, (u32, u32)>, f64) {
    let mut hidden: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut covered = 0u64;
    const GRID: u32 = 100;
    for (n, moment) in truth.iter().enumerate() {
        let areas: Vec<_> = regions
            .at((n as f64 / FPS) as f32)
            .map(|r| r.grown(MARGIN))
            .collect();
        let inside = |x: f32, y: f32| {
            areas
                .iter()
                .any(|r| (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y))
        };
        for (who, &[x, y, _]) in &moment.faces {
            if !(0.02..0.98).contains(&x) {
                continue;
            }
            let count = hidden.entry(who.clone()).or_default();
            count.1 += 1;
            count.0 += u32::from(inside(x, y));
        }
        for i in 0..GRID * GRID {
            let at = |v: u32| (v as f32 + 0.5) / GRID as f32;
            covered += u64::from(inside(at(i % GRID), at(i / GRID)));
        }
    }
    let share = covered as f64 / (truth.len() as u64 * u64::from(GRID * GRID)) as f64;
    (hidden, share)
}

#[test]
fn the_people_in_the_demo_footage_are_hidden() {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo/footage");
    let truth: Vec<Moment> =
        serde_json::from_slice(&std::fs::read(demo.join("faces.json")).unwrap()).unwrap();
    let faces = Detector::new(THRESHOLD, true).unwrap();
    let people = PersonDetector::shipped().unwrap();
    let video = demo.join("park.mp4");

    let mut report = String::new();
    let mut results = BTreeMap::new();
    for (name, people) in [("faces only", None), ("faces and heads", Some(&people))] {
        let started = Instant::now();
        let regions = find_faces(&video, &faces, people, Limits::default()).unwrap();
        assert_eq!(regions.check(), Ok(()));
        let seconds = started.elapsed().as_secs_f64();
        let (hidden, share) = score(&truth, &regions);
        report += &format!(
            "{name}: {:.1} % of the picture hidden, {} areas, {seconds:.0} s for {} frames of video\n",
            100.0 * share,
            regions.tracks.len(),
            truth.len()
        );
        for (who, (hit, of)) in &hidden {
            report += &format!("  {who}: {hit} of {of} frames\n");
        }
        results.insert(name, hidden);
    }
    // Also kept in a file, so that a run that passes still shows its numbers.
    println!("{report}");
    std::fs::write(
        Path::new(env!("CARGO_TARGET_TMPDIR")).join("footage.txt"),
        &report,
    )
    .unwrap();
    let (before, after) = (&results["faces only"], &results["faces and heads"]);
    assert_eq!(after.len(), 4, "every person is in view at some point");
    for (who, &(hit, of)) in after {
        assert!(
            hit >= before[who].0,
            "{who}: heads hide less than faces alone"
        );
        // The person crossing far behind is small and seen from the side: reported, and required
        // only to be better hidden than by the face detector alone.
        match who.starts_with("crossing") {
            true => assert!(hit > before[who].0, "{who}: {hit} of {of} frames"),
            false => assert!(hit * 10 >= of * 9, "{who}: hidden in {hit} of {of} frames"),
        }
    }
}
