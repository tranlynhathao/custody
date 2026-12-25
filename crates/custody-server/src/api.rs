//! Cases, items and file content. Reading is an action like any other and goes into the log.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::ledger::Draft;
use crate::policy::{Action, CaseRole};
use crate::App;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use custody_core::bundle::valid_id;
use custody_core::entry::{Entry, Event};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Arc;

pub async fn me(who: Principal) -> Json<Principal> {
    Json(who)
}

#[derive(Deserialize)]
pub struct NewCase {
    id: String,
    kind: String,
    title: String,
}

pub async fn open_case(
    State(app): State<Arc<App>>,
    who: Principal,
    Json(new): Json<NewCase>,
) -> Result<StatusCode> {
    if !crate::policy::allows(&who.roles, None, Action::OpenCase) {
        return Err(Error::Forbidden);
    }
    if !valid_id(&new.id) || new.title.len() > 200 {
        return Err(Error::BadRequest(
            "a case needs an id of letters, digits, - or _, and a title of at most 200 bytes",
        ));
    }
    if app.retention.days(&new.kind).is_none() {
        return Err(Error::BadRequest("unknown kind of case"));
    }
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let added = tx
        .execute(
            "INSERT INTO cases (id, kind, title) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            &[&new.id, &new.kind, &new.title],
        )
        .await?;
    if added == 0 {
        return Err(Error::Conflict("that case exists"));
    }
    tx.execute(
        "INSERT INTO members (case_id, user_id, role) VALUES ($1, $2, 'lead')",
        &[&new.id, &who.user],
    )
    .await?;
    let draft = |event| Draft {
        actor: who.user.clone(),
        case: new.id.clone(),
        item: None,
        event,
    };
    log.record(
        &tx,
        draft(Event::CaseOpened {
            kind: new.kind.clone(),
            title: new.title.clone(),
        }),
    )
    .await?;
    log.record(
        &tx,
        draft(Event::AccessGranted {
            user: who.user.clone(),
            role: "lead".into(),
        }),
    )
    .await?;
    log.commit(tx).await?;
    Ok(StatusCode::CREATED)
}

/// Identifiers only: anything that says what a case is about is read through [`case`] and logged.
pub async fn cases(State(app): State<Arc<App>>, who: Principal) -> Result<Json<Value>> {
    let db = app.db.get().await?;
    let all = who.roles.iter().any(|r| {
        matches!(
            r,
            crate::policy::Global::Auditor | crate::policy::Global::Records
        )
    });
    let rows = db
        .query(
            "SELECT c.id, c.kind, m.role FROM cases c LEFT JOIN members m ON m.case_id = c.id AND m.user_id = $1 \
             WHERE $2 OR m.role IS NOT NULL ORDER BY c.id",
            &[&who.user, &all],
        )
        .await?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| json!({ "id": r.get::<_, String>(0), "kind": r.get::<_, String>(1), "role": r.get::<_, Option<String>>(2) }))
        .collect();
    Ok(Json(json!(list)))
}

#[derive(Serialize)]
pub struct Item {
    pub id: String,
    pub case: String,
    pub name: String,
    pub media_type: String,
    pub size: u64,
    pub root: String,
    pub source_item: Option<String>,
    pub created_at: String,
    pub hold_reason: Option<String>,
    pub retain_until: Option<String>,
    pub deleted_at: Option<String>,
}

pub const ITEM_COLUMNS: &str =
    "id, case_id, name, media_type, size, root, source_item, created_at, hold_reason, retain_until, deleted_at";

impl Item {
    pub fn from_row(r: &tokio_postgres::Row) -> Self {
        Self {
            id: r.get(0),
            case: r.get(1),
            name: r.get(2),
            media_type: r.get(3),
            size: r.get::<_, i64>(4) as u64,
            root: r.get(5),
            source_item: r.get(6),
            created_at: r.get(7),
            hold_reason: r.get(8),
            retain_until: r.get(9),
            deleted_at: r.get(10),
        }
    }
}

pub async fn case(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let role = app.authorize(&who, &id, None, Action::ViewCase).await?;
    app.record_view(&who, &id, None, "case").await?;
    let db = app.db.get().await?;
    let c = db
        .query_one(
            "SELECT kind, title, hold_reason FROM cases WHERE id = $1",
            &[&id],
        )
        .await?;
    let items = db
        .query(
            &format!("SELECT {ITEM_COLUMNS} FROM items WHERE case_id = $1 ORDER BY created_at, id"),
            &[&id],
        )
        .await?;
    let members = db
        .query(
            "SELECT user_id, role FROM members WHERE case_id = $1 ORDER BY user_id",
            &[&id],
        )
        .await?;
    Ok(Json(json!({
        "id": id,
        "kind": c.get::<_, String>(0),
        "title": c.get::<_, String>(1),
        "hold_reason": c.get::<_, Option<String>>(2),
        "role": role.map(CaseRole::as_str),
        "items": items.iter().map(Item::from_row).collect::<Vec<_>>(),
        "members": members.iter().map(|m| json!({ "user": m.get::<_, String>(0), "role": m.get::<_, String>(1) })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct Member {
    role: CaseRole,
}

pub async fn grant(
    State(app): State<Arc<App>>,
    who: Principal,
    Path((case, user)): Path<(String, String)>,
    Json(member): Json<Member>,
) -> Result<StatusCode> {
    set_member(&app, &who, &case, &user, Some(member.role)).await
}

pub async fn revoke(
    State(app): State<Arc<App>>,
    who: Principal,
    Path((case, user)): Path<(String, String)>,
) -> Result<StatusCode> {
    set_member(&app, &who, &case, &user, None).await
}

async fn set_member(
    app: &App,
    who: &Principal,
    case: &str,
    user: &str,
    role: Option<CaseRole>,
) -> Result<StatusCode> {
    app.authorize(who, case, None, Action::ManageMembers)
        .await?;
    if user.is_empty() || user.len() > 100 {
        return Err(Error::BadRequest("bad user"));
    }
    if user == who.user {
        return Err(Error::Conflict("a lead cannot change their own access"));
    }
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let event = match role {
        Some(role) => {
            tx.execute(
                "INSERT INTO members (case_id, user_id, role) VALUES ($1, $2, $3) \
                 ON CONFLICT (case_id, user_id) DO UPDATE SET role = $3",
                &[&case, &user, &role.as_str()],
            )
            .await?;
            Event::AccessGranted {
                user: user.into(),
                role: role.as_str().into(),
            }
        }
        None => {
            if tx
                .execute(
                    "DELETE FROM members WHERE case_id = $1 AND user_id = $2",
                    &[&case, &user],
                )
                .await?
                == 0
            {
                return Err(Error::NotFound);
            }
            Event::AccessRevoked { user: user.into() }
        }
    };
    log.record(
        &tx,
        Draft {
            actor: who.user.clone(),
            case: case.into(),
            item: None,
            event,
        },
    )
    .await?;
    log.commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Item metadata with its history, each line with the proof that it is in the signed tree.
pub async fn item(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    let item = app.item(&who, &id, Action::ViewHistory).await?;
    app.record_view(&who, &item.case, Some(&id), "history")
        .await?;
    // The turn comes first: a request that waits for it must not be holding a connection that
    // whoever has the turn may need.
    let mut turn = app.witnesses.turn().await;
    let mut held = app.db.get().await?;
    let _others = crate::shared::hold(&mut held, crate::shared::WITNESSES).await?;
    let db = app.db.get().await?;
    let log = app.ledger.writer(&db).await?;
    let size = log.tree().len();
    let rows = db
        .query(
            "SELECT seq, data FROM log WHERE subject = $1 ORDER BY seq",
            &[&id],
        )
        .await?;
    let history: Vec<Value> = rows
        .iter()
        .map(|r| {
            let (seq, data): (i64, String) = (r.get(0), r.get(1));
            let proof = log.tree().inclusion_proof(seq as u64, size).unwrap_or_default();
            json!({ "index": seq, "entry": Entry::decode(&data), "data": data, "proof": custody_core::bundle::encode_proof(&proof) })
        })
        .collect();
    let note = log.checkpoint();
    drop(log);
    let checkpoint = turn.sign(&app.ledger, &note, size).await.0;
    Ok(Json(
        json!({ "item": item, "history": history, "checkpoint": checkpoint }),
    ))
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n`, as a half-open range.
fn range(headers: &HeaderMap, size: u64) -> Option<(u64, u64)> {
    let spec = headers
        .get(header::RANGE)?
        .to_str()
        .ok()?
        .strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    let (from, to) = match (a.parse::<u64>().ok(), b.parse::<u64>().ok()) {
        (Some(a), Some(b)) => (a, b.saturating_add(1).min(size)),
        (Some(a), None) if b.is_empty() => (a, size),
        (None, Some(n)) if a.is_empty() => (size.saturating_sub(n), size),
        _ => return None,
    };
    (from < to).then_some((from, to))
}

pub async fn content(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let item = app.item(&who, &id, Action::ViewContent).await?;
    app.send_content(&who, item, headers).await
}

impl App {
    pub async fn send_content(
        &self,
        who: &Principal,
        item: Item,
        headers: HeaderMap,
    ) -> Result<Response> {
        if item.deleted_at.is_some() {
            return Err(Error::NotFound);
        }
        let hashes = self.checked_hashes(&item.id).await?;
        let requested = range(&headers, item.size);
        let (from, to) = requested.unwrap_or((0, item.size));
        self.record_view(
            who,
            &item.case,
            Some(&item.id),
            &format!("content bytes {from}..{to}"),
        )
        .await?;
        let body = Body::from_stream(self.chunks.read(item.id.clone(), hashes, from, to));
        let mut response = (
            [
                (header::CONTENT_TYPE, item.media_type.clone()),
                (header::CONTENT_LENGTH, (to - from).to_string()),
                (header::ACCEPT_RANGES, "bytes".to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
                // Evidence is untrusted input: a browser must not run it as a page of this site.
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox".to_string(),
                ),
                (header::CONTENT_DISPOSITION, "attachment".to_string()),
            ],
            body,
        )
            .into_response();
        if requested.is_some() {
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
            let value = format!("bytes {from}-{}/{}", to - 1, item.size);
            response
                .headers_mut()
                .insert(header::CONTENT_RANGE, value.parse().expect("digits"));
        }
        Ok(response)
    }
}
