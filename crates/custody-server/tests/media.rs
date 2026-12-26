//! Needs ffmpeg. Upload, preview, review of areas, hidden copy, export of the copy.

mod common;

use axum::http::StatusCode;
use common::*;
use object_store::{path::Path, ObjectStore, PutPayload};
use serde_json::{json, Value};
use std::time::Duration;

fn footage() -> Vec<u8> {
    let path = std::env::temp_dir().join(format!("custody-media-{}.mp4", custody_server::new_id()));
    let status = std::process::Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=10:duration=2",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&path)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
    std::fs::read(path).unwrap()
}

/// Waits for the last job of this kind and returns it.
async fn job(s: &Service, item: &str, kind: &str) -> Value {
    for _ in 0..600 {
        let jobs = s
            .call("GET", &format!("/api/items/{item}/jobs"), "olga", None)
            .await
            .json();
        let found = jobs
            .as_array()
            .unwrap()
            .iter()
            .rfind(|j| j["kind"] == kind)
            .cloned();
        if let Some(job) = found.filter(|j| j["status"] == "done" || j["status"] == "failed") {
            return job;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the {kind} job did not finish");
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn a_hidden_copy_is_a_new_item_tied_to_the_original() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", &footage()).await;
    assert_eq!(job(&s, &id, "preview").await["status"], "done");
    let thumbnail = format!("/api/items/{id}/thumbnail");
    assert_eq!(
        s.call("GET", &thumbnail, "vic", None)
            .await
            .header("content-type"),
        "image/jpeg"
    );

    // Nothing is rendered before a person has saved the areas.
    let redactions = format!("/api/items/{id}/redactions");
    assert_eq!(
        s.call("POST", &redactions, "olga", None).await.status,
        StatusCode::CONFLICT
    );
    let regions = format!("/api/items/{id}/regions");
    let areas = json!({ "tracks": [{ "id": 1, "on": true, "keys": [{ "t": 0.0, "x": 0.2, "y": 0.2, "w": 0.3, "h": 0.3 }] }] });
    let outside = json!({ "tracks": [{ "id": 1, "on": true, "keys": [{ "t": 0.0, "x": 0.9, "y": 0.2, "w": 3.0, "h": 0.3 }] }] });
    assert_eq!(
        s.call("PUT", &regions, "vic", Some(areas.clone()))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call("PUT", &regions, "olga", Some(outside)).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.call("PUT", &regions, "olga", Some(areas)).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.call("POST", &redactions, "olga", None).await.status,
        StatusCode::ACCEPTED
    );
    let done = job(&s, &id, "render").await;
    assert_eq!(done["status"], "done", "{done}");
    let copy = done["result_item"].as_str().unwrap().to_string();

    // The copy leaves alone, with proof of what it was made from.
    let (bundle, files) = s.export("c1", &[&copy]).await;
    let report = check(&bundle, &files, None);
    assert!(report.ok(), "{:?}", report.findings);
    assert!(report
        .findings
        .iter()
        .any(|f| f.check == "derived.source" && f.detail.contains(&id)));
    assert_eq!(files.keys().collect::<Vec<_>>(), [&copy]);
    let log = s.full_log().await;
    assert!(check(&log, &Default::default(), None).ok());

    // A swapped thumbnail is not shown.
    s.store
        .put(
            &Path::from(format!("derived/{id}/thumbnail.jpg")),
            PutPayload::from_static(b"other"),
        )
        .await
        .unwrap();
    assert_eq!(
        s.call("GET", &thumbnail, "vic", None).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn taking_sound_out_is_logged_and_named_on_the_copy() {
    let s = service().await;
    s.case("c1").await;
    let path = std::env::temp_dir().join(format!("custody-sound-{}.mp4", custody_server::new_id()));
    let status = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=10:duration=2")
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args(["-c:a", "aac", "-pix_fmt", "yuv420p", "-y"])
        .arg(&path)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
    let id = s.upload("c1", &std::fs::read(path).unwrap()).await;
    assert_eq!(job(&s, &id, "preview").await["status"], "done");

    let waveform = format!("/api/items/{id}/waveform");
    let heard = s.call("GET", &waveform, "vic", None).await.json();
    assert!(heard["peaks"].as_array().unwrap().len() > 1000, "{heard}");

    let regions = format!("/api/items/{id}/regions");
    let backwards = json!({ "tracks": [], "sound": [{ "from": 1.5, "to": 0.5 }] });
    let cut = json!({ "tracks": [], "sound": [{ "from": 0.5, "to": 1.5, "beep": true }] });
    assert_eq!(
        s.call("PUT", &regions, "olga", Some(backwards))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.call("PUT", &regions, "olga", Some(cut)).await.status,
        StatusCode::NO_CONTENT
    );
    let redactions = format!("/api/items/{id}/redactions");
    assert_eq!(
        s.call("POST", &redactions, "olga", None).await.status,
        StatusCode::ACCEPTED
    );
    let done = job(&s, &id, "render").await;
    assert_eq!(done["status"], "done", "{done}");
    let copy = done["result_item"].as_str().unwrap().to_string();
    let item = s
        .call("GET", &format!("/api/items/{copy}"), "olga", None)
        .await
        .json();
    let name = item["item"]["name"].as_str().unwrap();
    assert!(name.ends_with("(sound removed).mp4"), "{name}");
    let log = s.full_log().await;
    assert!(check(&log, &Default::default(), None).ok());
}

/// Needs whisper.cpp (`scripts/whisper.sh`, named by CUSTODY_WHISPER and CUSTODY_WHISPER_MODEL)
/// and espeak-ng to speak.
#[tokio::test]
#[ignore = "needs Postgres"]
async fn what_is_said_is_written_out_with_suggestions_and_reading_it_is_recorded() {
    let named = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let transcriber = custody_video::speech::Transcriber {
        program: named("CUSTODY_WHISPER").into(),
        model: named("CUSTODY_WHISPER_MODEL").into(),
    };
    let s = service_configured(|settings| settings.transcriber = Some(transcriber)).await;
    s.case("c1").await;
    let temporary = std::env::temp_dir().join(custody_server::new_id());
    std::fs::create_dir_all(&temporary).unwrap();
    let (voice, video) = (temporary.join("voice.wav"), temporary.join("call.mp4"));
    let spoken =
        "Hello. My name is Dana. Please call me back at five five five, zero one three four.";
    let status = std::process::Command::new("espeak-ng")
        .args(["-s", "140", "-w"])
        .arg(&voice)
        .arg(spoken)
        .status()
        .expect("espeak-ng is installed");
    assert!(status.success());
    let status = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=10:duration=8")
        .arg("-i")
        .arg(&voice)
        .args(["-c:a", "aac", "-pix_fmt", "yuv420p", "-y"])
        .arg(&video)
        .status()
        .expect("ffmpeg is installed");
    assert!(status.success());
    let id = s.upload("c1", &std::fs::read(video).unwrap()).await;

    let path = format!("/api/items/{id}/transcript");
    let empty = s.call("GET", &path, "vic", None).await.json();
    assert_eq!(empty["available"], true);
    assert!(empty["words"].is_null());
    // A viewer may read what is written out but not ask for it.
    let refused = s.call("POST", &path, "vic", None).await.status;
    assert_eq!(refused, StatusCode::FORBIDDEN);
    let asked = s.call("POST", &path, "olga", None).await.status;
    assert_eq!(asked, StatusCode::ACCEPTED);
    let done = job(&s, &id, "transcribe").await;
    assert_eq!(done["status"], "done", "{done}");

    let said = s.call("GET", &path, "vic", None).await.json();
    let words = said["words"].as_array().unwrap();
    assert!(words.len() >= 8, "{said}");
    assert!(words.iter().all(|w| w["from"].as_f64() <= w["to"].as_f64()));
    let suggested: Vec<&str> = said["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["why"].as_str())
        .collect();
    assert!(
        suggested.iter().any(|w| *w == "phone" || *w == "number"),
        "{said}"
    );

    // Reading the words is reading the evidence: it is in the log, and only when there were any.
    let log = s.full_log().await;
    let reads = log
        .entries
        .iter()
        .filter(|e| e.data.contains(r#""what":"transcript""#))
        .count();
    assert_eq!(reads, 1);
}
