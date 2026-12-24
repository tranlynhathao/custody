//! Needs ffmpeg and ffprobe on the path. The footage is generated here.

use custody_video::ffmpeg::{preview, probe, thumbnail, Frames, Limits};
use custody_video::redact::render;
use custody_video::track::{Key, Regions, Track};
use custody_video::Rect;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn work(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("custody-video-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A checkerboard of 4-pixel squares: detail far finer than anything a mosaic may keep.
fn footage(path: &Path) {
    let board = "nullsrc=size=320x240:rate=10:duration=2,geq=lum='if(mod(floor(X/4)+floor(Y/4),2),235,16)':cb=128:cr=128";
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i", board])
        .args([
            "-metadata",
            "location=+51.5-000.1/",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(path)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
}

/// Variance of the brightness in a square of the first frame.
fn detail(path: &Path, left: usize, top: usize) -> f64 {
    let mut frames = Frames::open(path, 320, 240, 10.0, Limits::default()).unwrap();
    let mut frame = Vec::new();
    assert!(frames.next_into(&mut frame).unwrap());
    let pixels = (top..top + 60).flat_map(|y| (left..left + 60).map(move |x| (y, x)));
    let values: Vec<f64> = pixels
        .map(|(y, x)| f64::from(frame[(y * 320 + x) * 3 + 1]))
        .collect();
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64
}

#[test]
fn a_hidden_copy_loses_the_detail_and_the_metadata() {
    let dir = work("redact");
    let (source, target) = (dir.join("in.mp4"), dir.join("out.mp4"));
    footage(&source);
    let rect = Rect {
        x: 0.35,
        y: 0.3,
        w: 0.3,
        h: 0.4,
    };
    let regions = Regions {
        tracks: vec![Track {
            id: 1,
            on: true,
            keys: vec![Key { t: 0.0, rect }, Key { t: 2.0, rect }],
        }],
    };
    render(&source, &target, &regions, Limits::default()).unwrap();
    let info = probe(&target).unwrap();
    assert_eq!((info.width, info.height), (320, 240));
    let (hidden, before) = (detail(&target, 130, 90), detail(&source, 130, 90));
    assert!(
        hidden < before / 20.0,
        "inside the area: {hidden} of {before}"
    );
    let (outside, before) = (detail(&target, 10, 10), detail(&source, 10, 10));
    assert!(
        outside > before * 0.8,
        "outside the area: {outside} of {before}"
    );
    let tags = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format_tags", "-of", "json"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(!String::from_utf8_lossy(&tags.stdout).contains("location"));
    preview(&target, &dir.join("p.mp4"), Limits::default()).unwrap();
    thumbnail(&target, &dir.join("t.jpg"), Limits::default()).unwrap();
    assert!(dir.join("t.jpg").metadata().unwrap().len() > 500);
}

#[test]
fn a_playlist_that_points_at_other_files_is_refused() {
    let dir = work("playlist");
    footage(&dir.join("secret.ts"));
    let list = dir.join("in.mp4");
    std::fs::write(
        &list,
        format!(
            "#EXTM3U\n#EXTINF:2,\nfile://{}\n#EXT-X-ENDLIST\n",
            dir.join("secret.ts").display()
        ),
    )
    .unwrap();
    assert!(probe(&list).is_err());
    std::fs::write(
        &list,
        format!(
            "ffconcat version 1.0\nfile {}\n",
            dir.join("secret.ts").display()
        ),
    )
    .unwrap();
    assert!(probe(&list).is_err());
}

#[test]
fn a_run_that_takes_too_long_is_killed() {
    let dir = work("limits");
    let source = dir.join("in.mp4");
    footage(&source);
    let limits = Limits {
        wall: Duration::from_millis(1),
        ..Limits::default()
    };
    assert!(preview(&source, &dir.join("out.mp4"), limits).is_err());
}
