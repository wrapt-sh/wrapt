//! Ref to entity lookup (plan D7, "Resolve", lookup rules), shared by the mention sync and the
//! read API.
//!
//! One statement per lookup kind, whatever the number of refs: keys, children, externals,
//! aliases, and one per merge hop. The functions only read; callers lock what they depend on.

use std::collections::{HashMap, HashSet};

use sqlx::query;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;

use crate::GraphError;

/// Merged rows are followed at most this many hops to the survivor.
pub(crate) const MAX_MERGE_HOPS: usize = 8;

/// The row a ref names directly, before merges are followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Found {
    pub id: Uuid,
    /// The ref was a plain key found only as an alias.
    pub via_alias: bool,
}

fn number(n: u64) -> i64 {
    // keys are 1 to 999_999_999_999 (the grammar), far below `i64::MAX`
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Looks every ref up: key, then child, then external; then an alias for a plain key that no
/// entity carries. The result has one entry per input, `None` when nothing matches. Anchors are
/// ignored.
pub(crate) async fn find_entities(
    tx: &mut Tx,
    refs: &[Ref],
) -> Result<Vec<Option<Found>>, GraphError> {
    let mut keys = HashSet::new();
    let mut children = HashSet::new();
    let mut externals = HashSet::new();
    for r in refs {
        match r {
            Ref::Key(k) => match &k.child {
                None => {
                    keys.insert((k.key.prefix().to_string(), number(k.key.number())));
                }
                Some(c) => {
                    children.insert((
                        k.key.prefix().to_string(),
                        number(k.key.number()),
                        c.kind().to_owned(),
                        number(c.number()),
                    ));
                }
            },
            Ref::External(_) => {
                externals.insert(r.to_string());
            }
        }
    }

    let mut by_key: HashMap<(String, i64), Uuid> = HashMap::new();
    if !keys.is_empty() {
        let (prefixes, numbers): (Vec<_>, Vec<_>) = keys.iter().cloned().unzip();
        let rows = query!(
            r#"SELECT e.id, e.prefix AS "prefix!", e.number AS "number!" FROM graph.entity e
               JOIN unnest($1::text[], $2::bigint[]) AS k(prefix, number)
                 ON e.prefix = k.prefix AND e.number = k.number"#,
            &prefixes,
            &numbers
        )
        .fetch_all(&mut **tx)
        .await?;
        for r in rows {
            by_key.insert((r.prefix, r.number), r.id);
        }
    }

    let mut by_child: HashMap<(String, i64, String, i64), Uuid> = HashMap::new();
    if !children.is_empty() {
        let mut p = Vec::new();
        let mut n = Vec::new();
        let mut kinds = Vec::new();
        let mut cn = Vec::new();
        for (a, b, c, d) in &children {
            p.push(a.clone());
            n.push(*b);
            kinds.push(c.clone());
            cn.push(*d);
        }
        let rows = query!(
            r#"SELECT c.id, k.prefix AS "prefix!", k.number AS "number!", k.kind AS "kind!",
                      k.cnum AS "cnum!"
               FROM unnest($1::text[], $2::bigint[], $3::text[], $4::bigint[])
                    AS k(prefix, number, kind, cnum)
               JOIN graph.entity p ON p.prefix = k.prefix AND p.number = k.number
               JOIN graph.entity c ON c.parent_id = p.id AND c.child_kind = k.kind
                                  AND c.child_number = k.cnum"#,
            &p,
            &n,
            &kinds,
            &cn
        )
        .fetch_all(&mut **tx)
        .await?;
        for r in rows {
            by_child.insert((r.prefix, r.number, r.kind, r.cnum), r.id);
        }
    }

    let mut by_external: HashMap<String, Uuid> = HashMap::new();
    if !externals.is_empty() {
        let keys: Vec<String> = externals.into_iter().collect();
        let rows = query!(
            r#"SELECT id, external_key AS "external_key!" FROM graph.entity
               WHERE external_key = ANY($1)"#,
            &keys
        )
        .fetch_all(&mut **tx)
        .await?;
        for r in rows {
            by_external.insert(r.external_key, r.id);
        }
    }

    // plain keys that no entity carries may be aliases
    let missing: Vec<String> = keys
        .iter()
        .filter(|k| !by_key.contains_key(*k))
        .map(|(p, n)| format!("{p}-{n}"))
        .collect();
    let mut by_alias: HashMap<String, Uuid> = HashMap::new();
    if !missing.is_empty() {
        let rows = query!(
            "SELECT alias, entity_id FROM graph.alias WHERE alias = ANY($1)",
            &missing
        )
        .fetch_all(&mut **tx)
        .await?;
        for r in rows {
            by_alias.insert(r.alias, r.entity_id);
        }
    }

    Ok(refs
        .iter()
        .map(|r| match r {
            Ref::Key(k) => match &k.child {
                None => {
                    let key = (k.key.prefix().to_string(), number(k.key.number()));
                    by_key
                        .get(&key)
                        .map(|id| Found {
                            id: *id,
                            via_alias: false,
                        })
                        .or_else(|| {
                            by_alias.get(&k.key.to_string()).map(|id| Found {
                                id: *id,
                                via_alias: true,
                            })
                        })
                }
                Some(c) => by_child
                    .get(&(
                        key_prefix(k),
                        number(k.key.number()),
                        c.kind().to_owned(),
                        number(c.number()),
                    ))
                    .map(|id| Found {
                        id: *id,
                        via_alias: false,
                    }),
            },
            Ref::External(_) => by_external.get(&r.to_string()).map(|id| Found {
                id: *id,
                via_alias: false,
            }),
        })
        .collect())
}

fn key_prefix(k: &wrapt_core::refs::KeyRef) -> String {
    k.key.prefix().to_string()
}

/// Follows `merged_into` from each id to the survivor (at most [`MAX_MERGE_HOPS`] hops, one
/// statement per hop). The map has an entry for every id whose survivor was reached (an id that
/// is not merged maps to itself); an id whose chain is longer is absent.
pub(crate) async fn follow_merges(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Uuid>, GraphError> {
    let mut survivors = HashMap::new();
    // (original, current)
    let mut pending: Vec<(Uuid, Uuid)> = ids
        .iter()
        .copied()
        .collect::<HashSet<_>>()
        .into_iter()
        .map(|i| (i, i))
        .collect();
    for hop in 0..=MAX_MERGE_HOPS {
        if pending.is_empty() {
            break;
        }
        let current: Vec<Uuid> = pending
            .iter()
            .map(|p| p.1)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let rows = query!(
            "SELECT id, merged_into FROM graph.entity WHERE id = ANY($1)",
            &current
        )
        .fetch_all(&mut **tx)
        .await?;
        let next: HashMap<Uuid, Option<Uuid>> =
            rows.into_iter().map(|r| (r.id, r.merged_into)).collect();
        let mut still = Vec::new();
        for (orig, cur) in pending {
            match next.get(&cur) {
                Some(Some(to)) if hop < MAX_MERGE_HOPS => still.push((orig, *to)),
                Some(Some(_)) | None => {}
                Some(None) => {
                    survivors.insert(orig, cur);
                }
            }
        }
        pending = still;
    }
    Ok(survivors)
}
