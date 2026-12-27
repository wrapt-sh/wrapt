//! The projection of a document (plan D11): the derived rows of `notes.projection` and
//! `notes.projection_history`, written by ONE function whichever process projects. Page creation
//! (this group), the projection job and `render_live` (Group F, E) all call it, so a reader never
//! sees two different shapes.
//!
//! The note's own version moves with a **published** projection ([`publish`]): realtime clients,
//! `ETag`s and "recently updated" ordering all follow the body. Creation writes the first
//! projection with [`write`] only, because the row is inserted at its first version in the same
//! transaction.

use std::collections::BTreeMap;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_doc_format::project::{BlockInfo, BlockKey};
use wrapt_doc_format::{Node, Projection, YId, project};

/// Projects `doc` and writes the projection and its history row for the document state
/// `doc_seq` (the sequence of the newest update it contains). An existing projection of the note
/// is replaced. Returns what was written.
///
/// # Errors
/// The database's error.
pub(crate) async fn write(
    tx: &mut Tx,
    note: Uuid,
    doc_seq: i64,
    doc: &Node,
    now: Timestamp,
) -> Result<Projection, sqlx::Error> {
    let projection = project(doc);
    write_projected(tx, note, doc_seq, &projection, now).await?;
    Ok(projection)
}

/// [`write`] for a document that was already projected, then bumps the note's version and
/// `updated_at` (a published projection, plan D11 "Entity version").
///
/// # Errors
/// The database's error.
#[allow(dead_code)] // kept for callers that hold a document, not a projection
pub(crate) async fn publish(
    tx: &mut Tx,
    note: Uuid,
    doc_seq: i64,
    doc: &Node,
    now: Timestamp,
) -> Result<Projection, sqlx::Error> {
    let projection = write(tx, note, doc_seq, doc, now).await?;
    bump_version(tx, note, now).await?;
    Ok(projection)
}

/// [`publish`] for a projection computed by the caller.
///
/// # Errors
/// The database's error.
pub(crate) async fn publish_projected(
    tx: &mut Tx,
    note: Uuid,
    doc_seq: i64,
    projection: &Projection,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    write_projected(tx, note, doc_seq, projection, now).await?;
    bump_version(tx, note, now).await
}

async fn bump_version(tx: &mut Tx, note: Uuid, now: Timestamp) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE notes.note SET version = version + 1, updated_at = $2 WHERE id = $1")
        .bind(note)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The stored form of a block key: `y:<client>:<clock>` for a Yjs identity, `p:1.2.3` for a path.
fn key_string(key: &BlockKey) -> String {
    match key {
        BlockKey::Yjs(id) => format!("y:{}:{}", id.client, id.clock),
        BlockKey::Path(path) => format!(
            "p:{}",
            path.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(".")
        ),
    }
}

fn parse_key(text: &str) -> Option<BlockKey> {
    if let Some(rest) = text.strip_prefix("y:") {
        let (client, clock) = rest.split_once(':')?;
        return Some(BlockKey::Yjs(YId {
            client: client.parse().ok()?,
            clock: clock.parse().ok()?,
        }));
    }
    let path = text.strip_prefix("p:")?;
    let path: Option<Vec<u32>> = if path.is_empty() {
        Some(Vec::new())
    } else {
        path.split('.').map(|p| p.parse().ok()).collect()
    };
    Some(BlockKey::Path(path?))
}

/// Reads a stored block index back (the inverse of [`block_index_json`]); entries it cannot
/// read are skipped.
pub(crate) fn parse_block_index(index: &Value) -> BTreeMap<BlockKey, BlockInfo> {
    index
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let key = parse_key(entry["key"].as_str()?)?;
            let path = entry["path"]
                .as_array()?
                .iter()
                .map(|p| p.as_u64().and_then(|p| u32::try_from(p).ok()))
                .collect::<Option<Vec<u32>>>()?;
            Some((
                key,
                BlockInfo {
                    id: entry["id"].as_str().map(str::to_owned),
                    node_type: entry["type"].as_str()?.to_owned(),
                    path,
                    text_hash: entry["text_hash"].as_str()?.to_owned(),
                },
            ))
        })
        .collect()
}

/// The block index as stored in `notes.projection.block_index` and the history rows.
pub(crate) fn block_index_json(projection: &Projection) -> Vec<Value> {
    projection
        .block_index
        .iter()
        .map(|(key, info)| {
            json!({
                "key": key_string(key),
                "id": info.id,
                "type": info.node_type,
                "path": info.path,
                "text_hash": info.text_hash,
            })
        })
        .collect()
}

async fn write_projected(
    tx: &mut Tx,
    note: Uuid,
    doc_seq: i64,
    projection: &Projection,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    let outline: Vec<Value> = projection
        .outline
        .iter()
        .map(|o| json!({"id": o.id, "level": o.level, "text": o.text}))
        .collect();
    let block_index = block_index_json(projection);
    let refs = json!({
        "entity_refs": projection.refs.entity_refs,
        "handles": projection.refs.handles,
    });
    let sections: Vec<Value> = projection
        .parts
        .iter()
        .map(|p| json!({"anchor_id": p.anchor_id, "heading": p.heading, "text": p.text}))
        .collect();
    let size = i64::try_from(projection.markdown.len()).unwrap_or(i64::MAX);
    sqlx::query(
        "INSERT INTO notes.projection
            (note_id, doc_seq, markdown, doc_json, plain_text, outline, block_index, refs,
             sections, size_bytes, projected_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (note_id) DO UPDATE SET
            doc_seq = EXCLUDED.doc_seq, markdown = EXCLUDED.markdown,
            doc_json = EXCLUDED.doc_json, plain_text = EXCLUDED.plain_text,
            outline = EXCLUDED.outline, block_index = EXCLUDED.block_index,
            refs = EXCLUDED.refs, sections = EXCLUDED.sections,
            size_bytes = EXCLUDED.size_bytes, projected_at = EXCLUDED.projected_at",
    )
    .bind(note)
    .bind(doc_seq)
    .bind(&projection.markdown)
    .bind(&projection.doc_json)
    .bind(&projection.plain_text)
    .bind(Value::Array(outline))
    .bind(Value::Array(block_index.clone()))
    .bind(refs)
    .bind(Value::Array(sections))
    .bind(size)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let packed = zstd::encode_all(projection.markdown.as_bytes(), 3)
        .map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    sqlx::query(
        "INSERT INTO notes.projection_history (note_id, doc_seq, markdown, block_index, created_at)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (note_id, doc_seq) DO NOTHING",
    )
    .bind(note)
    .bind(doc_seq)
    .bind(packed)
    .bind(Value::Array(block_index))
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
