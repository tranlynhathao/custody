//! The attacker here runs the system: they can write to the database and to the file store.
//! Every test either shows the attack refused or found, or states where it is not.

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use custody_core::merkle::leaf_hash;
use custody_server::App;
use object_store::{path::Path, ObjectStore, PutPayload};

async fn operator(s: &Service, statements: &str) {
    let off = "ALTER TABLE log DISABLE TRIGGER log_append_only;";
    s.sql
        .batch_execute(&format!("{off} {statements}"))
        .await
        .unwrap();
}

async fn restart(s: &Service) -> anyhow::Result<()> {
    App::new(config(&s.database_url, s.store.clone(), s.anchor.clone()))
        .await
        .map(drop)
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_operator_edits_a_row() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", b"evidence").await;

    // By accident: the database refuses.
    assert!(s
        .sql
        .batch_execute("UPDATE log SET data = data")
        .await
        .is_err());
    // On purpose: the trigger goes, and the tree finds it.
    operator(
        &s,
        "UPDATE log SET data = replace(data, '\"actor\":\"olga\"', '\"actor\":\"oleg\"')",
    )
    .await;
    let (bundle, files) = s.export("c1", &[&id]).await;
    assert!(check(&bundle, &files, None)
        .failed()
        .contains("entry.inclusion"));
    assert!(check(&s.full_log().await, &Default::default(), None)
        .failed()
        .contains("log.root"));
    assert!(restart(&s).await.is_err());
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_operator_swaps_a_file_in_the_store() {
    let s = service().await;
    s.case("c1").await;
    let data = footage(3000);
    let id = s.upload("c1", &data).await;
    let mut other = data.clone();
    other[100] ^= 1;
    let key = Path::from(format!("items/{id}/00000000"));
    s.store
        .put(&key, PutPayload::from(other.clone()))
        .await
        .unwrap();

    // The chunk is checked before it is sent.
    let got = s
        .call("GET", &format!("/api/items/{id}/content"), "vic", None)
        .await;
    assert_ne!(got.body, other);
    assert!(got.body.is_empty());

    // Rewriting the chunk list too does not help: the root is in the log.
    let hash = leaf_hash(&other);
    s.sql
        .execute(
            "UPDATE chunks SET hash = $1 WHERE item_id = $2",
            &[&hash.as_slice(), &id],
        )
        .await
        .unwrap();
    let got = s
        .call("GET", &format!("/api/items/{id}/content"), "vic", None)
        .await;
    assert_eq!(got.status, StatusCode::INTERNAL_SERVER_ERROR);

    // And a bundle handed over with the other file fails offline.
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", &data).await;
    let (bundle, mut files) = s.export("c1", &[&id]).await;
    files.insert(id, other);
    assert_eq!(
        check(&bundle, &files, None)
            .failed()
            .into_iter()
            .collect::<Vec<_>>(),
        ["content.match"]
    );
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_operator_cuts_the_end_of_the_log() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", b"evidence").await;
    s.call("GET", &format!("/api/items/{id}/content"), "vic", None)
        .await;
    let seen = s.call("GET", "/api/log/checkpoint", "vic", None).await;
    let seen = String::from_utf8(seen.body.to_vec()).unwrap();

    operator(&s, "DELETE FROM log WHERE seq = (SELECT max(seq) FROM log)").await;
    // The service compares with the checkpoint it keeps outside the database.
    assert!(restart(&s).await.is_err());
    // Removing that file as well is refused too, unless someone starts the service on purpose without it.
    std::fs::remove_file(&s.anchor).unwrap();
    assert!(restart(&s).await.is_err());
    let settings = config(&s.database_url, s.store.clone(), s.anchor.clone());
    let app = App::new(custody_server::Config {
        accept_missing_checkpoint: true,
        ..settings
    })
    .await
    .unwrap();
    let cut = Service {
        router: custody_server::router(app.clone()),
        app,
        ..s
    };
    let log = cut.full_log().await;
    // ... nor by the shortened log on its own. A checkpoint held by someone else finds it.
    // (Reading the log added one entry, so the sizes match again and the trees differ.)
    assert!(check(&log, &Default::default(), None).ok());
    assert!(check(&log, &Default::default(), Some(&seen))
        .failed()
        .contains("seen.consistent"));
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn two_people_are_shown_different_logs() {
    let (one, two) = (service().await, service().await);
    one.case("c1").await;
    two.case("c2").await;
    let shown_to_one = one.full_log().await;
    let shown_to_two = two.full_log().await;
    // Each is consistent alone.
    assert!(check(&shown_to_one, &Default::default(), None).ok());
    assert!(check(&shown_to_two, &Default::default(), None).ok());
    // Comparing checkpoints shows the fork.
    let report = check(
        &shown_to_one,
        &Default::default(),
        Some(&shown_to_two.checkpoint),
    );
    assert!(
        report.failed().contains("seen.consistent"),
        "{:?}",
        report.findings
    );
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn an_upload_is_replayed() {
    let s = service().await;
    s.case("c1").await;
    let location = s
        .create_upload("c1", "olga", 8)
        .await
        .header("location")
        .to_string();
    assert_eq!(
        s.patch(&location, "olga", 0, Body::from("evidence"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let before = s.full_log().await.entries.len();
    for offset in [0, 8] {
        assert_eq!(
            s.patch(&location, "olga", offset, Body::from("evidence"))
                .await
                .status,
            StatusCode::CONFLICT
        );
    }
    // Only the read of the log above was added.
    assert_eq!(s.full_log().await.entries.len(), before + 1);
    // Someone else cannot continue or inspect another person's upload.
    assert_eq!(
        s.patch(&location, "sam", 8, Body::empty()).await.status,
        StatusCode::NOT_FOUND
    );
}

/// Uploads a file, then lets `before` change the database, then has the records office delete it.
async fn delete_after(before: &str) -> std::collections::BTreeSet<&'static str> {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", b"evidence").await;
    if before.contains("hold_reason") {
        let reason = Some(serde_json::json!({ "reason": "pending trial" }));
        assert_eq!(
            s.call("PUT", &format!("/api/items/{id}/hold"), "rita", reason)
                .await
                .status,
            StatusCode::NO_CONTENT
        );
    }
    s.sql.batch_execute(before).await.unwrap();
    let reason = Some(serde_json::json!({ "reason": "tidying up" }));
    assert_eq!(
        s.call("DELETE", &format!("/api/items/{id}"), "rita", reason)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    check(&s.full_log().await, &Default::default(), None).failed()
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_operator_lifts_a_hold_or_the_retention_in_the_database() {
    let found =
        delete_after("UPDATE items SET hold_reason = NULL, retain_until = '2020-01-01T00:00:00Z'")
            .await;
    assert!(
        found.contains("history.hold") && found.contains("history.retention"),
        "{found:?}"
    );
    let found = delete_after("UPDATE items SET retain_until = '2020-01-01T00:00:00Z'").await;
    assert_eq!(found.into_iter().collect::<Vec<_>>(), ["history.retention"]);
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_operator_slips_an_account_into_a_case() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", b"evidence").await;
    s.sql
        .batch_execute("INSERT INTO members VALUES ('c1', 'mallory', 'viewer')")
        .await
        .unwrap();
    let got = s
        .call("GET", &format!("/api/items/{id}/content"), "mallory", None)
        .await;
    // The service believes its database and serves the file. The read is logged all the same.
    assert_eq!(got.status, StatusCode::OK);
    assert!(check(&s.full_log().await, &Default::default(), None)
        .failed()
        .contains("history.access"));
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn not_found_the_operator_rewrites_everything_with_the_log_key() {
    // Whoever holds the key and the server can start an empty log and record what they like.
    // Only a checkpoint that someone else kept shows it.
    let (real, rewritten) = (service().await, service().await);
    real.case("c1").await;
    real.upload("c1", b"what the camera saw").await;
    rewritten.case("c1").await;
    rewritten.upload("c1", b"what suits the operator").await;
    let kept = real.full_log().await.checkpoint;
    let forged = rewritten.full_log().await;
    assert!(check(&forged, &Default::default(), None).ok());
    assert!(!check(&forged, &Default::default(), Some(&kept)).ok());
}
