//! From a [`Ref`] to the entity it names (plan D6), without any visibility.

use std::collections::{HashMap, HashSet};

use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::refs::{KeyRef, Ref};
use wrapt_db::Tx;

use crate::GraphError;

/// The entity a ref names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, FromRow)]
pub(crate) struct Found {
    pub id: Uuid,
    /// The ref is an alias of the entity, not its key.
    pub via_alias: bool,
    /// The entity it was merged into, through every later merge: itself when it was not merged,
    /// `None` when the chain does not end.
    pub survivor: Option<Uuid>,
}

#[derive(FromRow)]
struct Named {
    reference: String,
    #[sqlx(flatten)]
    found: Found,
}

/// `r` as the database keeps it: without the anchor.
fn text(r: &Ref) -> String {
    match r {
        Ref::Key(k) => Ref::Key(KeyRef {
            anchor: None,
            ..k.clone()
        })
        .to_string(),
        Ref::External(_) => r.to_string(),
    }
}

/// Finds the entity of every ref with one statement; `None` for an unknown one.
pub(crate) async fn find_entities(
    tx: &mut Tx,
    refs: &[Ref],
) -> Result<Vec<Option<Found>>, GraphError> {
    let texts: Vec<String> = refs.iter().map(text).collect();
    let distinct: Vec<&String> = texts.iter().collect::<HashSet<_>>().into_iter().collect();
    if distinct.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Named> = sqlx::query_as(
        "SELECT reference, id, via_alias, survivor FROM wrapt_api_v1.source_find($1)",
    )
    .bind(distinct)
    .fetch_all(&mut **tx)
    .await?;
    let by_text: HashMap<String, Found> =
        rows.into_iter().map(|r| (r.reference, r.found)).collect();
    Ok(texts.iter().map(|t| by_text.get(t).copied()).collect())
}
