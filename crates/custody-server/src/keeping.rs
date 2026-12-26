//! Retention, legal hold and deletion. Deleting removes the file and leaves the history,
//! so that what is missing is named, dated and signed for.

use crate::auth::Principal;
use crate::error::{Error, Result};
use crate::ledger::{now, Draft};
use crate::policy::{allows, Action};
use crate::App;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use custody_core::entry::Event;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

/// The same form as log times (UTC, whole seconds), so that the two compare as text.
fn utc(text: &str) -> Option<String> {
    let t = OffsetDateTime::parse(text, &Rfc3339)
        .ok()?
        .to_offset(time::UtcOffset::UTC);
    t.replace_nanosecond(0).ok()?.format(&Rfc3339).ok()
}

/// When a file received at `from` may be deleted under a schedule of `days`.
pub fn until(from: &str, days: Option<u32>) -> Option<String> {
    let t = OffsetDateTime::parse(from, &Rfc3339).ok()?;
    t.checked_add(Duration::days(days?.into()))?
        .format(&Rfc3339)
        .ok()
}

#[derive(Deserialize)]
pub struct Reason {
    reason: String,
}

impl Reason {
    fn checked(self) -> Result<String> {
        match self.reason.trim() {
            "" => Err(Error::BadRequest("a reason is required")),
            r if r.len() > 500 => Err(Error::BadRequest("the reason is too long")),
            r => Ok(r.to_string()),
        }
    }
}

pub async fn hold_case(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(r): Json<Reason>,
) -> Result<StatusCode> {
    app.authorize(&who, &id, None, Action::SetHold).await?;
    set_hold(&app, &who, &id, None, r.checked()?, true).await
}

pub async fn release_case(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(r): Json<Reason>,
) -> Result<StatusCode> {
    app.authorize(&who, &id, None, Action::SetHold).await?;
    set_hold(&app, &who, &id, None, r.checked()?, false).await
}

pub async fn hold_item(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(r): Json<Reason>,
) -> Result<StatusCode> {
    let item = app.item(&who, &id, Action::SetHold).await?;
    set_hold(&app, &who, &item.case, Some(&id), r.checked()?, true).await
}

pub async fn release_item(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(r): Json<Reason>,
) -> Result<StatusCode> {
    let item = app.item(&who, &id, Action::SetHold).await?;
    set_hold(&app, &who, &item.case, Some(&id), r.checked()?, false).await
}

async fn set_hold(
    app: &App,
    who: &Principal,
    case: &str,
    item: Option<&str>,
    reason: String,
    on: bool,
) -> Result<StatusCode> {
    let (table, id) = match item {
        Some(item) => ("items", item),
        None => ("cases", case),
    };
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let value = on.then_some(&reason);
    let was = if on { "IS NULL" } else { "IS NOT NULL" };
    let changed = tx
        .execute(
            &format!("UPDATE {table} SET hold_reason = $2 WHERE id = $1 AND hold_reason {was}"),
            &[&id, &value],
        )
        .await?;
    if changed == 0 {
        return Err(Error::Conflict(if on {
            "already on hold"
        } else {
            "not on hold"
        }));
    }
    let event = if on {
        Event::HoldSet { reason }
    } else {
        Event::HoldReleased { reason }
    };
    log.record(
        &tx,
        Draft {
            actor: who.user.clone(),
            case: case.into(),
            item: item.map(Into::into),
            event,
        },
    )
    .await?;
    log.commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct NewRetention {
    /// Absent or null: keep until someone decides otherwise.
    until: Option<String>,
    reason: String,
}

pub async fn set_retention(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(new): Json<NewRetention>,
) -> Result<StatusCode> {
    let item = app.item(&who, &id, Action::SetRetention).await?;
    let reason = Reason { reason: new.reason }.checked()?;
    let until = match new.until {
        Some(text) => Some(utc(&text).ok_or(Error::BadRequest("until is an RFC 3339 time"))?),
        None => None,
    };
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    let changed = tx
        .execute(
            "UPDATE items SET retain_until = $2 WHERE id = $1 AND deleted_at IS NULL",
            &[&id, &until],
        )
        .await?;
    if changed == 0 {
        return Err(Error::Conflict("the item is deleted"));
    }
    let event = Event::RetentionSet {
        policy: reason,
        until,
    };
    log.record(
        &tx,
        Draft {
            actor: who.user.clone(),
            case: item.case,
            item: Some(id),
            event,
        },
    )
    .await?;
    log.commit(tx).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Files whose retention has run out and that nothing holds. A person still has to delete each.
pub async fn due(State(app): State<Arc<App>>, who: Principal) -> Result<Json<Value>> {
    if !allows(&who.roles, None, Action::Delete) {
        return Err(Error::Forbidden);
    }
    let db = app.db.get().await?;
    let rows = db
        .query(
            "SELECT i.id, i.case_id, i.retain_until FROM items i JOIN cases c ON c.id = i.case_id \
             WHERE i.deleted_at IS NULL AND i.hold_reason IS NULL AND c.hold_reason IS NULL AND i.retain_until <= $1 \
             ORDER BY i.retain_until, i.id",
            &[&now()],
        )
        .await?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| json!({ "id": r.get::<_, String>(0), "case": r.get::<_, String>(1), "retain_until": r.get::<_, String>(2) }))
        .collect();
    Ok(Json(json!(list)))
}

pub async fn delete(
    State(app): State<Arc<App>>,
    who: Principal,
    Path(id): Path<String>,
    Json(r): Json<Reason>,
) -> Result<StatusCode> {
    let item = app.item(&who, &id, Action::Delete).await?;
    let reason = r.checked()?;
    let mut db = app.db.get().await?;
    let mut log = app.ledger.writer(&db).await?;
    let tx = log.transaction(&mut db).await?;
    // Read again under the write lock: a hold set a moment ago must win.
    let row = tx
        .query_one(
            "SELECT i.deleted_at, i.hold_reason, c.hold_reason, i.retain_until, i.root \
             FROM items i JOIN cases c ON c.id = i.case_id WHERE i.id = $1",
            &[&id],
        )
        .await?;
    if row.get::<_, Option<String>>(0).is_some() {
        return Err(Error::Conflict("already deleted"));
    }
    if row.get::<_, Option<String>>(1).is_some() || row.get::<_, Option<String>>(2).is_some() {
        return Err(Error::Conflict("on legal hold"));
    }
    let time = now();
    if row
        .get::<_, Option<String>>(3)
        .is_none_or(|until| until > time)
    {
        return Err(Error::Conflict("retention has not run out"));
    }
    let root: String = row.get(4);
    tx.execute(
        "UPDATE items SET deleted_at = $2 WHERE id = $1",
        &[&id, &time],
    )
    .await?;
    // Areas found in a deleted video say where people stood in it, and a transcript says what
    // they said.
    for table in ["regions", "transcripts"] {
        let delete = format!("DELETE FROM {table} WHERE item_id = $1");
        tx.execute(&delete, &[&id]).await?;
    }
    log.record(
        &tx,
        Draft {
            actor: who.user.clone(),
            case: item.case,
            item: Some(id.clone()),
            event: Event::Deleted { reason, root },
        },
    )
    .await?;
    log.commit(tx).await?;
    drop(log);
    app.purge(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

impl App {
    /// Removes the chunks of a deleted item. Also run at start, to finish a deletion cut short.
    pub async fn purge(&self, id: &str) -> Result<()> {
        let db = self.db.get().await?;
        let row = db
            .query_one(
                "SELECT size FROM items WHERE id = $1 AND deleted_at IS NOT NULL",
                &[&id],
            )
            .await?;
        let count = (row.get::<_, i64>(0) as u64).div_ceil(crate::store::CHUNK);
        self.chunks.delete(id, count).await?;
        self.delete_derived(id).await?;
        db.execute("DELETE FROM chunks WHERE item_id = $1", &[&id])
            .await?;
        Ok(())
    }

    pub async fn purge_unfinished(&self) -> Result<()> {
        let db = self.db.get().await?;
        let rows = db
            .query("SELECT DISTINCT c.item_id FROM chunks c JOIN items i ON i.id = c.item_id WHERE i.deleted_at IS NOT NULL", &[])
            .await?;
        drop(db);
        for row in rows {
            self.purge(row.get(0)).await?;
        }
        Ok(())
    }
}
