//! Needs ffmpeg and ffprobe on the path. The footage is generated here.

use custody_video::ffmpeg::{preview, probe, samples, thumbnail, Audio, Frames, Limits};
use custody_video::redact::{peaks, render, BEEP_HZ};
use custody_video::track::{Key, Kind, Regions, Span, Track};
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
            person: false,
            kind: Kind::Face,
        }],
        sound: Vec::new(),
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

/// Two seconds of noise on two channels beside the picture: any sample that leaks through shows.
fn noisy_footage(path: &Path) {
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=10:duration=2")
        .args(["-f", "lavfi", "-i"])
        .arg("anoisesrc=r=44100:a=0.5:d=2:seed=7,aformat=channel_layouts=stereo")
        .args(["-c:a", "aac", "-pix_fmt", "yuv420p", "-y"])
        .arg(path)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
}

fn all_samples(path: &Path) -> (Audio, Vec<i16>) {
    let audio = probe(path).unwrap().audio.expect("a sound track");
    let mut all = Vec::new();
    samples(path, audio, Limits::default(), |piece| {
        all.extend_from_slice(piece);
        Ok(())
    })
    .unwrap();
    (audio, all)
}

#[test]
fn every_sample_of_a_taken_out_stretch_is_replaced_and_no_other() {
    let dir = work("sound");
    let (source, target) = (dir.join("in.mp4"), dir.join("out.mp4"));
    noisy_footage(&source);
    let regions = Regions {
        tracks: Vec::new(),
        sound: vec![
            Span {
                from: 0.5,
                to: 1.0,
                beep: false,
            },
            Span {
                from: 1.2,
                to: 1.5,
                beep: true,
            },
        ],
    };
    render(&source, &target, &regions, Limits::default()).unwrap();
    let (audio, before) = all_samples(&source);
    let (after_audio, after) = all_samples(&target);
    assert_eq!(
        (audio, after_audio),
        (
            Audio {
                rate: 44100,
                channels: 2
            },
            audio
        )
    );
    assert_eq!(after.len(), before.len());
    assert!(
        !dir.join("out.pcm").exists(),
        "the samples in between are not left behind"
    );
    let (mut kept, mut silent, mut beeped) = (0, 0, 0);
    for (i, (&was, &is)) in before.iter().zip(&after).enumerate() {
        let n = i / 2;
        if (22_050..44_100).contains(&n) {
            assert_eq!(is, 0, "sample {n} is inside the silenced stretch");
            silent += 1;
        } else if (52_920..66_150).contains(&n) {
            let turn = n as f64 / 44100.0 * BEEP_HZ * std::f64::consts::TAU;
            let tone = (turn.sin() * 0.2 * f64::from(i16::MAX)).round() as i16;
            assert_eq!(is, tone, "sample {n} is inside the beeped stretch");
            beeped += 1;
        } else {
            assert_eq!(is, was, "sample {n} is outside both stretches");
            kept += 1;
        }
    }
    assert_eq!((silent, beeped), (2 * 22_050, 2 * 13_230));
    assert!(kept > 2 * 50_000 && before.iter().any(|&s| s.unsigned_abs() > 1000));
    let (seconds, loud) = peaks(&target, 20, Limits::default()).unwrap();
    assert!((seconds - 2.0).abs() < 0.1, "{seconds}");
    assert!(
        loud[6] == 0.0 && loud[8] == 0.0 && loud[2] > 0.1,
        "{loud:?}"
    );
}

#[test]
fn sound_that_cannot_be_edited_is_never_copied_past_a_requested_cut() {
    let dir = work("unusable");
    let (source, target) = (dir.join("in.mov"), dir.join("out.mp4"));
    // A sample rate no player offers, so the program does not take the track on.
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=10:duration=1")
        .args(["-f", "lavfi", "-i", "sine=sample_rate=384000:duration=1"])
        .args(["-c:a", "pcm_s16le", "-pix_fmt", "yuv420p", "-y"])
        .arg(&source)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
    let info = probe(&source).unwrap();
    assert!(info.has_sound && info.audio.is_none());
    let regions = Regions {
        tracks: Vec::new(),
        sound: vec![Span {
            from: 0.2,
            to: 0.8,
            beep: false,
        }],
    };
    let refused = render(&source, &target, &regions, Limits::default()).unwrap_err();
    assert!(
        refused.to_string().contains("cannot be edited"),
        "{refused}"
    );
    assert!(!target.exists());
}

#[test]
fn mp3_sound_is_read() {
    let dir = work("mp3");
    let source = dir.join("in.mkv");
    let status = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=10:duration=1")
        .args(["-f", "lavfi", "-i", "sine=duration=1", "-c:a", "libmp3lame"])
        .args(["-pix_fmt", "yuv420p", "-y"])
        .arg(&source)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
    let audio = probe(&source)
        .unwrap()
        .audio
        .expect("the sound can be edited");
    let mut heard = 0;
    samples(&source, audio, Limits::default(), |piece| {
        heard += piece.len();
        Ok(())
    })
    .unwrap();
    assert!(heard > 30_000, "{heard}");
}
