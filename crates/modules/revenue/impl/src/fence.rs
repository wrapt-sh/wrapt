//! The purge fence (PL7 Revenue, ADR-0115, plan T3), modelled on Meetings' fence.
//!
//! `revenue.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Revenue
//! write path that runs from a job, a consumer or a route opens its transaction with
//! [`Service::begin_w`](crate::service::Service) (or checks [`ensure_open`]), which reads the row
//! `FOR SHARE`, and writes nothing while it is set: the caller gets
//! [`RevenueError::Disabled`] (a job ends cancelled, a consumer acknowledges the event). The
//! fence is cleared only by [`clear_purge_fence`] / [`clear_purge_fence_before`], which the
//! composition root calls when the plugin is enabled again. The check holds across processes and
//! does not depend on the plugin gate's refresh.
//!
//! Covered (the choke points): the webhook receive, fetch, backfill, mapping, the ledger and the
//! publish steps, the manual overrides, the CRM merge repointing, the archive flush and writer, the
//! dictionary push (its claim and completion transactions are fenced; the purge fails while a
//! push claim stands), the build tick and workflow, the project backfill and every ClickHouse
//! insert path that starts from a fenced transaction (the raw writer's claim and completion transactions
//! are fenced; the purge also reconciles expired claims and fails while one remains; the archive
//! flush's claim, takeover and acknowledgement transactions are fenced, its lease renewal is not
//! (a live holder keeps the purge failing until its put has answered), and the purge fails
//! while an archive flush claim has a live lease). Reads are not fenced. Privacy transactions
//! (erasure and retention expiry) are exempt through [`exempt`].

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_revenue_api::RevenueError;

use crate::SCHEMA;
use crate::service::{RevenueDeps, unavailable};

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "revenue.fence_exempt";

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end).
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    if is_exempt(tx).await? {
        return Ok(false);
    }
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM revenue.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// Marks the caller's transaction as privacy maintenance (C15 erasure, retention expiry): the
/// fence does not stop it, so personal data stays erasable and expirable while a failed purge
/// leaves the plugin in maintenance (ADR-0115). The mark lasts to the end of the transaction and
/// covers every helper the transaction calls; ordinary writers never set it. Such a transaction
/// does not take the fence row `FOR SHARE`, so it does not hold the purge back.
///
/// # Errors
/// A database failure.
pub(crate) async fn exempt(tx: &mut Tx) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config($1, 'on', true)")
        .bind(EXEMPT_SETTING)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn is_exempt(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let on: Option<String> = sqlx::query_scalar("SELECT current_setting($1, true)")
        .bind(EXEMPT_SETTING)
        .fetch_one(&mut **tx)
        .await?;
    Ok(on.as_deref() == Some("on"))
}

/// [`is_set`] as a [`RevenueError`]: `Err(RevenueError::Disabled)` while the fence is set.
///
/// # Errors
/// [`RevenueError::Disabled`] when the fence is set, [`RevenueError::Unavailable`] when the store
/// does not answer.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), RevenueError> {
    if is_set(tx).await.map_err(unavailable)? {
        return Err(RevenueError::Disabled);
    }
    Ok(())
}

/// Sets the fence, stamped with the database clock. Takes the row `FOR UPDATE` first, so it waits
/// for the writers that hold it `FOR SHARE`, and only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the store does not answer.
pub async fn set_purge_fence(deps: &RevenueDeps, cx: &Ctx) -> Result<(), RevenueError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO revenue.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM revenue.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE revenue.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// Clears the purge fence. Idempotent.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(deps: &RevenueDeps, cx: &Ctx) -> Result<(), RevenueError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query("UPDATE revenue.purge_fence SET purging_since = NULL WHERE id")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// [`clear_purge_fence`] for an enable that started at `started`: clears the fence only when it
/// is not set or was set before `started`. A purge that set it after the enable began keeps it,
/// so a delayed enable cannot undo a later purge. Idempotent.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &RevenueDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), RevenueError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE revenue.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// The consumers' `dedupe` (`wrapt_events::dedupe`) with the fence: `Ok(false)`, "nothing to
/// do", while the fence is set, so the consumer acknowledges the event and writes and enqueues
/// nothing. A set fence also means the event is not recorded as processed: a purge deletes the
/// rows it would have written.
///
/// # Errors
/// A database failure.
pub(crate) async fn dedupe(
    tx: &mut Tx,
    consumer: &str,
    event_id: wrapt_events::EventId,
) -> Result<bool, wrapt_events::EventsError> {
    if is_set(tx).await? {
        tracing::info!(
            consumer,
            "a revenue consumer skipped an event: the purge fence is set"
        );
        return Ok(false);
    }
    wrapt_events::dedupe(tx, consumer, event_id).await
}

#[cfg(test)]
mod guard {
    //! A source scan (best effort, no parser): a function that opens a transaction with the
    //! unfenced `begin` and writes Revenue rows (or the graph) must run behind the fence, either
    //! through `begin_w` or an explicit `fence::` check. A new mutation that forgets the fence
    //! fails here. Reads may use `begin`.

    use std::path::{Path, PathBuf};

    const WRITES: [&str; 5] = [
        "INSERT INTO",
        "DELETE FROM",
        "UPDATE revenue.",
        "UPDATE ",
        "register_external_in_project",
    ];

    fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Splits a file into functions: every line that declares one starts a chunk.
    fn functions(text: &str) -> Vec<String> {
        let mut chunks: Vec<String> = vec![String::new()];
        for line in text.lines() {
            let t = line.trim_start();
            let declares = t.starts_with("fn ")
                || t.starts_with("async fn ")
                || t.starts_with("pub fn ")
                || t.starts_with("pub async fn ")
                || t.starts_with("pub(crate) fn ")
                || t.starts_with("pub(crate) async fn ");
            if declares {
                chunks.push(String::new());
            }
            let last = chunks.last_mut().unwrap();
            last.push_str(line);
            last.push('\n');
        }
        chunks
    }

    #[test]
    fn a_mutating_function_never_opens_an_unfenced_transaction() {
        let mut files = Vec::new();
        sources(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut offenders = Vec::new();
        for file in files {
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            // The fence itself and the purge are the fence's own writers; privacy maintenance is
            // exempt on purpose (`fence::exempt`, ADR-0115).
            if matches!(name.as_str(), "fence.rs" | "purge_plugin.rs" | "privacy.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            // The tests of a source file come after its code.
            let code = text.split("#[cfg(test)]").next().unwrap_or(&text);
            for body in functions(code) {
                let unfenced = body
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .any(|l| {
                        // `begin()` without arguments is the ledger's own wrapper over `begin_w`.
                        let l = l.replace("begin_w(", "").replace("begin()", "");
                        l.contains("begin(")
                    });
                let writes = body
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .any(|l| {
                        WRITES.iter().any(|w| l.contains(w))
                            && !l.contains("FOR UPDATE")
                            && !l.contains("ON UPDATE")
                    });
                let fenced = body.contains("fence::") || body.contains("begin_w(");
                if unfenced && writes && !fenced {
                    let head = body.lines().find(|l| l.contains("fn ")).unwrap_or("");
                    offenders.push(format!("{name}: {}", head.trim()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "these functions write behind an unfenced `begin` (use `begin_w`): {offenders:#?}"
        );
    }
}
