//! What the detectors see in still images, as JSON lines, for the measurement in `bench/faces`.
//! Reads image paths from standard input. Arguments: `NAME:SIDE:PATH` for each person model.

use custody_video::detect::{Detector, Image};
use custody_video::person::PersonDetector;
use custody_video::Rect;
use std::io::BufRead;

fn main() -> anyhow::Result<()> {
    let faces = Detector::new(0.1, true)?;
    let mut people = Vec::new();
    for arg in std::env::args().skip(1) {
        let mut parts = arg.splitn(3, ':');
        let (Some(name), Some(side), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            anyhow::bail!("expected NAME:SIDE:PATH, got {arg}");
        };
        let model = std::fs::read(path)?;
        people.push((
            name.to_string(),
            PersonDetector::new(&model, side.parse()?, 0.1)?,
        ));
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
        let row = |r: Rect, score: f32| serde_json::json!([r.x, r.y, r.w, r.h, score]);
        let started = std::time::Instant::now();
        line["faces"] = faces
            .detect(image)?
            .iter()
            .map(|f| row(f.rect, f.score))
            .collect();
        line["faces_ms"] = (started.elapsed().as_secs_f64() * 1000.0).into();
        for (name, detector) in &people {
            let started = std::time::Instant::now();
            let found = detector.detect(image)?;
            line[name.as_str()] = found.iter().map(|p| row(p.rect, p.score)).collect();
            line[format!("{name}_ms")] = (started.elapsed().as_secs_f64() * 1000.0).into();
            // A second, closer look for a face where the head of each person should be.
            let mut closer = Vec::new();
            for person in found.iter().filter(|p| p.score >= 0.3).take(30) {
                let part = Rect {
                    h: person.rect.h * 0.5,
                    ..person.rect
                };
                closer.extend(faces.detect_in(image, part)?);
            }
            line[format!("{name}_closer")] = closer.iter().map(|f| row(f.rect, f.score)).collect();
        }
        println!("{line}");
    }
    Ok(())
}
