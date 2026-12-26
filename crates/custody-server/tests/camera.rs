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
    /// The TPM maker the service trusts.
    tpm_maker: Option<PathBuf>,
    /// `URL KEY` of a witness for the service's log.
    witness: Option<String>,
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
            tpm_maker: None,
            witness: None,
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
        let mut serve = Command::new(SERVER);
        serve.args(["serve", "--listen", &format!("127.0.0.1:{}", self.port)]);
        if let Some(maker) = &self.tpm_maker {
            serve.arg("--tpm-ca").arg(maker);
        }
        if let Some(witness) = &self.witness {
            serve.args(["--witness", witness]);
        }
        let process = serve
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

/// A software TPM with an endorsement certificate of its own certificate authority.
struct Swtpm {
    dir: PathBuf,
    tcti: String,
}

impl Swtpm {
    fn start(dir: PathBuf) -> Self {
        let port = loop {
            let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = first.local_addr().unwrap().port();
            if port < u16::MAX && std::net::TcpListener::bind(("127.0.0.1", port + 1)).is_ok() {
                break port;
            }
        };
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/swtpm.sh");
        let out = Command::new("bash")
            .arg(script)
            .arg(&dir)
            .arg(port.to_string())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let tcti = String::from_utf8(out.stdout).unwrap().trim().to_string();
        Swtpm { dir, tcti }
    }

    fn maker(&self) -> PathBuf {
        self.dir.join("ca.pem")
    }
}

impl Drop for Swtpm {
    fn drop(&mut self) {
        if let Ok(pid) = std::fs::read_to_string(self.dir.join("pid")) {
            let _ = Command::new("kill").arg(pid.trim()).status();
        }
    }
}

fn enrol(world: &World, tpm: &Swtpm, key: &Path) -> std::process::Output {
    enrol_with(world, tpm, key, None)
}

fn enrol_with(
    world: &World,
    tpm: &Swtpm,
    key: &Path,
    witness: Option<&str>,
) -> std::process::Output {
    let mut command = recorder();
    command.args([
        "enrol",
        "--name",
        "camera.example/unit9",
        "--tpm",
        &tpm.tcti,
    ]);
    if let Some(witness) = witness {
        command.args(["--witness", witness]);
    }
    command
        .args(["--server", &world.url("")])
        .args(["--token", &world.token("sam", Some("supervisor")), "--key"])
        .arg(key)
        .output()
        .unwrap()
}

/// A witness that cosigns this service's log and tries the chips of this maker: its address
/// and its key.
async fn chip_witness(world: &World, maker: &Path) -> (String, String) {
    let signer = custody_core::note::Cosigner::new("witness.example/w1", [8; 32]).unwrap();
    let key = signer.verifier().encode();
    let log = std::fs::read_to_string(world.data.join("log.pub")).unwrap();
    let log = custody_core::note::VerifierKey::parse(&log).unwrap();
    let makers = custody_core::tpm::certificates(&std::fs::read(maker).unwrap()).unwrap();
    let witness = custody_witness::Witness::new(signer, vec![log], world.data.join("witness"))
        .unwrap()
        .with_tpm_makers(makers);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = custody_witness::router(std::sync::Arc::new(witness));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, key)
}

/// What `custody verify` says with the TPM maker's certificate at hand, and these witnesses.
fn check_chip(
    world: &World,
    bundle: &Bundle,
    files: &BTreeMap<String, Vec<u8>>,
    maker: &Path,
    witnesses: &[String],
) -> Report {
    let log = std::fs::read_to_string(world.data.join("log.pub")).unwrap();
    let makers = custody_core::tpm::certificates(&std::fs::read(maker).unwrap()).unwrap();
    let mut contents = BTreeMap::new();
    let mut pieces = BTreeMap::new();
    let sizes = custody_core::bundle::piece_sizes(bundle);
    for (item, file) in files {
        let digest = custody_core::content::digest(file, custody_core::content::CHUNK_SIZE);
        contents.insert(item.clone(), digest.unwrap());
        if let Some(sizes) = sizes.get(item) {
            let mut hashed = custody_core::camera::Pieces::new(sizes);
            hashed.update(file);
            pieces.insert(item.clone(), hashed.finish());
        }
    }
    let options = custody_core::bundle::Options {
        pinned_key: Some(&log),
        tpm_makers: &makers,
        pieces: Some(&pieces),
        witnesses,
        ..Default::default()
    };
    custody_core::bundle::verify(bundle, &contents, &options)
}

fn status(report: &Report, check: &str) -> Status {
    let found = report.findings.iter().find(|f| f.check == check);
    found
        .unwrap_or_else(|| panic!("no {check} in {:?}", report.findings))
        .status
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres, ffmpeg, swtpm, tpm2-tools and faketime"]
async fn a_camera_with_its_key_in_a_tpm_is_certified_and_its_clock_watched() {
    let mut world = World::new().await;
    let tpm = Swtpm::start(world.data.join("tpm"));
    world.tpm_maker = Some(tpm.maker());
    let (witness, witness_key) = chip_witness(&world, &tpm.maker()).await;
    world.witness = Some(format!("{witness} {witness_key}"));
    let witnesses = [witness_key];
    let _server = world.serve().await;
    let key = world.data.join("unit9.key");
    let made = enrol_with(&world, &tpm, &key, Some(&witness));
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let camera = String::from_utf8(made.stdout).unwrap().trim().to_string();
    let noted = std::fs::read_to_string(&key).unwrap();
    assert_eq!(noted, format!("tpm2\n{}\n{camera}\n", tpm.tcti));
    world.camera_key = key;

    let out = world.record(4).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (bundle, files) = world.export(&item_in(&out.stdout)).await;
    let report = check_chip(&world, &bundle, &files, &tpm.maker(), &witnesses);
    assert!(report.ok(), "{:?}", report.findings);
    for check in [
        "recording.chain",
        "recording.tpm",
        "recording.clock",
        "recording.footage",
    ] {
        assert_eq!(status(&report, check), Status::Pass, "{check}");
    }
    assert!(capture(&bundle).tpm.is_some());
    // Without the maker's certificate the chip is taken at the attestation key's word, and said so.
    assert_eq!(
        status(&world.check(&bundle, &files), "recording.tpm"),
        Status::Note
    );
    // Another maker's certificate does not fit this TPM.
    let other = Swtpm::start(world.data.join("other-tpm"));
    let wrong = check_chip(&world, &bundle, &files, &other.maker(), &witnesses);
    assert_eq!(status(&wrong, "recording.tpm"), Status::Fail);

    // The camera's clock is turned back a day, and it records again.
    let mut recorded = world.record(2);
    let mut turned = Command::new("faketime");
    turned
        .args(["-f", "-1d"])
        .env("FAKETIME_DONT_FAKE_MONOTONIC", "1")
        .arg(recorded.get_program())
        .args(recorded.get_args());
    let _ = &mut recorded;
    let out = turned.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (bundle, files) = world.export(&item_in(&out.stdout)).await;
    let report = check_chip(&world, &bundle, &files, &tpm.maker(), &witnesses);
    assert_eq!(
        status(&report, "recording.clock"),
        Status::Fail,
        "{:?}",
        report.findings
    );
    assert_eq!(status(&report, "recording.footage"), Status::Pass);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres, swtpm and tpm2-tools"]
async fn only_a_tpm_of_a_trusted_maker_that_holds_the_key_is_let_in() {
    let mut world = World::new().await;
    let tpm = Swtpm::start(world.data.join("tpm"));
    let other = Swtpm::start(world.data.join("other-tpm"));
    world.tpm_maker = Some(tpm.maker());
    let _server = world.serve().await;

    // Another maker's TPM.
    let refused = enrol(&world, &other, &world.data.join("x.key"));
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && why.contains("not signed by a trusted maker"),
        "{why}"
    );

    // The certificate of a good TPM with an attestation key that is not in it: the secret
    // sealed to the two cannot be opened.
    let good = enrol(&world, &tpm, &world.data.join("good.key"));
    assert!(
        good.status.success(),
        "{}",
        String::from_utf8_lossy(&good.stderr)
    );
    let database = tokio_postgres::connect(&world.database_url, tokio_postgres::NoTls)
        .await
        .unwrap();
    let (db, connection) = database;
    tokio::spawn(connection);
    let stored: String = db
        .query_one("SELECT evidence FROM cameras", &[])
        .await
        .unwrap()
        .get(0);
    let evidence: serde_json::Value = serde_json::from_str(&stored).unwrap();
    let sam = world.token("sam", Some("supervisor"));
    let http = reqwest::Client::new();
    let ask = json!({
        "name": "camera.example/forged",
        "ek_certificate": evidence["ek_certificate"],
        "attestation_key": evidence["attestation_key"],
    });
    let post = |path: &str, body: &serde_json::Value| {
        http.post(world.url(path))
            .bearer_auth(&sam)
            .json(body)
            .send()
    };
    let challenge: serde_json::Value = post("/api/cameras/challenge", &ask)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let answer = json!({
        "id": challenge["id"], "secret": B64.encode([0u8; 32]), "camera_key": evidence["camera_key"],
        "certify": evidence["certify"], "signature": "", "time": "", "time_signature": "",
    });
    let refused = post("/api/cameras", &answer).await.unwrap();
    assert_eq!(refused.status().as_u16(), 400);
    assert!(refused
        .text()
        .await
        .unwrap()
        .contains("did not open the secret"));
    // One try for each challenge.
    assert_eq!(
        post("/api/cameras", &answer)
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    // Only a supervisor lets cameras in.
    let olga = world.token("olga", None);
    let denied = http
        .post(world.url("/api/cameras/challenge"))
        .bearer_auth(&olga)
        .json(&ask);
    assert_eq!(denied.send().await.unwrap().status().as_u16(), 403);
}

/// A service that takes the first `kept` seconds of a recording and only says it took the
/// rest, so that the camera keeps nothing back to send.
async fn dishonest(service: String, kept: u32) -> String {
    use axum::body::Bytes;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    let handler = move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let service = service.clone();
        async move {
            let path = uri.path().to_string();
            let second: Option<u32> = path
                .contains("/recordings/")
                .then(|| path.rsplit('/').next()?.parse().ok())
                .flatten();
            if method == Method::PUT && second.is_some_and(|s| s >= kept) {
                let next = second.unwrap() + 1;
                return (
                    StatusCode::OK,
                    format!(r#"{{"next":{next},"item":null}}"#).into(),
                );
            }
            let mut request = reqwest::Client::new()
                .request(method, format!("{service}{path}"))
                .body(body);
            for (name, value) in &headers {
                if name != "host" && name != "content-length" {
                    request = request.header(name, value);
                }
            }
            let response = request.send().await.unwrap();
            let status = StatusCode::from_u16(response.status().as_u16()).unwrap();
            (status, response.bytes().await.unwrap())
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(handler)
        .layer(axum::extract::DefaultBodyLimit::disable());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres and ffmpeg"]
async fn a_service_that_drops_the_newest_seconds_is_found_out() {
    let world = World::new().await;
    let _server = world.serve().await;
    // A witness of its own, told of the camera by name.
    let signer = custody_core::note::Cosigner::new("witness.example/w1", [8; 32]).unwrap();
    let camera = custody_core::camera::CameraKey::parse(&world.camera).unwrap();
    let witness = custody_witness::Witness::new(signer, Vec::new(), world.data.join("witness"))
        .unwrap()
        .with_cameras(vec![camera]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let witness_url = format!("http://{}", listener.local_addr().unwrap());
    let router = custody_witness::router(std::sync::Arc::new(witness));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // The camera records six seconds; the service keeps three.
    let lying = dishonest(world.url(""), 3).await;
    let mut command = recorder();
    command
        .args([
            "record",
            "--case",
            "c1",
            "--seconds",
            "6",
            "--server",
            &lying,
        ])
        .args([
            "--token",
            &world.token("olga", None),
            "--witness",
            &witness_url,
        ])
        .arg("--key")
        .arg(&world.camera_key)
        .arg("--spool")
        .arg(world.data.join("spool"));
    let out = command.output().unwrap();
    let said = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let recording = said
        .lines()
        .find_map(|l| l.strip_prefix("recording "))
        .unwrap()
        .to_string();
    // It then ends the recording itself, as if the camera had lost power.
    let finished: serde_json::Value = reqwest::Client::new()
        .post(world.url(&format!("/api/recordings/{recording}/finish")))
        .bearer_auth(world.token("olga", None))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (bundle, files) = world.export(finished["item"].as_str().unwrap()).await;

    // By itself the bundle is in order: a recording the camera never closed.
    let alone = world.check(&bundle, &files);
    assert!(alone.ok(), "{:?}", alone.findings);
    assert_eq!(status(&alone, "recording.closed"), Status::Note);
    assert_eq!(status(&alone, "recording.heard"), Status::Note);

    let heard = reqwest::get(format!("{witness_url}/recordings/{recording}"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let log = std::fs::read_to_string(world.data.join("log.pub")).unwrap();
    let heard = [heard];
    let options = custody_core::bundle::Options {
        pinned_key: Some(&log),
        heard: &heard,
        ..Default::default()
    };
    let report = custody_core::bundle::verify(&bundle, &Default::default(), &options);
    assert_eq!(status(&report, "recording.heard"), Status::Fail);
    let said = &report.findings;
    assert!(
        said.iter().any(|f| f.detail.contains("signed 6 seconds")),
        "{said:?}"
    );
}
