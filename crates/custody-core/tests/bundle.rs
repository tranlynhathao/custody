//! A log with one item and one export, then every way of altering the bundle.

use custody_core::bundle::{
    encode_proof, verify, Bundle, BundleEntry, BundleItem, Options, Scope, FORMAT,
};
use custody_core::content::{digest, ContentDigest, CHUNK_SIZE};
use custody_core::entry::{Entry, Event, FileRecord};
use custody_core::merkle::{leaf_hash, Tree};
use custody_core::note::NoteSigner;
use std::collections::BTreeMap;

const FILE: &[u8] = b"frames";

fn signer() -> NoteSigner {
    NoteSigner::new("custody.example/log/test", [7; 32]).unwrap()
}

fn log(events: Vec<Event>) -> (Vec<String>, Tree) {
    let mut tree = Tree::new();
    let mut lines: Vec<String> = Vec::new();
    for (n, event) in events.into_iter().enumerate() {
        let entry = Entry {
            v: 1,
            seq: n as u64,
            time: "2026-01-01T00:00:00Z".into(),
            actor: "officer".into(),
            case: "c1".into(),
            item: Some("video1".into()),
            n: n as u64,
            prev: tree.leaf(tree.len().wrapping_sub(1)).map(hex::encode),
            event,
        };
        lines.push(entry.encode());
        tree.push(leaf_hash(lines[n].as_bytes()));
    }
    (lines, tree)
}

fn events() -> Vec<Event> {
    let d = digest(FILE, CHUNK_SIZE).unwrap();
    let file = FileRecord {
        name: "a.mp4".into(),
        media_type: "video/mp4".into(),
        size: d.size,
        chunk_size: CHUNK_SIZE,
        root: hex::encode(d.root),
    };
    vec![
        Event::Received {
            file,
            capture: None,
        },
        Event::Viewed {
            what: "content".into(),
        },
        Event::Exported {
            export_id: "x1".into(),
            recipient: "court".into(),
        },
    ]
}

fn bundle() -> Bundle {
    let (lines, tree) = log(events());
    let size = tree.len();
    Bundle {
        format: FORMAT.into(),
        scope: Scope::Export {
            export_id: "x1".into(),
        },
        log_key: signer().verifier().encode(),
        checkpoint: signer().checkpoint(size, &tree.root()),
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
            links: vec![],
        }],
        consistency: vec![],
    }
}

fn files(data: &[u8]) -> BTreeMap<String, ContentDigest> {
    BTreeMap::from([("video1".to_string(), digest(data, CHUNK_SIZE).unwrap())])
}

fn failed(
    b: &Bundle,
    f: &BTreeMap<String, ContentDigest>,
    seen: Option<&str>,
) -> Vec<&'static str> {
    let key = signer().verifier().encode();
    verify(
        b,
        f,
        &Options {
            pinned_key: Some(&key),
            seen_checkpoint: seen,
            ..Default::default()
        },
    )
    .failed()
    .into_iter()
    .collect()
}

#[test]
fn a_sound_bundle_passes() {
    assert_eq!(failed(&bundle(), &files(FILE), None), Vec::<&str>::new());
}

#[test]
fn swapped_or_missing_file() {
    assert_eq!(
        failed(&bundle(), &files(b"Frames"), None),
        ["content.match"]
    );
    assert_eq!(failed(&bundle(), &BTreeMap::new(), None), ["content.match"]);
}

#[test]
fn edited_entry() {
    let mut b = bundle();
    b.entries[1].data = b.entries[1].data.replace("officer", "nobody!");
    assert!(failed(&b, &files(FILE), None).contains(&"entry.inclusion"));
}

#[test]
fn removed_entry() {
    let mut b = bundle();
    b.entries.remove(1);
    assert_eq!(failed(&b, &files(FILE), None), ["history.chain"]);
}

#[test]
fn history_cut_before_the_export() {
    let mut b = bundle();
    b.entries.pop();
    assert_eq!(failed(&b, &files(FILE), None), ["export.complete"]);
}

#[test]
fn another_key() {
    let mut b = bundle();
    let other = NoteSigner::new("custody.example/log/test", [8; 32]).unwrap();
    b.log_key = other.verifier().encode();
    b.checkpoint = other.checkpoint(3, &[0; 32]);
    assert_eq!(failed(&b, &files(FILE), None), ["checkpoint.signature"]);
}

#[test]
fn a_cut_log_or_a_fork_is_found_with_an_earlier_checkpoint() {
    let longer = signer().checkpoint(9, &[1; 32]);
    assert_eq!(
        failed(&bundle(), &files(FILE), Some(&longer)),
        ["seen.truncated"]
    );
    let forked = signer().checkpoint(3, &[1; 32]);
    assert_eq!(
        failed(&bundle(), &files(FILE), Some(&forked)),
        ["seen.consistent"]
    );
}

#[test]
fn a_whole_log_must_reproduce_the_root_and_explain_every_reader() {
    let mut b = bundle();
    b.scope = Scope::Log;
    b.items.clear();
    // Nobody was ever granted access in this log.
    assert_eq!(failed(&b, &BTreeMap::new(), None), ["history.access"]);
    b.entries.pop();
    assert_eq!(
        failed(&b, &BTreeMap::new(), None),
        ["history.access", "log.root"]
    );
}

#[test]
fn a_deletion_under_hold_or_too_early_is_reported() {
    let retention = |until: &str| Event::RetentionSet {
        policy: "traffic".into(),
        until: Some(until.into()),
    };
    let deleted = Event::Deleted {
        reason: "r".into(),
        root: "00".into(),
    };
    let hold = Event::HoldSet { reason: "r".into() };
    let release = Event::HoldReleased { reason: "r".into() };
    let cases = [
        (
            vec![retention("2025-01-01T00:00:00Z"), deleted.clone()],
            vec![],
        ),
        (
            vec![retention("2027-01-01T00:00:00Z"), deleted.clone()],
            vec!["history.retention"],
        ),
        (
            vec![
                retention("2025-01-01T00:00:00Z"),
                hold.clone(),
                deleted.clone(),
            ],
            vec!["history.hold"],
        ),
        (
            vec![retention("2025-01-01T00:00:00Z"), hold, release, deleted],
            vec![],
        ),
    ];
    for (more, expected) in cases {
        let mut all = events()[..1].to_vec();
        all.extend(more);
        let (lines, tree) = log(all);
        let mut b = bundle();
        b.scope = Scope::Log;
        b.items.clear();
        b.checkpoint = signer().checkpoint(tree.len(), &tree.root());
        b.entries = lines
            .into_iter()
            .enumerate()
            .map(|(i, data)| BundleEntry {
                index: i as u64,
                data,
                proof: vec![],
            })
            .collect();
        let found: Vec<_> = failed(&b, &BTreeMap::new(), None)
            .into_iter()
            .filter(|c| *c != "history.access")
            .collect();
        assert_eq!(found, expected);
    }
}
