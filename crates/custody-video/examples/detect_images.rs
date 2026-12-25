//! What the detectors see in still images, as JSON lines, for the measurement in `bench/faces`.
//! Reads image paths from standard input. Arguments: `NAME:SIDE:PATH` for each person model,
//! named `s`, `tiny` and `nano`.

use custody_video::detect::{Detector, Face, Image};
use custody_video::person::{self, Person, PersonDetector};
use custody_video::Rect;
use std::io::BufRead;
use std::time::Instant;

fn row(r: Rect, score: f32) -> serde_json::Value {
    serde_json::json!([r.x, r.y, r.w, r.h, score])
}

fn faces_of(found: &[Face]) -> serde_json::Value {
    found.iter().map(|f| row(f.rect, f.score)).collect()
}

/// Runs one variant and notes what it found and how long it took.
fn timed(
    line: &mut serde_json::Value,
    name: &str,
    run: impl FnOnce() -> anyhow::Result<serde_json::Value>,
) -> anyhow::Result<()> {
    let started = Instant::now();
    line[name] = run()?;
    line[format!("{name}_ms")] = (started.elapsed().as_secs_f64() * 1000.0).into();
    Ok(())
}

fn main() -> anyhow::Result<()> {
    let mut faces = Detector::new(0.1, true)?;
    let mut models = std::collections::HashMap::new();
    for arg in std::env::args().skip(1) {
        let mut parts = arg.splitn(3, ':');
        let (Some(name), Some(side), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            anyhow::bail!("expected NAME:SIDE:PATH, got {arg}");
        };
        let model = std::fs::read(path)?;
        models.insert(
            name.to_string(),
            PersonDetector::new(&model, side.parse()?, 0.1)?,
        );
    }
    for path in std::io::stdin().lock().lines() {
        let path = path?;
        let picture = image::open(&path)?.to_rgb8();
        let (width, height) = picture.dimensions();
        let mut data = picture.into_raw();
        data.chunks_exact_mut(3).for_each(|p| p.swap(0, 2));
        let image = Image {
            data: &data,
            width: width as usize,
            height: height as usize,
        };
        let mut line = serde_json::json!({ "path": path, "width": width, "height": height });

        for (suffix, square, side) in [
            ("sq640", true, 640),
            ("640", false, 640),
            ("960", false, 960),
        ] {
            faces.square = square;
            faces.side = side;
            timed(&mut line, &format!("full_{suffix}"), || {
                Ok(faces_of(&faces.full(image)?))
            })?;
            if side == 640 {
                timed(&mut line, &format!("quarters_{suffix}"), || {
                    Ok(faces_of(&faces.quarters(image)?))
                })?;
            }
        }

        let mut boxes: std::collections::HashMap<&str, Vec<Person>> = Default::default();
        for (name, model, square, side) in [
            ("s_sq640", "s", true, 640),
            ("s_640", "s", false, 640),
            ("s_512", "s", false, 512),
            ("s_416", "s", false, 416),
            ("tiny_640", "tiny", false, 640),
            ("nano_640", "nano", false, 640),
        ] {
            let detector = models.get_mut(model).expect("all three models are given");
            detector.square = square;
            detector.side = side;
            let started = Instant::now();
            let found = detector.detect(image)?;
            line[format!("{name}_ms")] = (started.elapsed().as_secs_f64() * 1000.0).into();
            line[name] = found.iter().map(|p| row(p.rect, p.score)).collect();
            boxes.insert(name, found);
        }

        // The closer looks: at the upper half of each person, or only around the head.
        for (name, people, side, around_head) in [
            ("closer_sq640_640", "s_sq640", 640, false),
            ("closer_640_640", "s_640", 640, false),
            ("closer_640_320", "s_640", 320, false),
            ("head_640_320", "s_640", 320, true),
            ("closer_512_320", "s_512", 320, false),
            ("closer_tiny_320", "tiny_640", 320, false),
        ] {
            faces.closer_side = side;
            timed(&mut line, name, || {
                let mut found = Vec::new();
                for p in boxes[people]
                    .iter()
                    .filter(|p| p.score >= person::LOOK_CLOSER)
                    .take(30)
                {
                    let part = if around_head {
                        person::head(p.rect, image.width, image.height).grown(0.75)
                    } else {
                        Rect {
                            h: p.rect.h * 0.5,
                            ..p.rect
                        }
                    };
                    if part.is_valid() {
                        found.extend(faces.detect_in(image, part)?);
                    }
                }
                Ok(faces_of(&found))
            })?;
        }
        println!("{line}");
    }
    Ok(())
}
