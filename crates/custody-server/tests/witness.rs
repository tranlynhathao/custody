//! A log rebuilt by whoever holds its key passes every check that key can answer. The witness,
//! with its own key and its own memory, is what notices.

mod common;

use axum::http::StatusCode;
use common::*;
use custody_core::bundle::{chunk_sizes, verify, Bundle, Options, Report};
use custody_core::content::digest;
use custody_core::note::Cosigner;
use custody_witness::{router, Witness};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A witness of the test log, listening on this machine.
async fn witness() -> (String, String) {
    witness_named("witness.example/w1", [5; 32]).await
}

async fn second_witness() -> (String, String) {
    witness_named("witness.example/w2", [6; 32]).await
}

async fn witness_named(name: &str, seed: [u8; 32]) -> (String, String) {
    let folder = std::env::temp_dir().join(format!("custody-witness-{}", custody_server::new_id()));
    let signer = Cosigner::new(name, seed).unwrap();
    let key = signer.verifier().encode();
    let witness = Witness::new(signer, vec![signer_key()], folder).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router(Arc::new(witness))).await });
    (url, key)
}

fn signer_key() -> custody_core::note::VerifierKey {
    signer().verifier()
}

fn read(bundle: &Bundle, witnesses: &[String]) -> Report {
    read_with(bundle, &Default::default(), witnesses, None)
}

fn read_with(
    bundle: &Bundle,
    files: &BTreeMap<String, Vec<u8>>,
    witnesses: &[String],
    quorum: Option<usize>,
) -> Report {
    let key = signer_key().encode();
    let sizes = chunk_sizes(bundle);
    let contents = files
        .iter()
        .map(|(id, data)| (id.clone(), digest(data, sizes[id]).unwrap()))
        .collect();
    verify(
        bundle,
        &contents,
        &Options {
            pinned_key: Some(&key),
            witnesses,
            quorum,
            ..Default::default()
        },
    )
}

/// Lets `people` into the case, then returns the whole log as an auditor gets it.
async fn history(s: &Service, people: &[&str]) -> Bundle {
    for who in people {
        let path = format!("/api/cases/c1/members/{who}");
        s.call("PUT", &path, "sam", Some(json!({ "role": "viewer" })))
            .await;
    }
    s.full_log().await
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn a_rebuilt_log_is_not_cosigned() {
    let (url, key) = witness().await;
    let keys = vec![key.clone()];
    let with = || vec![(url.clone(), key.clone())];

    let honest = service_with(with()).await;
    honest.case("c1").await;
    let first = history(&honest, &["ann", "bea", "cal"]).await;
    let report = read(&first, &keys);
    assert!(report.ok(), "{:?}", report.findings);

    // The key holder throws the log away and writes another, without one of the grants: once
    // shorter than what the witness saw, once longer.
    for people in [
        &["ann"][..],
        &["ann", "cal", "dee", "eve", "fay", "gus"][..],
    ] {
        let rebuilt = service_with(with()).await;
        rebuilt.case("c1").await;
        let forged = history(&rebuilt, people).await;
        // Signed with the real key, so without a witness nothing is wrong with it.
        let report = read(&forged, &[]);
        assert!(report.ok(), "{:?}", report.findings);
        assert_eq!(
            read(&forged, &keys)
                .failed()
                .into_iter()
                .collect::<Vec<_>>(),
            ["checkpoint.witnessed"],
            "with {} people",
            people.len()
        );
    }

    // The honest log goes on being cosigned.
    let later = history(&honest, &["hal", "ivy", "jan", "kim", "lee", "max", "nan"]).await;
    let report = read(&later, &keys);
    assert!(report.ok(), "{:?}", report.findings);
}

/// A witness that does not answer.
fn absent(n: u8) -> (String, String) {
    let signer = Cosigner::new(&format!("witness.example/away{n}"), [n; 32]).unwrap();
    ("http://127.0.0.1:9".into(), signer.verifier().encode())
}

/// Nothing shows the witness the log in these tests except what the request itself does, so this
/// is the stretch after the last periodic round: lines only the service has seen.
#[tokio::test]
#[ignore = "needs Postgres"]
async fn an_export_is_cosigned_over_lines_no_witness_had_seen() {
    let (url, key) = witness().await;
    let s = service_with(vec![(url, key.clone())]).await;
    s.case("c1").await;
    let id = s.upload("c1", &footage(3000)).await;
    let (bundle, files) = s.export("c1", &[&id]).await;
    let report = read_with(&bundle, &files, &[key], None);
    assert!(report.ok(), "{:?}", report.findings);
    assert!(report
        .findings
        .iter()
        .any(|f| f.check == "checkpoint.witnessed"));
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn without_enough_witnesses_nothing_leaves() {
    let s = service_with(vec![absent(1)]).await;
    s.case("c1").await;
    let id = s.upload("c1", &footage(3000)).await;
    let request = json!({ "items": [id], "recipient": "district court" });
    let answer = s
        .call("POST", "/api/cases/c1/exports", "sam", Some(request))
        .await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    let kept: i64 = s
        .sql
        .query_one("SELECT count(*) FROM exports", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(kept, 0);
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn two_witnesses_of_three_are_enough_when_two_are_asked_for() {
    let (first, second) = (witness().await, second_witness().await);
    let keys = vec![first.1.clone(), second.1.clone(), absent(3).1];
    let s = service_needing(vec![first, second, absent(3)], Some(2)).await;
    s.case("c1").await;
    let id = s.upload("c1", &footage(3000)).await;
    let (bundle, files) = s.export("c1", &[&id]).await;
    let report = read_with(&bundle, &files, &keys, Some(2));
    assert!(report.ok(), "{:?}", report.findings);
    // The same bundle, read by someone who wants all three, or three of them.
    for quorum in [None, Some(3)] {
        let report = read_with(&bundle, &files, &keys, quorum);
        assert_eq!(
            report.failed().into_iter().collect::<Vec<_>>(),
            ["checkpoint.witnessed"],
            "{quorum:?}"
        );
    }
}

/// More readers at once than the service has database connections, all of them needing the
/// witness's turn.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres"]
async fn many_readers_of_history_do_not_use_up_the_connections() {
    let (url, key) = witness().await;
    let s = Arc::new(service_with(vec![(url, key)]).await);
    s.case("c1").await;
    let id = s.upload("c1", &footage(3000)).await;
    let readers: Vec<_> = (0..60)
        .map(|_| {
            let (s, path) = (s.clone(), format!("/api/items/{id}"));
            tokio::spawn(async move { s.call("GET", &path, "olga", None).await.status })
        })
        .collect();
    for reader in readers {
        let answered = tokio::time::timeout(std::time::Duration::from_secs(20), reader).await;
        assert_eq!(answered.expect("no reader hangs").unwrap(), StatusCode::OK);
    }
}
