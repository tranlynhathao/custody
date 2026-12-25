//! What the service would hide in the demo footage, against what the renderer says is there. It
//! wrote down where each computer-generated person's eyes are in every frame, so this is measured
//! and not judged by eye: a person counts as hidden when the point between the eyes would be
//! pixelated. Needs ffmpeg.

use custody_video::detect::{Detector, THRESHOLD};
use custody_video::ffmpeg::Limits;
use custody_video::person::PersonDetector;
use custody_video::redact::{find_faces, Also, Search, MARGIN};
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

/// The same footage seen by a camera that will not keep still, and where everyone's eyes are in
/// it: a window of the picture that swings by up to 36 pixels across and 28 down.
fn shaken(video: &Path, truth: &[Moment]) -> (std::path::PathBuf, Vec<Moment>) {
    const W: f32 = 854.0;
    const H: f32 = 480.0;
    const CUT: f32 = 80.0;
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("shaken.mp4");
    let window = "crop=iw-80:ih-80:40+36*sin(2*PI*t*1.3):40+28*sin(2*PI*t*1.9)";
    let made = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-y", "-i"])
        .arg(video)
        .args(["-vf", window, "-c:v", "libx264", "-crf", "18", "-an"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(made.success());
    let moved = truth
        .iter()
        .enumerate()
        .map(|(n, moment)| {
            let turn = n as f64 / FPS * std::f64::consts::TAU;
            let left = 40.0 + 36.0 * (turn * 1.3).sin() as f32;
            let top = 40.0 + 28.0 * (turn * 1.9).sin() as f32;
            let faces = moment.faces.iter().map(|(who, &[x, y, far])| {
                let across = (x * W - left) / (W - CUT);
                let down = (y * H - top) / (H - CUT);
                (who.clone(), [across, down, far])
            });
            Moment {
                faces: faces.collect(),
            }
        })
        .collect();
    (out, moved)
}

#[test]
fn the_people_in_the_demo_footage_are_hidden() {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo/footage");
    let truth: Vec<Moment> =
        serde_json::from_slice(&std::fs::read(demo.join("faces.json")).unwrap()).unwrap();
    let faces = Detector::new(THRESHOLD, true).unwrap();
    let people = PersonDetector::shipped().unwrap();
    let video = demo.join("park.mp4");
    let (shaking, shaken_truth) = shaken(&video, &truth);
    let now = Search::default();
    // As it was before: every frame searched, one after another.
    let before = Search {
        threads: 1,
        every: 1,
    };

    let mut report = format!("{} cores\n", now.threads);
    let mut results = BTreeMap::new();
    for (name, video, truth, people, search) in [
        ("faces only", &video, &truth, None, now),
        (
            "every frame, one core",
            &video,
            &truth,
            Some(&people),
            before,
        ),
        ("faces and heads", &video, &truth, Some(&people), now),
        ("camera shaken", &shaking, &shaken_truth, Some(&people), now),
    ] {
        let started = Instant::now();
        let regions = find_faces(
            video,
            &faces,
            people,
            &Also::default(),
            search,
            Limits::default(),
        )
        .unwrap();
        assert_eq!(regions.check(), Ok(()));
        let seconds = started.elapsed().as_secs_f64();
        let (hidden, share) = score(truth, &regions);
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
    let after = &results["faces and heads"];
    assert_eq!(after.len(), 4, "every person is in view at some point");
    for (who, &(hit, of)) in after {
        // Searching fewer frames must not show anyone who was hidden when every frame was.
        let every = results["every frame, one core"][who];
        assert!(
            hit >= every.0,
            "{who}: {hit} of {of}, every frame {}",
            every.0
        );
        assert!(
            hit >= results["faces only"][who].0,
            "{who}: heads hide less"
        );
    }
    for (who, &(hit, of)) in results["faces and heads"]
        .iter()
        .chain(&results["camera shaken"])
    {
        // The person crossing far behind is small and seen from the side: reported only.
        if !who.starts_with("crossing") {
            assert!(hit * 10 >= of * 9, "{who}: hidden in {hit} of {of} frames");
        }
    }
}
