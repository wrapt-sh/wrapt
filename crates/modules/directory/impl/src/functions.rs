//! Calls of the Directory's write functions (`directory_api_v1`, `migrations/*_directory_api_*`).
//!
//! The rules about who may state, change and withdraw which fact are in the database, so that a
//! plugin that runs as a program of its own follows the same ones as the server. A function runs
//! in the caller's transaction with the caller's role: the database lets a plugin call it, and
//! takes the plugin's name from its login. Only a login that serves several plugins (the server)
//! says which one it writes for.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wrapt_db::{DbError, Tx};
use wrapt_directory_api::DirectoryError;

use crate::writes::{DirectoryWriter, db_error};

/// The SQLSTATE of a failure inside a function; its detail is an error code.
const FAILED: &str = "WD001";
/// The SQLSTATE of a refusal that a function found after it wrote; its detail is the reason.
const REFUSED: &str = "WD002";

/// Calls `directory_api_v1.<function>` and reads its answer.
macro_rules! call {
    ($self:expr, $tx:expr, $sql:literal $(, $arg:expr)* $(,)?) => {{
        let tx: &mut wrapt_db::Tx = $tx;
        let context = $self.context(tx)?;
        crate::functions::call_with!(tx, context, $sql $(, $arg)*)
    }};
}
pub(crate) use call;

/// As [`call`], with a context the caller made.
macro_rules! call_with {
    ($tx:expr, $context:expr, $sql:literal $(, $arg:expr)* $(,)?) => {{
        let answer: Result<serde_json::Value, sqlx::Error> = sqlx::query_scalar($sql)
            .bind($context)
            $(.bind($arg))*
            .fetch_one(&mut **$tx)
            .await;
        crate::functions::outcome(answer)
    }};
}
pub(crate) use call_with;

impl DirectoryWriter {
    /// The first argument of every function: who writes, and what the writer has.
    pub(crate) fn context(&self, tx: &Tx) -> Result<Value, DirectoryError> {
        if !self.delegation.callers().contains(tx.schema()) {
            return Err(DirectoryError::Unavailable);
        }
        Ok(context(
            tx,
            self.plugin(),
            self.events.is_some(),
            self.graph.is_some(),
        ))
    }
}

/// Who writes in `tx` for `plugin`, and whether the call writes events and has the graph.
pub(crate) fn context(tx: &Tx, plugin: &str, emit: bool, graph: bool) -> Value {
    json!({
        "plugin": plugin,
        "actor": tx.actor(),
        "actor_id": tx.actor().map(|a| a.user_id().as_uuid()),
        "correlation_id": tx.correlation_id().map(|c| c.as_uuid()),
        "emit": emit,
        "graph": graph,
    })
}

/// The answer of a function as the contract gives it: the value, an expected refusal (the
/// transaction stays usable), or the database error that ended the transaction.
pub(crate) fn outcome<T: DeserializeOwned>(
    answer: Result<Value, sqlx::Error>,
) -> Result<T, DirectoryError> {
    let mut answer = answer.map_err(failed)?;
    if let Some(error) = answer.get("error") {
        let text = |key: &str| {
            let text = error.get(key).and_then(Value::as_str);
            text.unwrap_or_default().to_owned()
        };
        return Err(match text("code").as_str() {
            "fenced" => DirectoryError::Fenced,
            "not_found" => DirectoryError::NotFound,
            "forbidden" => DirectoryError::Forbidden,
            "invalid" => DirectoryError::Invalid(text("detail")),
            "refused" => DirectoryError::Refused(text("detail")),
            // Only the functions that take back their own rows answer with these.
            "transient" => DirectoryError::Transient(text("detail")),
            "internal" => DirectoryError::Internal(text("detail")),
            other => DirectoryError::Internal(format!("directory function: {other}")),
        });
    }
    let value = answer.get_mut("ok").map(Value::take).unwrap_or_default();
    serde_json::from_value(value)
        .map_err(|_| DirectoryError::Internal("directory function: answer".to_owned()))
}

fn failed(error: sqlx::Error) -> DirectoryError {
    let own = error.as_database_error().and_then(|e| {
        let e = e.try_downcast_ref::<sqlx::postgres::PgDatabaseError>()?;
        let detail = e.detail().unwrap_or("internal").to_owned();
        match e.code() {
            FAILED => Some(DirectoryError::Internal(detail)),
            REFUSED => Some(DirectoryError::Refused(detail)),
            // The platform's functions (`wrapt_foundation_v1`).
            "WP404" => Some(DirectoryError::Internal("not_found".to_owned())),
            "WP409" => Some(DirectoryError::Internal("conflict".to_owned())),
            "WP422" => Some(DirectoryError::Internal("validation_failed".to_owned())),
            _ => None,
        }
    });
    own.unwrap_or_else(|| db_error(&DbError::from_sqlx(error)))
}
