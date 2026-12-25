//! The detector finds the faces of the computer-generated people in the demo footage. The
//! renderer wrote down where each person's eyes are, so this is measured and not judged by eye:
//! a face counts when the point between the eyes would be pixelated. Needs ffmpeg.

use custody_video::detect::{Detector, Image, THRESHOLD};
use custody_video::ffmpeg::{Frames, Limits};
use custody_video::redact::MARGIN;
use std::collections::BTreeMap;
use std::path::Path;

/// Frames looked at per second, out of the 15 in the file.
const SAMPLED: f64 = 2.0;

#[derive(serde::Deserialize)]
struct Moment {
    /// Who, to the point between the eyes across and down the picture, and its distance.
    faces: BTreeMap<String, [f32; 3]>,
}

#[test]
fn the_near_faces_in_the_demo_footage_are_found() {
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo/footage");
    let truth: Vec<Moment> =
        serde_json::from_slice(&std::fs::read(demo.join("faces.json")).unwrap()).unwrap();
    let detector = Detector::new(THRESHOLD, true).unwrap();
    let (width, height) = (854, 480);
    let mut frames = Frames::open(
        &demo.join("park.mp4"),
        width,
        height,
        SAMPLED,
        Limits::default(),
    )
    .unwrap();

    // Per person: frames in which a box covers the eyes, and frames looked at.
    let mut found: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    let mut frame = Vec::new();
    let mut n = 0;
    while frames.next_into(&mut frame).unwrap() {
        let faces = detector
            .detect(Image {
                data: &frame,
                width: width as usize,
                height: height as usize,
            })
            .unwrap();
        let at = (f64::from(n) / SAMPLED * 15.0).round() as usize;
        let Some(moment) = truth.get(at) else { break };
        for (who, &[x, y, _]) in &moment.faces {
            if !(0.02..0.98).contains(&x) {
                continue;
            }
            let count = found.entry(who).or_default();
            count.1 += 1;
            count.0 += u32::from(faces.iter().any(|f| {
                let r = f.rect.grown(MARGIN);
                (r.x..r.x + r.w).contains(&x) && (r.y..r.y + r.h).contains(&y)
            }));
        }
        n += 1;
    }
    frames.finish().unwrap();

    for (who, (hit, of)) in &found {
        println!("{who}: {hit} of {of} frames");
    }
    assert_eq!(found.len(), 4, "every person is in view at some point");
    for (who, (hit, of)) in &found {
        // The person crossing far behind is small and seen from the side: reported, not promised.
        if !who.starts_with("crossing") {
            assert!(hit * 10 >= of * 9, "{who}: found in {hit} of {of} frames");
        }
    }
}
