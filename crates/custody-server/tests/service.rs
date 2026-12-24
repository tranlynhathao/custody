mod common;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use common::*;
use custody_server::auth::DevIssuer;
use serde_json::json;

const LEN: usize = (2 << 20) + 12_345;

#[tokio::test]
#[ignore = "needs Postgres"]
async fn an_upload_continues_after_the_line_breaks_and_verifies_after_export() {
    let s = service().await;
    s.case("c1").await;
    let data = footage(LEN);
    let location = s
        .create_upload("c1", "olga", data.len())
        .await
        .header("location")
        .to_string();

    // The connection drops in the middle of the second chunk.
    let cut = (1 << 20) + 500;
    let pieces: Vec<std::io::Result<Bytes>> = vec![
        Ok(Bytes::copy_from_slice(&data[..700_000])),
        Ok(Bytes::copy_from_slice(&data[700_000..cut])),
        Err(std::io::Error::other("line broke")),
    ];
    let first = s
        .patch(
            &location,
            "olga",
            0,
            Body::from_stream(futures::stream::iter(pieces)),
        )
        .await;
    assert_eq!(
        (first.status, first.header("upload-offset")),
        (StatusCode::NO_CONTENT, cut.to_string().as_str())
    );

    let head =
        Request::head(&location).header("authorization", format!("Bearer {}", token("olga", &[])));
    let head = s.send(head.body(Body::empty()).unwrap()).await;
    assert_eq!(head.header("upload-offset"), cut.to_string());

    assert_eq!(
        s.patch(&location, "olga", 0, Body::from(data.clone()))
            .await
            .status,
        StatusCode::CONFLICT
    );
    let rest = s
        .patch(&location, "olga", cut, Body::from(data[cut..].to_vec()))
        .await;
    assert_eq!(rest.status, StatusCode::NO_CONTENT);

    let id = location.rsplit('/').next().unwrap();
    let got = s
        .call("GET", &format!("/api/items/{id}/content"), "vic", None)
        .await;
    assert!(got.status == StatusCode::OK && got.body == data);

    let range = Request::get(format!("/api/items/{id}/content"))
        .header("authorization", format!("Bearer {}", token("vic", &[])))
        .header("range", "bytes=1048570-1048590");
    let part = s.send(range.body(Body::empty()).unwrap()).await;
    assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.body[..], data[1_048_570..=1_048_590]);

    let (bundle, files) = s.export("c1", &[id]).await;
    let report = check(&bundle, &files, None);
    assert!(report.ok(), "{:?}", report.findings);
    assert_eq!(files[id], data);
    let history = s
        .call("GET", &format!("/api/items/{id}"), "audrey", None)
        .await
        .json();
    let events: Vec<&str> = history["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["entry"]["event"]["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        events,
        [
            "received",
            "retention_set",
            "viewed",
            "viewed",
            "exported",
            "viewed",
            "viewed"
        ]
    );

    let log = s.full_log().await;
    let report = check(&log, &Default::default(), None);
    assert!(report.ok(), "{:?}", report.findings);
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn each_person_reaches_only_what_their_role_allows() {
    let s = service().await;
    s.case("c1").await;
    s.case("c2").await;
    let id = s.upload("c1", b"evidence").await;
    let content = format!("/api/items/{id}/content");

    // A member of no case, a viewer, an auditor and the records office.
    assert_eq!(
        s.call("GET", &content, "mallory", None).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.call("GET", "/api/cases/c1", "mallory", None).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.create_upload("c1", "vic", 3).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call("GET", &content, "audrey", None).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call("GET", &content, "rita", None).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call("GET", &format!("/api/items/{id}"), "audrey", None)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        s.call("GET", "/api/log/bundle", "sam", None).await.status,
        StatusCode::FORBIDDEN
    );
    let export = json!({ "items": [id], "recipient": "x" });
    assert_eq!(
        s.call(
            "POST",
            "/api/cases/c1/exports",
            "olga",
            Some(export.clone())
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    // An item cannot be exported through another case.
    assert_eq!(
        s.call("POST", "/api/cases/c2/exports", "sam", Some(export))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let new = json!({ "id": "c3", "kind": "traffic", "title": "t" });
    assert_eq!(
        s.call("POST", "/api/cases", "olga", Some(new)).await.status,
        StatusCode::FORBIDDEN
    );

    // Access that is taken away stops at once, and the refusals are in the log.
    assert_eq!(
        s.call("DELETE", "/api/cases/c1/members/vic", "sam", None)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.call("GET", &content, "vic", None).await.status,
        StatusCode::NOT_FOUND
    );
    let log = s.full_log().await;
    let denied = |user: &str| {
        log.entries
            .iter()
            .any(|e| e.data.contains("\"type\":\"denied\"") && e.data.contains(user))
    };
    assert!(denied("mallory") && denied("vic"));
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn only_tokens_of_the_issuer_are_accepted() {
    let s = service().await;
    let ask = |token: String| {
        Request::get("/api/me")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        s.send(ask(token("sam", &["supervisor"]))).await.status,
        StatusCode::OK
    );
    assert_eq!(
        s.send(ask(ISSUER.token("sam", &[], -120).unwrap()))
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let forged = DevIssuer { seed: [4; 32] }
        .token("sam", &["supervisor"], 3600)
        .unwrap();
    assert_eq!(s.send(ask(forged)).await.status, StatusCode::UNAUTHORIZED);
    let unsigned = "eyJhbGciOiJub25lIiwia2lkIjoiZGV2In0.eyJzdWIiOiJzYW0ifQ.";
    assert_eq!(
        s.send(ask(unsigned.into())).await.status,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn the_client_is_served_with_a_content_policy() {
    let s = service().await;
    for path in ["/", "/app.js", "/app.css", "/verify.js"] {
        let got = s
            .send(Request::get(path).body(Body::empty()).unwrap())
            .await;
        assert_eq!(got.status, StatusCode::OK, "{path}");
        assert!(
            got.header("content-security-policy")
                .starts_with("default-src 'self'"),
            "{path}"
        );
    }
}
