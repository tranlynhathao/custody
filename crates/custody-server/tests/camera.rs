//! Recordings signed second by second, from the camera to the court. The service runs as its own
//! process, and so does `custody-record`: the network is lost by stopping the one and the power
//! by killing the other. Needs Postgres and ffmpeg, and `cargo test --workspace` to have built
//! the recorder.

mod common;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use common::*;
use custody_core::bundle::{Bundle, Report, Status};
use custody_core::camera::{sha256_hex, Link};
use custody_core::entry::{Capture, Entry, Event};
use custody_core::note::NoteSigner;
use serde_json::json;
use std::collections::BTreeMap;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SERVER: &str = env!("CARGO_BIN_EXE_custody-server");

fn recorder() -> Command {
    let binary = Path::new(SERVER).with_file_name("custody-record");
    assert!(
        binary.exists(),
        "build the workspace first: {}",
        binary.display()
    );
    Command::new(binary)
}

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct World {
    database_url: String,
    data: PathBuf,
    port: u16,
    camera_key: PathBuf,
    camera: String,
}

impl World {
    /// A fresh database with case c1, and a camera the service will be told about.
    async fn new() -> Self {
        let fresh = service().await;
        let database_url = fresh.database_url.clone();
        drop((fresh.router, fresh.app));
        let data = std::env::temp_dir().join(format!("custody-cam-{}", custody_server::new_id()));
        std::fs::create_dir_all(&data).unwrap();
        let camera_key = data.join("unit7.key");
        let made = recorder()
            .args(["keygen", "--name", "camera.example/unit7", "--key"])
            .arg(&camera_key)
            .output()
            .unwrap();
        assert!(made.status.success());
        let camera = String::from_utf8(made.stdout).unwrap().trim().to_string();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let world = World {
            database_url,
            data,
            port,
            camera_key,
            camera,
        };
        let server = world.serve().await;
        let sam = world.token("sam", Some("supervisor"));
        let http = reqwest::Client::new();
        let case = json!({ "id": "c1", "kind": "traffic", "title": "stop" });
        let made = http
            .post(world.url("/api/cases"))
            .bearer_auth(&sam)
            .json(&case);
        assert!(made.send().await.unwrap().status().is_success());
        let role = json!({ "role": "contributor" });
        let let_in = http
            .put(world.url("/api/cases/c1/members/olga"))
            .bearer_auth(&sam)
            .json(&role);
        assert!(let_in.send().await.unwrap().status().is_success());
        drop(server);
        world
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    async fn serve(&self) -> Running {
        let process = Command::new(SERVER)
            .args(["serve", "--listen", &format!("127.0.0.1:{}", self.port)])
            .args(["--database-url", &self.database_url, "--store"])
            .arg(self.data.join("store"))
            .arg("--data")
            .arg(&self.data)
            .args(["--camera", &self.camera])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let server = Running(process);
        let started = Instant::now();
        while reqwest::get(self.url("/health")).await.is_err() {
            assert!(started.elapsed() < Duration::from_secs(30), "did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        server
    }

    fn token(&self, user: &str, role: Option<&str>) -> String {
        let mut command = Command::new(SERVER);
        command
            .args(["dev-token", "--user", user, "--data"])
            .arg(&self.data);
        if let Some(role) = role {
            command.args(["--role", role]);
        }
        let out = command.output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn record(&self, seconds: u32) -> Command {
        let mut command = recorder();
        command
            .args(["record", "--case", "c1", "--server", &self.url("")])
            .args(["--token", &self.token("olga", None)])
            .args(["--seconds", &seconds.to_string()])
            .arg("--key")
            .arg(&self.camera_key)
            .arg("--spool")
            .arg(self.data.join("spool"));
        command
    }

    /// What `custody verify` says, with this service's log key and the camera's pinned.
    fn check(&self, bundle: &Bundle, files: &BTreeMap<String, Vec<u8>>) -> Report {
        let log = std::fs::read_to_string(self.data.join("log.pub")).unwrap();
        check_by(&log, bundle, files, None)
    }

    async fn export(&self, item: &str) -> (Bundle, BTreeMap<String, Vec<u8>>) {
        let sam = self.token("sam", Some("supervisor"));
        let http = reqwest::Client::new();
        let wanted = json!({ "items": [item], "recipient": "district court" });
        let made: serde_json::Value = http
            .post(self.url("/api/cases/c1/exports"))
            .bearer_auth(&sam)
            .json(&wanted)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = made["export_id"].as_str().unwrap();
        let tar = http
            .get(self.url(&format!("/api/exports/{id}/bundle.tar")))
            .bearer_auth(&sam)
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        unpack(&tar)
    }
}

fn item_in(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix("received as item "));
    line.unwrap_or_else(|| panic!("no item in {text}"))
        .to_string()
}

fn capture(bundle: &Bundle) -> Capture {
    bundle
        .entries
        .iter()
        .find_map(|e| match Entry::decode(&e.data).unwrap().event {
            Event::Received { capture, .. } => capture,
            _ => None,
        })
        .expect("the log says who signed it")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres and ffmpeg"]
async fn recorded_without_a_network_it_arrives_when_the_network_is_back() {
    let world = World::new().await;
    let camera = world.record(4).stdout(Stdio::piped()).spawn().unwrap();
    // The camera has been recording for a while before there is anyone to hear it.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let _server = world.serve().await;
    let out = camera.wait_with_output().unwrap();
    assert!(out.status.success());

    let item = item_in(&out.stdout);
    let (bundle, files) = world.export(&item).await;
    let report = world.check(&bundle, &files);
    assert!(report.ok(), "{:?}", report.findings);
    assert!(report
        .findings
        .iter()
        .any(|f| f.check == "recording.footage" && f.status == Status::Pass));
    let capture = capture(&bundle);
    assert_eq!((capture.seconds, capture.closed), (4, true));
    assert_eq!(capture.camera, world.camera);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres and ffmpeg"]
async fn when_the_power_is_cut_what_was_signed_is_still_proven() {
    let world = World::new().await;
    let _server = world.serve().await;
    // A group of its own, so that ffmpeg dies with the camera.
    let mut camera = world.record(60).process_group(0).spawn().unwrap();
    let spool = world.data.join("spool");
    let started = Instant::now();
    let third_second_signed = || {
        std::fs::read_dir(&spool)
            .is_ok_and(|mut d| d.any(|r| r.is_ok_and(|r| r.path().join("000002.link").exists())))
    };
    while !third_second_signed() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "nothing signed"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let group = format!("-{}", camera.id());
    assert!(Command::new("kill")
        .args(["-9", "--", &group])
        .status()
        .unwrap()
        .success());
    camera.wait().unwrap();

    let out = recorder()
        .args(["send", "--finish", "--server", &world.url("")])
        .args(["--token", &world.token("olga", None), "--spool"])
        .arg(&spool)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let item = item_in(&out.stdout);
    let (bundle, files) = world.export(&item).await;
    let report = world.check(&bundle, &files);
    assert!(report.ok(), "{:?}", report.findings);
    let capture = capture(&bundle);
    assert!(!capture.closed && capture.seconds >= 3, "{capture:?}");
    let note = report
        .findings
        .iter()
        .find(|f| f.check == "recording.closed");
    assert!(note.unwrap().detail.contains("what followed is unknown"));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres"]
async fn the_service_takes_only_what_follows_and_is_signed_by_a_known_camera() {
    let world = World::new().await;
    let _server = world.serve().await;
    let olga = world.token("olga", None);
    let text = std::fs::read_to_string(&world.camera_key).unwrap();
    let (name, seed) = text.trim().split_once('\n').unwrap();
    let known = NoteSigner::new(name, hex::decode(seed).unwrap().try_into().unwrap()).unwrap();
    let stranger = NoteSigner::new(name, [5; 32]).unwrap();

    let link = |by: &NoteSigner, recording: &str, seq: u32, footage: &[u8], prev: Option<&str>| {
        Link {
            recording: recording.into(),
            seq,
            time_ms: 0,
            size: footage.len() as u64,
            sha256: sha256_hex(footage),
            prev: prev.map(|p| sha256_hex(p.as_bytes())),
            last: footage.is_empty(),
        }
        .sign(by)
    };
    let put = |by: &NoteSigner, recording: &str, seq: u32, note: &str, footage: &[u8]| {
        let request = reqwest::Client::new()
            .put(world.url(&format!("/api/cases/c1/recordings/{recording}/{seq}")))
            .bearer_auth(&olga)
            .header("custody-link", B64.encode(note))
            .header("custody-camera", B64.encode(by.verifier().encode()))
            .header("custody-name", B64.encode("stop.ts"))
            .body(footage.to_vec());
        async move { request.send().await.unwrap().status().as_u16() }
    };

    let forged = link(&stranger, "r0", 0, b"forged", None);
    assert_eq!(put(&stranger, "r0", 0, &forged, b"forged").await, 400);
    // The stranger's signature under the known camera's name.
    assert_eq!(put(&known, "r0", 0, &forged, b"forged").await, 400);

    let first = link(&known, "r1", 0, b"first", None);
    assert_eq!(put(&known, "r1", 0, &first, b"other").await, 400);
    assert_eq!(put(&known, "r1", 0, &first, b"first").await, 200);
    // Sent again after a lost answer: nothing changes.
    assert_eq!(put(&known, "r1", 0, &first, b"first").await, 200);
    let another = link(&known, "r1", 0, b"again", None);
    assert_eq!(put(&known, "r1", 0, &another, b"again").await, 409);
    let second = link(&known, "r1", 1, b"second", Some(&first));
    let third = link(&known, "r1", 2, b"third", Some(&second));
    assert_eq!(put(&known, "r1", 2, &third, b"third").await, 409);
    let unchained = link(&known, "r1", 1, b"second", Some(&another));
    assert_eq!(put(&known, "r1", 1, &unchained, b"second").await, 400);
    assert_eq!(put(&known, "r1", 1, &second, b"second").await, 200);
    let close = link(&known, "r1", 2, b"", Some(&second));
    assert_eq!(put(&known, "r1", 2, &close, b"").await, 200);
    let after = link(&known, "r1", 3, b"late", Some(&close));
    assert_eq!(put(&known, "r1", 3, &after, b"late").await, 409);

    let state: serde_json::Value = reqwest::Client::new()
        .get(world.url("/api/recordings/r1"))
        .bearer_auth(&olga)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (bundle, files) = world.export(state["item"].as_str().unwrap()).await;
    let report = world.check(&bundle, &files);
    assert!(report.ok(), "{:?}", report.findings);
    assert_eq!(files.values().next().unwrap(), b"firstsecond");
}
