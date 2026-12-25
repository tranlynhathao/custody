//! What is found of screens and number plates in still images, as JSON lines, for the
//! measurement in `bench/things`. Reads image paths from standard input.

use custody_video::detect::Image;
use custody_video::person::{PersonDetector, SCREENS, VEHICLES};
use custody_video::plate::PlateDetector;
use custody_video::text::TextDetector;
use custody_video::Rect;
use std::io::BufRead;

fn row(r: Rect, score: f32) -> serde_json::Value {
    serde_json::json!([r.x, r.y, r.w, r.h, score])
}

fn main() -> anyhow::Result<()> {
    let yolox = PersonDetector::shipped()?;
    // Low scores, so that the report can choose from which one each find counts.
    let plates = PlateDetector::new(0.05)?;
    let writing = TextDetector::new(0.3)?;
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
        let found = yolox.detect_kinds(image, &[(SCREENS, 0.02), (VEHICLES, 0.2)])?;
        // As the service does it: the two searches on each of the surest twenty vehicles.
        let (mut near, mut words) = (Vec::new(), Vec::new());
        for vehicle in found[1].iter().take(20) {
            near.extend(plates.detect_in(image, vehicle.rect, 640)?);
            words.extend(writing.detect_in(image, vehicle.rect, 640)?);
        }
        let line = serde_json::json!({
            "path": path,
            "width": width,
            "height": height,
            "screens": found[0].iter().map(|f| row(f.rect, f.score)).collect::<Vec<_>>(),
            "vehicles": found[1].len(),
            "plates": near.iter().map(|p| row(p.rect, p.score)).collect::<Vec<_>>(),
            "writing": words.iter().map(|w| row(w.rect, w.score)).collect::<Vec<_>>(),
        });
        println!("{line}");
    }
    Ok(())
}
