//! What is found of screens and number plates in still images, as JSON lines, for the
//! measurement in `bench/things`. Reads image paths from standard input.

use custody_video::detect::Image;
use custody_video::person::{PersonDetector, SCREENS, VEHICLES};
use custody_video::plate::PlateDetector;
use custody_video::text::TextDetector;
use custody_video::Rect;
use std::io::BufRead;
use std::time::Instant;

fn row(r: Rect, score: f32) -> serde_json::Value {
    serde_json::json!([r.x, r.y, r.w, r.h, score])
}

fn main() -> anyhow::Result<()> {
    let mut yolox = PersonDetector::shipped()?;
    yolox.square = false;
    let plates = PlateDetector::new(0.05)?;
    let writing = TextDetector::new(0.3)?;
    let whole = Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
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
        let started = Instant::now();
        let found = yolox.detect_kinds(image, &[(SCREENS, 0.02), (VEHICLES, 0.2)])?;
        line["yolox_ms"] = (started.elapsed().as_secs_f64() * 1000.0).into();
        line["screens"] = found[0].iter().map(|f| row(f.rect, f.score)).collect();
        line["vehicles"] = found[1].iter().map(|f| row(f.rect, f.score)).collect();

        for side in [640, 960] {
            let started = Instant::now();
            line[format!("plates_{side}")] = plates
                .detect_in(image, whole, side)?
                .iter()
                .map(|p| row(p.rect, p.score))
                .collect();
            line[format!("plates_{side}_ms")] = (started.elapsed().as_secs_f64() * 1000.0).into();
        }
        // The same two networks on each vehicle, enlarged.
        for side in [640, 960] {
            let (mut near, mut words) = (Vec::new(), Vec::new());
            let (mut near_ms, mut words_ms) = (0.0, 0.0);
            for vehicle in found[1].iter().take(20) {
                let started = Instant::now();
                near.extend(plates.detect_in(image, vehicle.rect, side)?);
                near_ms += started.elapsed().as_secs_f64() * 1000.0;
                let started = Instant::now();
                for word in writing.detect_in(image, vehicle.rect, side)? {
                    words.push((vehicle.score, word));
                }
                words_ms += started.elapsed().as_secs_f64() * 1000.0;
            }
            line[format!("near_{side}")] = near.iter().map(|p| row(p.rect, p.score)).collect();
            line[format!("near_{side}_ms")] = near_ms.into();
            line[format!("words_{side}")] = words
                .iter()
                .map(|(v, w)| {
                    let r = w.rect;
                    serde_json::json!([r.x, r.y, r.w, r.h, w.score, v])
                })
                .collect();
            line[format!("words_{side}_ms")] = words_ms.into();
        }
        println!("{line}");
    }
    Ok(())
}
