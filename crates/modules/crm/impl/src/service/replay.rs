//! The replay record of an MCP write, committed with the mutation it describes.
//!
//! `crm.tool_request` makes a retried tool call return the first call's result. A record written
//! in a second transaction leaves two gaps: two identical calls can both mutate before either
//! records, and a crash between the commits loses the record. A direct write therefore enlists
//! its request: the service's own transaction takes the request's advisory lock, looks for a
//! stored result, and either records the new result (and commits it with the mutation) or aborts
//! with [`Failure::Replayed`], so the loser of a race changes nothing.

use std::{
    any::Any,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use super::Failure;

/// What `crm.tool_request` holds for one `(actor, key)`.
pub(crate) enum Stored {
    /// Nothing is recorded.
    Nothing,
    /// The same tool with the same arguments: its result.
    Same(Value),
    /// The key was used for a different request.
    Reused,
}

/// Takes the request's advisory lock (held to the end of the transaction) and reads its record.
pub(crate) async fn load(
    tx: &mut Tx,
    actor: &str,
    key: &str,
    tool: &str,
    hash: &str,
) -> Result<Stored, sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("crm.request:{actor}:{key}"))
        .execute(&mut **tx)
        .await?;
    let row: Option<(String, String, Value)> = sqlx::query_as(
        "SELECT tool, request_hash, result FROM crm.tool_request \
         WHERE actor_key = $1 AND idempotency_key = $2",
    )
    .bind(actor)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(match row {
        Some((t, h, value)) if t == tool && h == hash => Stored::Same(value),
        Some(_) => Stored::Reused,
        None => Stored::Nothing,
    })
}

/// Records the result of a request.
pub(crate) async fn insert(
    tx: &mut Tx,
    cx: &Ctx,
    request: (&str, &str, &str, &str),
    value: &Value,
) -> Result<(), sqlx::Error> {
    let (actor, key, tool, hash) = request;
    sqlx::query(
        "INSERT INTO crm.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(actor)
    .bind(key)
    .bind(tool)
    .bind(hash)
    .bind(value)
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Renders a service result as the tool's result; `None` for a type it does not know.
pub(crate) type Render = Box<dyn Fn(&(dyn Any + Send)) -> Option<Value> + Send + Sync>;

/// One tool call's request, offered to the service write it makes.
pub(crate) struct Enlist {
    pub(crate) actor: String,
    pub(crate) key: String,
    pub(crate) tool: &'static str,
    pub(crate) hash: String,
    render: Mutex<Option<Render>>,
    recorded: AtomicBool,
}

impl Enlist {
    pub(crate) fn new(actor: String, key: String, tool: &'static str, hash: String) -> Self {
        Self {
            actor,
            key,
            tool,
            hash,
            render: Mutex::new(None),
            recorded: AtomicBool::new(false),
        }
    }

    /// Offers the next direct write: its result is rendered by `render` and recorded with it.
    pub(crate) fn arm(&self, render: Render) {
        if let Ok(mut slot) = self.render.lock() {
            *slot = Some(render);
        }
    }

    /// Whether the mutation's own transaction recorded the result.
    pub(crate) fn recorded(&self) -> bool {
        self.recorded.load(Ordering::SeqCst)
    }
}

tokio::task_local! {
    /// The request the current tool call has offered to the service write it makes.
    pub(crate) static ENLIST: Arc<Enlist>;
}

/// Called by a direct service write inside its transaction, after the mutation: records the
/// result with it, or aborts when an identical request already recorded one. A no-op outside
/// a tool call and for a write the tool did not arm.
pub(crate) async fn enlisted<T: Any + Send>(
    tx: &mut Tx,
    cx: &Ctx,
    result: &T,
) -> Result<(), Failure> {
    let Ok(enlist) = ENLIST.try_with(Arc::clone) else {
        return Ok(());
    };
    let value = match enlist.render.lock() {
        Ok(slot) => slot.as_ref().and_then(|render| render(result)),
        Err(_) => None,
    };
    let Some(value) = value else {
        return Ok(());
    };
    match load(tx, &enlist.actor, &enlist.key, enlist.tool, &enlist.hash).await? {
        Stored::Same(_) | Stored::Reused => return Err(Failure::Replayed),
        Stored::Nothing => {}
    }
    insert(
        tx,
        cx,
        (&enlist.actor, &enlist.key, enlist.tool, &enlist.hash),
        &value,
    )
    .await?;
    enlist.recorded.store(true, Ordering::SeqCst);
    Ok(())
}
