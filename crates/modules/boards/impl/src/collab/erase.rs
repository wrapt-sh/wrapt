//! Redacting a board document (C15 erasure, plan BD1b task 8): the operations that rewrite the
//! items that name a person, and the rewrite of a stored document that no editor holds open (a
//! trashed board).

use serde_json::{Map, Value};
use wrapt_boards_api::BoardItem;
use wrapt_doc_format::yjs;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{ReadTxn, Transact, Update};

use super::model;
use crate::docs::{DocsError, ItemOp};

/// The operations that redact `items`: for each item, the flat keys whose value `redact`
/// changes, set to the redacted value. Ids and types are never touched.
pub(crate) fn redaction_ops(
    items: &[BoardItem],
    redact: &dyn Fn(&mut Value) -> bool,
) -> Vec<ItemOp> {
    let mut ops = Vec::new();
    for item in items {
        let Ok(Value::Object(flat)) = serde_json::to_value(item) else {
            continue;
        };
        let mut set = Map::new();
        for (key, value) in flat {
            if key == "id" || key == "t" {
                continue;
            }
            let mut redacted = value;
            if redact(&mut redacted) {
                set.insert(key, redacted);
            }
        }
        if !set.is_empty() {
            ops.push(ItemOp::Set {
                id: item.id.clone(),
                set,
                unset: Vec::new(),
            });
        }
    }
    ops
}

fn corrupt(error: impl std::fmt::Display) -> DocsError {
    DocsError::Invalid(error.to_string())
}

/// The document the stored rows describe: the snapshot state (zstd) with the update rows applied.
fn fold(snapshot: Option<&[u8]>, updates: &[Vec<u8>]) -> Result<yrs::Doc, DocsError> {
    let doc = yjs::new_doc(None);
    if let Some(state) = snapshot.filter(|s| !s.is_empty()) {
        // The loader's bound, not the size limit of a board: a document that grew past that
        // limit is read-only and still holds names.
        let plain = wrapt_collab::unzip(state).map_err(corrupt)?;
        apply(&doc, &plain)?;
    }
    for bytes in updates {
        apply(&doc, bytes)?;
    }
    Ok(doc)
}

fn apply(doc: &yrs::Doc, bytes: &[u8]) -> Result<(), DocsError> {
    let update = Update::decode_v1(bytes).map_err(corrupt)?;
    doc.transact_mut().apply_update(update).map_err(corrupt)
}

/// The items of a stored document (snapshot and update rows), for a board with no live editor.
///
/// # Errors
/// [`DocsError::Invalid`] for stored bytes that are not a document.
pub(crate) fn stored_items(
    snapshot: Option<&[u8]>,
    updates: &[Vec<u8>],
) -> Result<Vec<BoardItem>, DocsError> {
    Ok(model::read_items(&fold(snapshot, updates)?))
}

/// A stored document after redaction: the new snapshot state (zstd) and its state vector.
pub(crate) struct Redacted {
    /// The zstd-compressed full state.
    pub(crate) state: Vec<u8>,
    /// The encoded state vector.
    pub(crate) state_vector: Vec<u8>,
}

/// Redacts a stored document: the rows are folded, the items that name the person rewritten in
/// one transaction (Yjs garbage collection drops the old text when the state is encoded), and
/// the result is the document's only copy.
///
/// # Errors
/// [`DocsError::Invalid`] for stored bytes that are not a document.
pub(crate) fn redact_stored(
    snapshot: Option<&[u8]>,
    updates: &[Vec<u8>],
    redact: &dyn Fn(&mut Value) -> bool,
) -> Result<Redacted, DocsError> {
    let doc = fold(snapshot, updates)?;
    let ops = redaction_ops(&model::read_items(&doc), redact);
    if !ops.is_empty() {
        model::apply_ops(&doc, &ops)?;
    }
    let state = zstd::bulk::compress(&yjs::encode_state(&doc), 3).map_err(corrupt)?;
    // A clean copy: the state is rebuilt through a fresh document so no history of the old text
    // survives in the encoding.
    let fresh = yjs::doc_from_update(&yjs::encode_state(&doc)).map_err(corrupt)?;
    let state_vector = fresh.transact().state_vector().encode_v1();
    Ok(Redacted {
        state,
        state_vector,
    })
}
