//! Several instances of the service on one database. What one process could guard with a mutex
//! is guarded here by advisory locks of Postgres, which it lets go of when a holder dies.

use crate::error::{Error, Result};
use crate::App;
use deadpool_postgres::{Object, Transaction};

/// One writer of the log at a time.
pub const LOG: i64 = 0x0063_7573_746f_6401;
/// One instance shows the witnesses a tree at a time, so none of them is shown an older one.
pub const WITNESSES: i64 = 0x0063_7573_746f_6402;
/// One instance creates the tables at a time.
pub const SCHEMA: i64 = 0x0063_7573_746f_6403;
/// The first half of the two-part lock each living instance holds on itself.
const INSTANCE: i32 = 0x6375_7374;

/// A transaction that holds `lock` until it ends. One left idle for long, by a process that
/// hangs, is ended by the database so that others are not held up.
pub async fn hold<'c>(db: &'c mut Object, lock: i64) -> Result<Transaction<'c>> {
    let tx = db.transaction().await?;
    tx.batch_execute("SET LOCAL idle_in_transaction_session_timeout = '60s'")
        .await?;
    tx.execute("SELECT pg_advisory_xact_lock($1)", &[&lock])
        .await?;
    Ok(tx)
}

/// Says that this instance is alive for as long as the returned connection is open.
pub async fn announce(db: Object, instance: &str) -> Result<deadpool_postgres::ClientWrapper> {
    let db = Object::take(db);
    db.execute(
        "SELECT pg_advisory_lock($1, hashtext($2))",
        &[&INSTANCE, &instance],
    )
    .await?;
    Ok(db)
}

impl App {
    /// True when nothing holds the lock an instance keeps while it lives.
    async fn gone(&self, instance: &str) -> Result<bool> {
        if instance == self.instance {
            return Ok(false);
        }
        let db = self.db.get().await?;
        let free: bool = db
            .query_one(
                "SELECT pg_try_advisory_lock($1, hashtext($2))",
                &[&INSTANCE, &instance],
            )
            .await?
            .get(0);
        if free {
            db.execute(
                "SELECT pg_advisory_unlock($1, hashtext($2))",
                &[&INSTANCE, &instance],
            )
            .await?;
        }
        Ok(free)
    }

    /// Marks as failed the work of instances that died with it unfinished.
    pub async fn fail_abandoned_jobs(&self) -> Result<()> {
        let db = self.db.get().await?;
        let owners = db
            .query(
                "SELECT DISTINCT instance FROM jobs WHERE status IN ('queued', 'running')",
                &[],
            )
            .await?;
        drop(db);
        for row in owners {
            let owner: Option<String> = row.get(0);
            let dead = match &owner {
                Some(instance) => self.gone(instance).await?,
                None => true,
            };
            if dead {
                let db = self.db.get().await?;
                db.execute(
                    "UPDATE jobs SET status = 'failed', error = 'the service stopped' \
                     WHERE status IN ('queued', 'running') AND instance IS NOT DISTINCT FROM $1",
                    &[&owner],
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Makes this instance the only one writing to an upload, or says that another is.
    pub(crate) async fn claim_upload(&self, id: &str) -> Result<()> {
        let claim = "UPDATE uploads SET writer = $2 WHERE id = $1 AND (writer IS NULL OR writer = $2 OR writer = $3)";
        let db = self.db.get().await?;
        let nobody: Option<&str> = None;
        if db.execute(claim, &[&id, &self.instance, &nobody]).await? == 1 {
            return Ok(());
        }
        let holder: Option<String> = db
            .query_opt("SELECT writer FROM uploads WHERE id = $1", &[&id])
            .await?
            .ok_or(Error::NotFound)?
            .get(0);
        drop(db);
        match holder {
            // Its writer died; take over, unless a third instance just did.
            Some(other) if self.gone(&other).await? => {
                let db = self.db.get().await?;
                match db.execute(claim, &[&id, &self.instance, &other]).await? {
                    1 => Ok(()),
                    _ => Err(Error::Locked),
                }
            }
            _ => Err(Error::Locked),
        }
    }

    pub(crate) async fn release_upload(&self, id: &str) -> Result<()> {
        let db = self.db.get().await?;
        db.execute(
            "UPDATE uploads SET writer = NULL WHERE id = $1 AND writer = $2",
            &[&id, &self.instance],
        )
        .await?;
        Ok(())
    }
}
