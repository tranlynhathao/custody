//! A service on a fresh database, with the file store in memory.
//! `CUSTODY_TEST_DATABASE_URL` names a Postgres whose user may create databases.

#![allow(dead_code)]

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use axum::Router;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use custody_core::bundle::{chunk_sizes, piece_sizes, verify, Bundle, Options, Report};
use custody_core::camera::Pieces;
use custody_core::content::digest;
use custody_core::note::NoteSigner;
use custody_server::auth::{Auth, DevIssuer};
use custody_server::retention::Retention;
use custody_server::{router, App, Config};
use object_store::memory::InMemory;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

pub const ISSUER: DevIssuer = DevIssuer { seed: [3; 32] };
pub const ORIGIN: &str = "custody.example/log/test";

pub struct Service {
    pub app: Arc<App>,
    pub router: Router,
    pub store: Arc<InMemory>,
    pub database_url: String,
    pub anchor: PathBuf,
    pub sql: tokio_postgres::Client,
}

pub fn signer() -> NoteSigner {
    NoteSigner::new(ORIGIN, [9; 32]).unwrap()
}

pub fn token(user: &str, roles: &[&str]) -> String {
    ISSUER.token(user, roles, 3600).unwrap()
}

pub fn config(database_url: &str, store: Arc<InMemory>, anchor: PathBuf) -> Config {
    Config {
        database_url: database_url.into(),
        store,
        auth: Auth::with_keys(DevIssuer::ISSUER, DevIssuer::AUDIENCE, ISSUER.jwks()),
        signer: signer(),
        anchor: Some(anchor),
        accept_missing_checkpoint: false,
        retention: Retention::default(),
        max_upload: 64 << 20,
        witnesses: Vec::new(),
        witness_quorum: None,
        cameras: Vec::new(),
        tpm_makers: Vec::new(),
        transcriber: None,
    }
}

async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect to Postgres");
    tokio::spawn(connection);
    client
}

pub async fn service() -> Service {
    service_with(Vec::new()).await
}

/// A service on a fresh database whose checkpoints these witnesses cosign.
pub async fn service_with(witnesses: Vec<(String, String)>) -> Service {
    service_needing(witnesses, None).await
}

/// As [`service_with`], with exports needing this many of the witnesses.
pub async fn service_needing(witnesses: Vec<(String, String)>, quorum: Option<usize>) -> Service {
    service_configured(|settings| {
        settings.witnesses = witnesses;
        settings.witness_quorum = quorum;
    })
    .await
}

/// A service on a fresh database, with its settings changed by `change`.
pub async fn service_configured(change: impl FnOnce(&mut Config)) -> Service {
    let base = std::env::var("CUSTODY_TEST_DATABASE_URL")
        .expect("set CUSTODY_TEST_DATABASE_URL to run the service tests");
    let name = format!("custody_test_{}", custody_server::new_id());
    connect(&base)
        .await
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    // The URL form is scheme://user[:password]@host:port/database.
    let database_url = format!("{}/{name}", &base[..base.rfind('/').unwrap()]);
    let store = Arc::new(InMemory::new());
    let anchor = std::env::temp_dir().join(format!("{name}.checkpoint"));
    let mut settings = config(&database_url, store.clone(), anchor.clone());
    change(&mut settings);
    let app = App::new(settings).await.unwrap();
    let sql = connect(&database_url).await;
    Service {
        router: router(app.clone()),
        app,
        store,
        database_url,
        anchor,
        sql,
    }
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }
}

impl Service {
    pub async fn send(&self, request: Request<Body>) -> Answer {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        // A body that fails halfway reads as empty.
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .unwrap_or_default();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body,
        }
    }

    pub async fn call(&self, method: &str, path: &str, user: &str, body: Option<Value>) -> Answer {
        let roles: &[&str] = match user {
            "sam" => &["supervisor"],
            "rita" => &["records"],
            "audrey" => &["auditor"],
            _ => &[],
        };
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", token(user, roles)));
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        self.send(
            request
                .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap(),
        )
        .await
    }

    /// Sam leads case `id`, with olga contributing and vic viewing.
    pub async fn case(&self, id: &str) {
        let new = json!({ "id": id, "kind": "traffic", "title": "stop on 5th" });
        assert_eq!(
            self.call("POST", "/api/cases", "sam", Some(new))
                .await
                .status,
            StatusCode::CREATED
        );
        for (user, role) in [("olga", "contributor"), ("vic", "viewer")] {
            let path = format!("/api/cases/{id}/members/{user}");
            assert_eq!(
                self.call("PUT", &path, "sam", Some(json!({ "role": role })))
                    .await
                    .status,
                StatusCode::NO_CONTENT
            );
        }
    }

    pub async fn create_upload(&self, case: &str, user: &str, length: usize) -> Answer {
        let meta = format!(
            "case {},filename {},filetype {}",
            B64.encode(case),
            B64.encode("cam.mp4"),
            B64.encode("video/mp4")
        );
        let request = Request::post("/uploads")
            .header("authorization", format!("Bearer {}", token(user, &[])))
            .header("tus-resumable", "1.0.0")
            .header("upload-length", length)
            .header("upload-metadata", meta)
            .body(Body::empty())
            .unwrap();
        self.send(request).await
    }

    pub async fn patch(&self, location: &str, user: &str, offset: usize, body: Body) -> Answer {
        let request = Request::patch(location)
            .header("authorization", format!("Bearer {}", token(user, &[])))
            .header("tus-resumable", "1.0.0")
            .header("content-type", "application/offset+octet-stream")
            .header("upload-offset", offset)
            .body(body)
            .unwrap();
        self.send(request).await
    }

    /// Uploads `data` in one piece and returns the item id.
    pub async fn upload(&self, case: &str, data: &[u8]) -> String {
        let created = self.create_upload(case, "olga", data.len()).await;
        assert_eq!(created.status, StatusCode::CREATED);
        let location = created.header("location").to_string();
        assert_eq!(
            self.patch(&location, "olga", 0, Body::from(data.to_vec()))
                .await
                .status,
            StatusCode::NO_CONTENT
        );
        location.rsplit('/').next().unwrap().to_string()
    }

    /// Exports and downloads; returns the manifest and the files of the archive.
    pub async fn export(&self, case: &str, items: &[&str]) -> (Bundle, BTreeMap<String, Vec<u8>>) {
        let request = json!({ "items": items, "recipient": "district court" });
        let made = self
            .call(
                "POST",
                &format!("/api/cases/{case}/exports"),
                "sam",
                Some(request),
            )
            .await;
        assert_eq!(made.status, StatusCode::OK, "{:?}", made.body);
        let id = made.json()["export_id"].as_str().unwrap().to_string();
        let tar = self
            .call("GET", &format!("/api/exports/{id}/bundle.tar"), "sam", None)
            .await;
        assert_eq!(tar.status, StatusCode::OK);
        unpack(&tar.body)
    }

    pub async fn full_log(&self) -> Bundle {
        let answer = self.call("GET", "/api/log/bundle", "audrey", None).await;
        assert_eq!(answer.status, StatusCode::OK);
        serde_json::from_slice(&answer.body).unwrap()
    }
}

pub fn unpack(tar: &[u8]) -> (Bundle, BTreeMap<String, Vec<u8>>) {
    let mut archive = tar::Archive::new(tar);
    let mut bundle = None;
    let mut files = BTreeMap::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        let path = entry.path().unwrap().to_string_lossy().into_owned();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        match path.strip_prefix("content/") {
            Some(item) => drop(files.insert(item.to_string(), data)),
            None => bundle = Some(serde_json::from_slice(&data).unwrap()),
        }
    }
    (bundle.expect("bundle.json"), files)
}

/// What `custody verify` would say, with the log key pinned.
pub fn check(bundle: &Bundle, files: &BTreeMap<String, Vec<u8>>, seen: Option<&str>) -> Report {
    check_by(&signer().verifier().encode(), bundle, files, seen)
}

/// The same for a service with another log key.
pub fn check_by(
    key: &str,
    bundle: &Bundle,
    files: &BTreeMap<String, Vec<u8>>,
    seen: Option<&str>,
) -> Report {
    let sizes = chunk_sizes(bundle);
    let contents = files
        .iter()
        .map(|(id, data)| (id.clone(), digest(data, sizes[id]).unwrap()))
        .collect();
    let pieces = piece_sizes(bundle)
        .into_iter()
        .filter_map(|(id, sizes)| {
            let mut pieces = Pieces::new(&sizes);
            pieces.update(files.get(&id)?);
            Some((id, pieces.finish()))
        })
        .collect();
    verify(
        bundle,
        &contents,
        &Options {
            pinned_key: Some(key),
            seen_checkpoint: seen,
            pieces: Some(&pieces),
            ..Default::default()
        },
    )
}

/// Deterministic bytes that differ from chunk to chunk.
pub fn footage(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 11) as u8)
        .collect()
}
