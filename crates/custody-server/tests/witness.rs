//! A log rebuilt by whoever holds its key passes every check that key can answer. The witness,
//! with its own key and its own memory, is what notices.

mod common;

use common::*;
use custody_core::bundle::{verify, Bundle, Options, Report};
use custody_core::note::Cosigner;
use custody_witness::{router, Witness};
use serde_json::json;
use std::sync::Arc;

/// A witness of the test log, listening on this machine.
async fn witness() -> (String, String) {
    let folder = std::env::temp_dir().join(format!("custody-witness-{}", custody_server::new_id()));
    let signer = Cosigner::new("witness.example/w1", [5; 32]).unwrap();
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
    let key = signer_key().encode();
    verify(
        bundle,
        &Default::default(),
        &Options {
            pinned_key: Some(&key),
            witnesses,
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
