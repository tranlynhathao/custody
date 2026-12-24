//! Faces in still images, as JSON lines, for the measurement in `bench/faces`.
//! Reads image paths from standard input.

use custody_video::detect::{Detector, Image};
use std::io::BufRead;

fn main() -> anyhow::Result<()> {
    let detectors = [
        ("whole", Detector::new(0.3, false)?),
        ("tiled", Detector::new(0.3, true)?),
    ];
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
        for (name, detector) in &detectors {
            let started = std::time::Instant::now();
            let faces = detector.detect(image)?;
            line[*name] = faces
                .iter()
                .map(|f| serde_json::json!([f.rect.x, f.rect.y, f.rect.w, f.rect.h, f.score]))
                .collect();
            line[format!("{name}_ms")] = (started.elapsed().as_secs_f64() * 1000.0).into();
        }
        println!("{line}");
    }
    Ok(())
}
