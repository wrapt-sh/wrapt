//! Revert of an agent edit (ADR-0034 "Revert", plan D15), at the granularity of top-level blocks.
//!
//! [`revert`] restores each block the edit changed whose content still hashes to the recorded
//! `after_hash`, re-inserts deleted blocks after their former previous sibling, removes inserted
//! blocks that are unchanged, and lists the blocks people changed since as conflicts; those are
//! never overwritten. Like [`apply_ops`](crate::apply_ops) it works on a fork and returns a Yjs
//! update.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use yrs::types::xml::XmlOut;
use yrs::{Doc, ReadTxn, Transact, XmlFragment};

use crate::model::{Node, YId};
use crate::ops::{
    BlockRecord, Cx, RecordKind, Recorder, Trio, block_hash, reconcile_pair, snapshot,
};
use crate::yjs::{FIELD, element_yid, fork, insert_element};

/// What to do when some blocks cannot be reverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevertMode {
    /// Revert what can be reverted and list the rest.
    Partial,
    /// Change nothing when any block is a conflict.
    AllOrNothing,
}

/// A block that people changed since the edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertConflict {
    /// The Yjs identity of the block.
    pub yid: YId,
    /// Its public id (a hint).
    pub id: Option<String>,
    /// Its current Markdown (empty when the block is gone).
    pub current_markdown: String,
}

/// The result of [`revert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertOutcome {
    /// The Yjs update; empty when nothing changed.
    pub update: Vec<u8>,
    /// The records (by their `yid`) that were reverted.
    pub reverted: Vec<YId>,
    /// The blocks that were left alone.
    pub conflicts: Vec<RevertConflict>,
}

/// Why a revert could not be computed.
#[derive(Debug, thiserror::Error)]
pub enum RevertError {
    /// The document cannot be loaded or has an unexpected structure.
    #[error("cannot revert: {0}")]
    Document(String),
}

enum Action<'a> {
    Restore(usize, &'a BlockRecord),
    Remove(usize),
}

impl Action<'_> {
    fn index(&self) -> usize {
        match self {
            Action::Restore(i, _) | Action::Remove(i) => *i,
        }
    }
}

/// Reverts the edit described by `records` on a fork of `doc` made with `client_id` (the
/// reverting user's).
///
/// # Errors
/// Returns [`RevertError`] when the document cannot be loaded.
pub fn revert(
    doc: &Doc,
    records: &[BlockRecord],
    client_id: u64,
    mode: RevertMode,
) -> Result<RevertOutcome, RevertError> {
    let err = |e: &dyn std::fmt::Display| RevertError::Document(e.to_string());
    let work = fork(doc, Some(client_id)).map_err(|e| err(&e))?;
    let fragment = work.get_or_insert_xml_fragment(FIELD);
    let before_sv = work.transact().state_vector();
    let snap = snapshot(&work).map_err(|p| err(&p.message))?;
    let by_yid: HashMap<YId, usize> = snap
        .live
        .content
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.yid.map(|y| (y, i)))
        .collect();

    let mut conflicts = Vec::new();
    let mut actions: Vec<Action<'_>> = Vec::new();
    let mut deleted: Vec<&BlockRecord> = Vec::new();
    let mut reverted: Vec<YId> = Vec::new();
    for r in records {
        let current = by_yid.get(&r.yid).copied();
        let unchanged =
            |i: usize| r.after_hash.as_deref() == Some(block_hash(&snap.live.content[i]).as_str());
        let conflict = |i: Option<usize>| RevertConflict {
            yid: r.yid,
            id: i
                .and_then(|i| snap.live.content[i].id().map(str::to_owned))
                .or_else(|| r.before.as_ref().and_then(|b| b.id().map(str::to_owned))),
            current_markdown: i.map_or_else(String::new, |i| {
                format!(
                    "{}\n",
                    snap.live_to_canon[i]
                        .map_or(String::new(), |c| snap.slice(c, c + 1).to_owned())
                )
            }),
        };
        match r.kind {
            RecordKind::Changed => match current {
                Some(i) if unchanged(i) && r.before.is_some() => {
                    actions.push(Action::Restore(i, r));
                }
                other => conflicts.push(conflict(other)),
            },
            RecordKind::Inserted => match current {
                None => {}
                Some(i) if unchanged(i) => actions.push(Action::Remove(i)),
                Some(i) => conflicts.push(conflict(Some(i))),
            },
            RecordKind::Deleted => {
                if r.before.is_some() {
                    deleted.push(r);
                }
            }
        }
    }
    if mode == RevertMode::AllOrNothing && !conflicts.is_empty() {
        return Ok(RevertOutcome {
            update: Vec::new(),
            reverted: Vec::new(),
            conflicts,
        });
    }

    let mut cx = Cx::new(Recorder::new(&snap));
    cx.all = true;
    cx.set_top(&snap);
    actions.sort_by_key(|a| std::cmp::Reverse(a.index()));
    {
        let mut txn = work.transact_mut();
        for a in &actions {
            match a {
                Action::Restore(i, r) => {
                    if let Some(before) = r.before.as_ref() {
                        let trio = Trio {
                            old: &snap.live.content[*i],
                            reference: &snap.live.content[*i],
                            new: before,
                        };
                        reconcile_pair(
                            &mut cx,
                            &mut txn,
                            &fragment,
                            u32::try_from(*i).unwrap_or(0),
                            0,
                            &trio,
                        )
                        .map_err(|p| err(&p.message))?;
                        reverted.push(r.yid);
                    }
                }
                Action::Remove(i) => {
                    fragment.remove(&mut txn, u32::try_from(*i).unwrap_or(0));
                    cx.muts += 1;
                }
            }
        }
        for a in &actions {
            if let Action::Remove(i) = a
                && let Some(r) = records
                    .iter()
                    .find(|r| by_yid.get(&r.yid) == Some(i) && r.kind == RecordKind::Inserted)
            {
                reverted.push(r.yid);
            }
        }

        // deleted blocks come back after their former previous sibling, in dependency order
        let mut waiting: HashSet<YId> = deleted.iter().map(|r| r.yid).collect();
        let mut new_ids: HashMap<YId, YId> = HashMap::new();
        let mut pending = deleted;
        while !pending.is_empty() {
            let mut next = Vec::new();
            let mut progressed = false;
            for r in &pending {
                let Some(block) = r.before.as_ref() else {
                    continue;
                };
                let anchor: Option<Option<YId>> = match r.prev {
                    None => Some(None),
                    Some(p) => {
                        if let Some(n) = new_ids.get(&p) {
                            Some(Some(*n))
                        } else if top_index(&txn, &fragment, p).is_some() {
                            Some(Some(p))
                        } else if waiting.contains(&p) {
                            None
                        } else {
                            Some(None)
                        }
                    }
                };
                if let Some(anchor) = anchor {
                    let at = anchor
                        .and_then(|a| top_index(&txn, &fragment, a))
                        .map_or(0, |i| i + 1);
                    let y = insert_top(&mut txn, &fragment, at, block);
                    cx.muts += 1;
                    if let Some(y) = y {
                        new_ids.insert(r.yid, y);
                    }
                    waiting.remove(&r.yid);
                    reverted.push(r.yid);
                    progressed = true;
                } else {
                    next.push(*r);
                }
            }
            if !progressed {
                for r in &next {
                    if let Some(block) = r.before.as_ref() {
                        let y = insert_top(&mut txn, &fragment, 0, block);
                        cx.muts += 1;
                        if let Some(y) = y {
                            new_ids.insert(r.yid, y);
                        }
                        reverted.push(r.yid);
                    }
                }
                break;
            }
            pending = next;
        }
    }
    let update = if cx.muts > 0 {
        work.transact().encode_diff_v1(&before_sv)
    } else {
        Vec::new()
    };
    Ok(RevertOutcome {
        update,
        reverted,
        conflicts,
    })
}

/// The index of the top-level block with Yjs identity `yid`.
fn top_index<T: yrs::ReadTxn>(txn: &T, fragment: &yrs::XmlFragmentRef, yid: YId) -> Option<u32> {
    fragment
        .children(txn)
        .position(|c| matches!(&c, XmlOut::Element(e) if element_yid(e) == Some(yid)))
        .and_then(|i| u32::try_from(i).ok())
}

fn insert_top(
    txn: &mut yrs::TransactionMut,
    fragment: &yrs::XmlFragmentRef,
    at: u32,
    block: &Node,
) -> Option<YId> {
    element_yid(&insert_element(txn, fragment, at, block))
}
