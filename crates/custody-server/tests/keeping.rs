mod common;

use axum::http::StatusCode;
use common::*;
use object_store::{path::Path, ObjectStore};
use serde_json::{json, Value};

fn reason() -> Option<Value> {
    Some(json!({ "reason": "court order 12" }))
}

#[tokio::test]
#[ignore = "needs Postgres"]
async fn deletion_waits_for_retention_and_hold_then_leaves_a_signed_gap() {
    let s = service().await;
    s.case("c1").await;
    let id = s.upload("c1", b"evidence").await;
    let item = format!("/api/items/{id}");
    let delete = |user: &'static str| {
        let (s, item) = (&s, item.clone());
        async move { s.call("DELETE", &item, user, reason()).await.status }
    };

    assert_eq!(delete("sam").await, StatusCode::FORBIDDEN);
    assert_eq!(
        delete("rita").await,
        StatusCode::CONFLICT,
        "90 days have not passed"
    );
    let past = json!({ "until": "2020-01-01T00:00:00+07:00", "reason": "expunged by order" });
    let path = format!("{item}/retention");
    assert_eq!(
        s.call("PUT", &path, "sam", Some(past.clone())).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.call("PUT", &path, "rita", Some(past)).await.status,
        StatusCode::NO_CONTENT
    );

    for hold in ["/api/cases/c1/hold".to_string(), format!("{item}/hold")] {
        assert_eq!(
            s.call("PUT", &hold, "rita", reason()).await.status,
            StatusCode::NO_CONTENT
        );
        assert_eq!(delete("rita").await, StatusCode::CONFLICT, "{hold}");
        assert_eq!(
            s.call("GET", "/api/retention/due", "rita", None)
                .await
                .json(),
            json!([])
        );
        assert_eq!(
            s.call("DELETE", &hold, "rita", reason()).await.status,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        s.call("GET", "/api/retention/due", "rita", None)
            .await
            .json()[0]["id"],
        id.as_str()
    );
    assert_eq!(delete("rita").await, StatusCode::NO_CONTENT);
    assert_eq!(delete("rita").await, StatusCode::CONFLICT);

    // The content is gone from the store; the history and the case still name it.
    assert!(s
        .store
        .get(&Path::from(format!("items/{id}/00000000")))
        .await
        .is_err());
    assert_eq!(
        s.call("GET", &format!("{item}/content"), "vic", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Nothing worked out from the video is served either, not even a row left behind.
    s.sql
        .execute(
            "INSERT INTO transcripts (item_id, words) VALUES ($1, '[]')",
            &[&id],
        )
        .await
        .unwrap();
    for kind in ["transcript", "regions"] {
        let path = format!("{item}/{kind}");
        let status = s.call("GET", &path, "vic", None).await.status;
        assert_eq!(status, StatusCode::NOT_FOUND, "{kind}");
    }
    let areas = Some(json!({ "tracks": [] }));
    let path = format!("{item}/regions");
    let status = s.call("PUT", &path, "olga", areas).await.status;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (bundle, files) = s.export("c1", &[&id]).await;
    assert!(files.is_empty());
    let report = check(&bundle, &files, None);
    assert!(report.ok(), "{:?}", report.findings);
    assert!(report.findings.iter().any(|f| f.check == "content.deleted"));
    assert!(check(&s.full_log().await, &files, None).ok());
}
