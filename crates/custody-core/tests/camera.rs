//! A recording signed second by second: what the verifier accepts, and what it must not.

use custody_core::bundle::*;
use custody_core::camera::{sha256_hex, Link, Pieces};
use custody_core::content::{digest, ContentDigest, CHUNK_SIZE};
use custody_core::entry::{Capture, Entry, Event, FileRecord};
use custody_core::merkle::{leaf_hash, Tree};
use custody_core::note::NoteSigner;
use std::collections::BTreeMap;

fn camera() -> NoteSigner {
    NoteSigner::new("camera.example/unit7", [3; 32]).unwrap()
}

fn log_key() -> NoteSigner {
    NoteSigner::new("log.example/custody", [1; 32]).unwrap()
}

/// The footage of one second; every second differs, in length too.
fn second(n: u32) -> Vec<u8> {
    vec![n as u8; 900 + n as usize]
}

fn record(by: &NoteSigner, recording: &str, seconds: u32, close: bool) -> Vec<String> {
    let mut prev = None;
    (0..seconds + u32::from(close))
        .map(|seq| {
            let last = seq == seconds;
            let footage = if last { Vec::new() } else { second(seq) };
            let note = Link {
                recording: recording.into(),
                seq,
                time_ms: 1_000 * u64::from(seq),
                size: footage.len() as u64,
                sha256: sha256_hex(&footage),
                prev: prev.clone(),
                last,
            }
            .sign(by);
            prev = Some(sha256_hex(note.as_bytes()));
            note
        })
        .collect()
}

fn footage(seconds: std::ops::Range<u32>) -> Vec<u8> {
    seconds.flat_map(second).collect()
}

/// A sound export of a recording: what a service that keeps the rules hands out.
fn export(links: &[String], file: &[u8], closed: bool) -> Bundle {
    let d = digest(file, CHUNK_SIZE).unwrap();
    let events = [
        Event::Received {
            file: FileRecord {
                name: "stop.ts".into(),
                media_type: "video/mp2t".into(),
                size: d.size,
                chunk_size: CHUNK_SIZE,
                root: hex::encode(d.root),
            },
            capture: Some(Capture {
                camera: camera().verifier().encode(),
                head: sha256_hex(links.last().unwrap().as_bytes()),
                seconds: links.len() as u32 - u32::from(closed),
                closed,
                tpm: None,
            }),
        },
        Event::Exported {
            export_id: "x1".into(),
            recipient: "court".into(),
        },
    ];
    let mut tree = Tree::new();
    let mut prev = None;
    let lines: Vec<String> = events
        .into_iter()
        .enumerate()
        .map(|(n, event)| {
            let data = Entry {
                v: 1,
                seq: n as u64,
                time: "2026-12-25T00:00:00Z".into(),
                actor: "olga".into(),
                case: "c1".into(),
                item: Some("video1".into()),
                n: n as u64,
                prev: prev.clone(),
                event,
            }
            .encode();
            let leaf = leaf_hash(data.as_bytes());
            prev = Some(hex::encode(leaf));
            tree.push(leaf);
            data
        })
        .collect();
    let size = tree.len();
    Bundle {
        format: FORMAT.into(),
        scope: Scope::Export {
            export_id: "x1".into(),
        },
        log_key: log_key().verifier().encode(),
        checkpoint: log_key().checkpoint(size, &tree.root()),
        entries: lines
            .into_iter()
            .enumerate()
            .map(|(i, data)| BundleEntry {
                index: i as u64,
                data,
                proof: encode_proof(&tree.inclusion_proof(i as u64, size).unwrap()),
            })
            .collect(),
        items: vec![BundleItem {
            item: "video1".into(),
            path: Some("content/video1".into()),
            links: links.to_vec(),
        }],
        consistency: vec![],
    }
}

fn check(bundle: &Bundle, file: &[u8], cameras: &[String]) -> Report {
    let contents: BTreeMap<String, ContentDigest> =
        BTreeMap::from([("video1".to_string(), digest(file, CHUNK_SIZE).unwrap())]);
    let pieces: BTreeMap<String, Vec<String>> = piece_sizes(bundle)
        .into_iter()
        .map(|(item, sizes)| {
            let mut pieces = Pieces::new(&sizes);
            // In parts that do not line up with the seconds, as a file is read.
            file.chunks(700).for_each(|part| pieces.update(part));
            (item, pieces.finish())
        })
        .collect();
    let key = log_key().verifier().encode();
    verify(
        bundle,
        &contents,
        &Options {
            pinned_key: Some(&key),
            cameras,
            pieces: Some(&pieces),
            ..Default::default()
        },
    )
}

fn ours() -> Vec<String> {
    vec![camera().verifier().encode()]
}

fn failed(bundle: &Bundle, file: &[u8]) -> Vec<&'static str> {
    check(bundle, file, &ours()).failed().into_iter().collect()
}

#[test]
fn a_recording_passes_and_says_how_much_is_proven() {
    let links = record(&camera(), "r1", 6, true);
    let report = check(
        &export(&links, &footage(0..6), true),
        &footage(0..6),
        &ours(),
    );
    assert!(report.ok(), "{:?}", report.findings);
    assert!(report
        .findings
        .iter()
        .any(|f| f.check == "recording.footage"));
    assert!(!report
        .findings
        .iter()
        .any(|f| f.check == "recording.closed"));
}

#[test]
fn a_recording_cut_off_still_proves_what_it_holds() {
    let links = record(&camera(), "r1", 4, false);
    let report = check(
        &export(&links, &footage(0..4), false),
        &footage(0..4),
        &ours(),
    );
    assert!(report.ok(), "{:?}", report.findings);
    let note = report
        .findings
        .iter()
        .find(|f| f.check == "recording.closed");
    assert!(note.unwrap().detail.contains("4 seconds are proven"));
}

#[test]
fn a_dropped_or_moved_second_is_seen() {
    let links = record(&camera(), "r1", 6, true);
    // Even a service that writes the shortened chain into its own log is caught: the camera's
    // links no longer follow one another.
    let mut dropped = links.clone();
    dropped.remove(2);
    let file: Vec<u8> = [footage(0..2), footage(3..6)].concat();
    assert_eq!(
        failed(&export(&dropped, &file, true), &file),
        ["recording.chain"]
    );

    let mut moved = links.clone();
    moved.swap(2, 3);
    let file: Vec<u8> = [footage(0..2), second(3), second(2), footage(4..6)].concat();
    assert_eq!(
        failed(&export(&moved, &file, true), &file),
        ["recording.chain"]
    );
}

#[test]
fn other_footage_under_the_same_links_is_seen() {
    let links = record(&camera(), "r1", 6, true);
    let mut file = footage(0..6);
    // One byte of the fourth second.
    let at = footage(0..3).len() + 10;
    file[at] ^= 1;
    assert_eq!(
        failed(&export(&links, &file, true), &file),
        ["recording.footage"]
    );
    let longer = [footage(0..6), vec![9; 40]].concat();
    assert_eq!(
        failed(&export(&links, &longer, true), &longer),
        ["recording.footage"]
    );
}

#[test]
fn links_of_another_recording_cannot_be_spliced_in() {
    let mut links = record(&camera(), "r1", 6, true);
    let other = record(&camera(), "r2", 6, true);
    links[3] = other[3].clone();
    let file = footage(0..6);
    assert_eq!(
        failed(&export(&links, &file, true), &file),
        ["recording.chain"]
    );
}

#[test]
fn an_unknown_camera_is_not_believed() {
    let stranger = NoteSigner::new("camera.example/unit7", [4; 32]).unwrap();
    // Footage signed by another key and passed off as the known camera's: the chain fails.
    let forged = record(&stranger, "r1", 3, true);
    let file = footage(0..3);
    assert_eq!(
        failed(&export(&forged, &file, true), &file),
        ["recording.chain"]
    );
    // A sound recording by a camera the reader does not name.
    let links = record(&camera(), "r1", 3, true);
    let report = check(
        &export(&links, &file, true),
        &file,
        &[stranger.verifier().encode()],
    );
    assert_eq!(
        report.failed().into_iter().collect::<Vec<_>>(),
        ["recording.camera"]
    );
}

#[test]
fn what_was_heard_elsewhere_must_be_in_the_bundle() {
    let links = record(&camera(), "r1", 5, true);
    let check_heard = |bundle: &Bundle, file: &[u8], heard: &[String]| {
        let contents: BTreeMap<String, ContentDigest> =
            BTreeMap::from([("video1".to_string(), digest(file, CHUNK_SIZE).unwrap())]);
        let key = log_key().verifier().encode();
        let options = Options {
            pinned_key: Some(&key),
            heard,
            ..Default::default()
        };
        verify(bundle, &contents, &options)
    };
    let found = |report: &Report, status| {
        report
            .findings
            .iter()
            .any(|f| f.check == "recording.heard" && f.status == status)
    };
    let whole = export(&links, &footage(0..5), true);
    let report = check_heard(&whole, &footage(0..5), &links[5..]);
    assert!(found(&report, Status::Pass) && !found(&report, Status::Fail));
    assert!(found(
        &check_heard(&whole, &footage(0..5), &[]),
        Status::Note
    ));

    // The service kept three seconds and logged those: by itself this is a recording that the
    // camera did not finish.
    let cut = export(&links[..3], &footage(0..3), false);
    let alone = check_heard(&cut, &footage(0..3), &[]);
    assert!(!found(&alone, Status::Fail));
    let caught = check_heard(&cut, &footage(0..3), &links[3..4]);
    assert!(found(&caught, Status::Fail), "{:?}", caught.findings);
    // A link of the part it kept is no complaint.
    assert!(found(
        &check_heard(&cut, &footage(0..3), &links[2..3]),
        Status::Pass
    ));

    let other = record(&camera(), "r2", 2, false);
    assert!(found(
        &check_heard(&whole, &footage(0..5), &other[1..]),
        Status::Fail
    ));
    let stranger = NoteSigner::new("camera.example/unit7", [4; 32]).unwrap();
    let forged = record(&stranger, "r1", 9, false);
    assert!(found(
        &check_heard(&whole, &footage(0..5), &forged[8..]),
        Status::Fail
    ));
}
