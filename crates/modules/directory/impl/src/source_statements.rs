//! The mark of what the creation sources wrote about people (ADR-0126 section 10).
//!
//! What a source wrote follows from data the plugin keeps for a limited time, so every such
//! statement carries the source in its evidence ([`MARK`]). By it the plugin lists its statements
//! and ends those whose data is gone (`directory_api_v1.source_statements_after` and
//! `end_source_statements`). The statements of its other rules carry no mark and stay.

use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_directory_api::DirectoryError;
use wrapt_plugin_sdk::directory::CreationSource;

use crate::writes::{Done, Fail, Who};

/// The key of the evidence that names the creation source.
const MARK: &str = "creation_source";

/// What `source` keeps with a statement: `evidence`, and that it is the source's.
pub(crate) fn marked(source: &CreationSource, evidence: &Value) -> Done<Value> {
    let Value::Object(mut kept) = evidence.clone() else {
        return Err(Fail::Dir(DirectoryError::Invalid(
            "the evidence of a source is not an object".to_owned(),
        )));
    };
    kept.insert(MARK.to_owned(), json!(source.id));
    Ok(Value::Object(kept))
}

/// The mark of `evidence` alone: what a statement that follows from the marked one keeps.
pub(crate) fn mark_of(evidence: &Value) -> Value {
    evidence
        .get(MARK)
        .map_or_else(|| json!({}), |source| json!({ MARK: source }))
}

/// The evidence of what a creation source of the plugin says about the address, if one does.
pub(crate) async fn of_address(
    c: &mut PgConnection,
    who: &Who<'_>,
    project: Uuid,
    address: &str,
) -> Done<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT a.evidence FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.project_id = $1 AND i.kind = 'email' AND i.value_norm = $2 \
           AND i.valid_to IS NULL AND a.source_plugin = $3 AND a.valid_to IS NULL \
           AND a.evidence ? 'creation_source'",
    )
    .bind(project)
    .bind(address)
    .bind(who.source)
    .fetch_optional(c)
    .await?)
}
