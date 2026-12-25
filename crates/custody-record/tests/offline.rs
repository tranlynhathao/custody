//! With no service to reach, everything recorded is signed and waiting. Needs ffmpeg.

use custody_core::camera::{Chain, Pieces};
use custody_core::note::VerifierKey;
use std::process::Command;

#[test]
#[ignore = "needs ffmpeg"]
fn what_is_recorded_without_a_network_is_signed_and_kept() {
    let binary = env!("CARGO_BIN_EXE_custody-record");
    let dir = std::env::temp_dir().join(format!("custody-record-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("unit7.key");
    let made = Command::new(binary)
        .args(["keygen", "--name", "camera.example/unit7", "--key"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(made.status.success());
    let camera = VerifierKey::parse(String::from_utf8(made.stdout).unwrap().trim()).unwrap();

    // Nothing listens on port 9.
    let run = Command::new(binary)
        .args(["record", "--server", "http://127.0.0.1:9", "--token", "x"])
        .args(["--give-up", "1", "--case", "c1", "--seconds", "3"])
        .arg("--key")
        .arg(&key)
        .arg("--spool")
        .arg(dir.join("spool"))
        .output()
        .unwrap();
    assert!(!run.status.success(), "it says that not all was sent");
    assert!(String::from_utf8_lossy(&run.stderr).contains("send` later"));

    let recording = std::fs::read_dir(dir.join("spool"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut chain = Chain::default();
    let mut all = Vec::new();
    let mut sizes = Vec::new();
    let mut hashes = Vec::new();
    for seq in 0.. {
        let Ok(note) = std::fs::read_to_string(recording.join(format!("{seq:06}.link"))) else {
            break;
        };
        let link = chain.push(&note, &camera).unwrap();
        all.extend(std::fs::read(recording.join(format!("{seq:06}.ts"))).unwrap());
        sizes.push(link.size);
        hashes.push(link.sha256);
    }
    assert!(chain.closed);
    assert_eq!(chain.seconds(), 3, "one signed piece for each second");
    let mut pieces = Pieces::new(&sizes);
    pieces.update(&all);
    assert_eq!(pieces.finish(), hashes);
    std::fs::remove_dir_all(dir).unwrap();
}
