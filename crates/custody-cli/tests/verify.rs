//! The binary on a bundle on disk: its three exit statuses.

use custody_core::bundle::{Bundle, BundleEntry, Scope, FORMAT};
use custody_core::entry::{Entry, Event};
use custody_core::merkle::{leaf_hash, Tree};
use custody_core::note::NoteSigner;
use std::process::Command;

fn status(dir: &std::path::Path) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_custody"))
        .arg("verify")
        .arg(dir)
        .output()
        .unwrap()
        .status
        .code()
}

#[test]
fn exit_status_says_sound_failed_or_unreadable() {
    let dir = std::env::temp_dir().join(format!("custody-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let signer = NoteSigner::new("custody.example/log/test", [7; 32]).unwrap();
    let entry = Entry {
        v: 1,
        seq: 0,
        time: "2026-01-01T00:00:00Z".into(),
        actor: "admin".into(),
        case: "c1".into(),
        item: None,
        n: 0,
        prev: None,
        event: Event::CaseOpened {
            kind: "traffic".into(),
            title: "t".into(),
        },
    };
    let data = entry.encode();
    let root = Tree::from_leaf_hashes([leaf_hash(data.as_bytes())]).root();
    let mut bundle = Bundle {
        format: FORMAT.into(),
        scope: Scope::Log,
        log_key: signer.verifier().encode(),
        checkpoint: signer.checkpoint(1, &root),
        entries: vec![BundleEntry {
            index: 0,
            data,
            proof: vec![],
        }],
        items: vec![],
        consistency: vec![],
    };
    let write = |b: &Bundle| {
        std::fs::write(dir.join("bundle.json"), serde_json::to_vec(b).unwrap()).unwrap()
    };
    write(&bundle);
    assert_eq!(status(&dir), Some(0));
    bundle.entries[0].data = bundle.entries[0].data.replace("admin", "other");
    write(&bundle);
    assert_eq!(status(&dir), Some(1));
    std::fs::write(dir.join("bundle.json"), b"{").unwrap();
    assert_eq!(status(&dir), Some(2));
}
