//! Keeps the stored ACL projection of multi-class threads current (plan threads-ux-v2 D5,
//! review findings 1 and 2).
//!
//! A thread with two or more classes is visible to the members who hold **every** class. Who
//! holds a class changes outside Threads: a grant, a revocation, a Google group sync. The
//! `identity.grant.changed` consumer ([`crate::consumers::grant_changed`]) recomputes the threads
//! of the affected people at once; this sweep (`threads.acl.sweep`, every minute) recomputes every
//! such thread, because group membership changes emit no event. Both write only the threads whose
//! computed principal set changed, finished threads included; purged ones are skipped.
//!
//! Both also compare each thread's class set with the graph entity's and publish it with
//! `Graph::set_acl` when they differ (multi-class entities D7): that re-publishes the threads that
//! existed before the graph held a class set within a minute, and repairs any later drift.
//!
//! None of this guards content: every Threads read path checks the thread's classes against the
//! caller's effective classes per request ([`crate::acl::can_read`]), so a lost class fails the
//! next request. This keeps the projections the platform reads (graph entity, search, events)
//! within identity's 60-second revocation bound.

use std::collections::HashMap;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClassSet;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::{FieldChange, ThreadsError};

use crate::repo::{self, Which};
use crate::service::{Failure, Service};
use crate::{SCHEMA, ThreadsDeps};

/// Threads recomputed per query page.
const PAGE: i64 = 200;

/// Whose threads to recompute.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Scope {
    /// Every retained multi-class thread.
    All,
    /// The retained multi-class threads this person is a member of.
    Member(Uuid),
}

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.acl", deps.clock.clone())
}

/// The ids of the retained threads with two or more classes in `scope`, after `after`: not
/// deleted and not purged.
async fn page(
    deps: &ThreadsDeps,
    scope: Scope,
    after: Option<Uuid>,
) -> Result<Vec<Uuid>, ThreadsError> {
    let cx = system(deps);
    let member = match scope {
        Scope::All => None,
        Scope::Member(user) => Some(user),
    };
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT t.id FROM threads.thread t
                     LEFT JOIN threads.sandbox s ON s.thread_id = t.id
                     WHERE t.deleted_at IS NULL AND cardinality(t.classes) >= 2
                       AND COALESCE(s.desired_state, '') <> 'purged'
                       AND ($1::uuid IS NULL OR t.id > $1)
                       AND ($2::uuid IS NULL OR EXISTS (
                            SELECT 1 FROM threads.thread_member m
                            WHERE m.thread_id = t.id AND m.user_id = $2))
                     ORDER BY t.id LIMIT $3",
                )
                .bind(after)
                .bind(member)
                .bind(PAGE)
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The class set the graph holds for each of `ids`, in one statement. A thread the graph does not
/// know is absent.
async fn graph_classes(
    deps: &ThreadsDeps,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, DataClassSet>, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (deps, ids) = (deps.clone(), ids.to_vec());
        Box::pin(async move {
            Ok::<_, Failure>(
                deps.graph
                    .entity_acl_any(tx, &ids)
                    .await?
                    .into_iter()
                    .map(|(id, e)| (id, e.classes))
                    .collect::<HashMap<_, _>>(),
            )
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Recomputes one thread's ACL from its members' classes now. Returns whether the stored
/// projection changed (the row, the graph entity and `threads.thread.updated` follow) or the
/// graph entity's class set was repaired (`graph_set`, as the graph holds it).
async fn recompute_one(
    deps: &ThreadsDeps,
    thread: Uuid,
    graph_set: Option<DataClassSet>,
) -> Result<bool, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (deps, cx) = (deps.clone(), cx.clone());
        Box::pin(async move {
            let service = Service::new(deps);
            let mut row = repo::read_system(tx, Which::Id(thread), true).await?;
            let before = row.acl_principals.len();
            if !service.recompute_acl(tx, &mut row).await? {
                // Nothing changed for the thread, but the graph entity may still carry a
                // different class set (the migration, a path that missed `set_acl`): publish it.
                let acl = row.acl()?;
                if graph_set.is_some_and(|g| g != acl.class_set()) {
                    let repaired = service
                        .deps
                        .graph
                        .set_acl(tx, row.id, &acl.to_graph(), acl.class_set())
                        .await?;
                    return Ok::<_, Failure>(repaired);
                }
                return Ok::<_, Failure>(false);
            }
            repo::save(tx, &cx, &mut row).await?;
            service.graph_update(tx, &row).await?;
            let mut changes = std::collections::BTreeMap::new();
            changes.insert(
                "acl".to_owned(),
                FieldChange {
                    from: json!(before),
                    to: json!(row.acl_principals.len()),
                },
            );
            service.emit_updated(tx, &row, changes).await?;
            Ok(true)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Recomputes the threads in `scope`; one thread failing is logged and the rest go on. Returns
/// how many threads changed.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the threads cannot be listed.
pub(crate) async fn recompute(deps: &ThreadsDeps, scope: Scope) -> Result<usize, ThreadsError> {
    let mut changed = 0;
    let mut after = None;
    loop {
        let ids = page(deps, scope, after).await?;
        let Some(last) = ids.last().copied() else {
            return Ok(changed);
        };
        let graph_sets = graph_classes(deps, &ids).await?;
        for id in ids {
            match recompute_one(deps, id, graph_sets.get(&id).copied()).await {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "an ACL recompute failed for one thread"),
            }
        }
        after = Some(last);
    }
}

/// The job `threads.acl.sweep`: recomputes every retained multi-class thread. Returns how many
/// threads changed.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the threads cannot be listed.
pub async fn sweep(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    recompute(deps, Scope::All).await
}
