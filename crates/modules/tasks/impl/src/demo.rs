//! The demo dataset (OS6f, ADR-0120 section 7): a few fictional, neutral tasks in the first
//! project, tagged in `tasks.demo_record`, removable again.
//!
//! `apply_demo` holds a transaction-scoped advisory lock for the whole run (a second apply waits,
//! finds the tags and skips), creates each missing slug through the service and tags it straight
//! after (a crash between the two leaves an untagged ordinary task, which is never removed). It
//! uses no idempotency keys: the tag table is the guard. `remove_demo` takes each tag in reverse
//! creation order in one fenced transaction that locks the task row, checks the task is live and
//! still at the tagged version, trashes it through the lifecycle code of the service inside that
//! transaction and drops the tag. An edited or missing task is kept and its tag dropped; a parent
//! with a live subtask is kept too.
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_tasks_api::{CreateTask, NewRelation, RelationKind, TasksError};

use crate::TasksDeps;
use crate::fence;
use crate::repo::Which;
use crate::service::{Failure, Lifecycle, Service, unavailable};

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "tasks.demo.apply";
/// The tag kind of a task.
const KIND: &str = "task";

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Tasks trashed.
    pub removed: u32,
    /// Tagged tasks kept (edited, already trashed, gone, or a parent with a live subtask).
    pub kept: u32,
}

/// One fixture task: slug, parent slug, and the create input as JSON.
struct Fixture {
    slug: &'static str,
    parent: Option<&'static str>,
    body: Value,
}

fn fixtures(me: wrapt_core::id::UserId) -> Vec<Fixture> {
    vec![
        Fixture {
            slug: "plan",
            parent: None,
            body: json!({"title":"Plan the spring open house","type":"harness","status":"todo","priority":"high","labels":["example","event"]}),
        },
        Fixture {
            slug: "invitations",
            parent: Some("plan"),
            body: json!({"title":"Draft the invitation text","type":"dev","status":"in_progress","custom":{"kind":"chore"},"assignee_id":me,"labels":["example"]}),
        },
        Fixture {
            slug: "checklist",
            parent: Some("plan"),
            body: json!({"title":"Review the venue checklist","type":"dev","status":"todo","custom":{"kind":"chore"},"labels":["example","event"]}),
        },
        Fixture {
            slug: "feedback",
            parent: None,
            body: json!({"title":"Collect feedback from the pilot group","type":"harness","status":"backlog"}),
        },
        Fixture {
            slug: "notes",
            parent: None,
            body: json!({"title":"Tidy the shared reading list","type":"harness","status":"done","labels":["example"]}),
        },
        Fixture {
            slug: "message",
            parent: None,
            body: json!({"title":"Fix the unclear error message on the sign-in page","type":"dev","status":"todo","priority":"urgent","custom":{"kind":"bug"},"labels":["example"]}),
        },
        Fixture {
            slug: "review",
            parent: None,
            body: json!({"title":"Schedule the quarterly review","type":"harness","status":"todo","priority":"medium","assignee_id":me}),
        },
        Fixture {
            slug: "retire",
            parent: None,
            body: json!({"title":"Retire the old example report","type":"harness","status":"canceled","cancel_reason":"obsolete"}),
        },
    ]
}

fn store(e: impl std::fmt::Debug) -> TasksError {
    unavailable(e)
}

fn failed(f: Failure) -> TasksError {
    TasksError::from(f)
}

/// Creates the demo tasks that have no tag yet, in the first project, and tags each.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a service or store failure.
pub async fn apply_demo(deps: &TasksDeps, cx: &Ctx) -> Result<u32, TasksError> {
    // The lock transaction stays open for the whole run; the service and the tag writes use
    // their own transactions.
    let mut lock = fence::begin(&deps.db, cx).await.map_err(failed)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(store)?;
    let result = run_apply(deps, cx).await;
    lock.rollback().await.map_err(store)?;
    result
}

async fn run_apply(deps: &TasksDeps, cx: &Ctx) -> Result<u32, TasksError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    let mut tx = fence::begin(&deps.db, cx).await.map_err(failed)?;
    let tagged: Vec<(String, String)> =
        sqlx::query_as("SELECT slug, entity_key FROM tasks.demo_record")
            .fetch_all(&mut *tx)
            .await
            .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut keys: std::collections::HashMap<String, String> = tagged.into_iter().collect();
    let project = wrapt_projects_api::DEFAULT_PROJECT_ID.to_string();
    let mut made: Vec<(&'static str, String, i64)> = Vec::new();
    for fixture in fixtures(cx.principal().user_id) {
        if keys.contains_key(fixture.slug) {
            continue;
        }
        let mut body = fixture.body;
        body["project"] = json!(project);
        if let Some(parent) = fixture.parent {
            let Some(key) = keys.get(parent) else {
                continue;
            };
            body["parent"] = json!(key);
        }
        let input: CreateTask = serde_json::from_value(body).map_err(store)?;
        let done = service
            .create_task(cx, input, None, None)
            .await
            .map_err(failed)?;
        let (key, version) = (done.task.key, done.task.version.get());
        tag(deps, cx, fixture.slug, &key, version).await?;
        keys.insert(fixture.slug.to_owned(), key.clone());
        made.push((fixture.slug, key, version));
    }
    // The version each made task holds when only the seeder has written it: the create result,
    // plus the relation's stamp on its source. A task whose stored version differs was edited by a
    // person meanwhile and keeps its older tag.
    let mut want: std::collections::HashMap<&'static str, i64> =
        made.iter().map(|(s, _, v)| (*s, *v)).collect();
    let key_of = |slug: &str| {
        made.iter()
            .find(|(s, _, _)| *s == slug)
            .map(|(_, k, v)| (k.clone(), *v))
    };
    if let (Some((blocker, version)), Some((blocked, _))) =
        (key_of("invitations"), key_of("checklist"))
    {
        let relation = NewRelation {
            kind: RelationKind::Blocks,
            target: blocked,
        };
        let expected = Version::try_from(version).map_err(store)?;
        match wrapt_tasks_api::TasksService::add_relation(
            &service,
            cx,
            &blocker,
            relation,
            Some(expected),
        )
        .await
        {
            Ok(_) => {
                want.insert("invitations", version + 1);
            }
            // A person edited the task since: leave the older tag, so it counts as edited.
            Err(TasksError::VersionConflict { .. }) => {
                want.remove("invitations");
            }
            Err(other) => return Err(other),
        }
    }
    for (slug, version) in want {
        advance(deps, cx, slug, version).await?;
    }
    Ok(u32::try_from(made.len()).unwrap_or(u32::MAX))
}

/// Moves the tag of `slug` to `version`, only while the task still holds exactly that version (the
/// one the seeder's own writes left); otherwise the older tag stays and the task counts as edited.
async fn advance(deps: &TasksDeps, cx: &Ctx, slug: &str, version: i64) -> Result<(), TasksError> {
    let mut tx = fence::begin(&deps.db, cx).await.map_err(failed)?;
    sqlx::query(
        "UPDATE tasks.demo_record d SET version = $2 FROM tasks.task t \
         WHERE d.slug = $1 AND d.entity_key = 'T-' || t.number AND t.version = $2",
    )
    .bind(slug)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(())
}

async fn tag(
    deps: &TasksDeps,
    cx: &Ctx,
    slug: &str,
    key: &str,
    version: i64,
) -> Result<(), TasksError> {
    let mut tx = fence::begin(&deps.db, cx).await.map_err(failed)?;
    sqlx::query(
        "INSERT INTO tasks.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
         VALUES ($1, $2, $3, $4, NULL, clock_timestamp())",
    )
    .bind(slug)
    .bind(key)
    .bind(KIND)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(())
}

async fn drop_tag(tx: &mut Tx, slug: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM tasks.demo_record WHERE slug = $1")
        .bind(slug)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The outcome of one tag's removal.
enum Outcome {
    Removed,
    Kept,
}

/// Removes the tagged tasks that nobody edited, newest first; keeps and reports the rest.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn remove_demo(deps: &TasksDeps, cx: &Ctx) -> Result<DemoRemoval, TasksError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    let mut tx = fence::begin(&deps.db, cx).await.map_err(failed)?;
    let slugs: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM tasks.demo_record ORDER BY created_at DESC, slug DESC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut out = DemoRemoval::default();
    for slug in slugs {
        let (svc, caller, tag_slug) = (service.clone(), cx.clone(), slug.clone());
        let outcome = fence::retry_tx(&deps.db, cx, move |tx| {
            let (svc, caller, tag_slug) = (svc.clone(), caller.clone(), tag_slug.clone());
            Box::pin(async move { remove_one(&svc, tx, &caller, &tag_slug).await })
        })
        .await
        .map_err(failed)?;
        match outcome {
            Some(Outcome::Removed) => out.removed += 1,
            Some(Outcome::Kept) => out.kept += 1,
            None => {}
        }
    }
    Ok(out)
}

fn remove_one<'t>(
    service: &'t Service,
    tx: &'t mut Tx,
    cx: &'t Ctx,
    slug: &'t str,
) -> BoxFuture<'t, Result<Option<Outcome>, Failure>> {
    Box::pin(async move {
        let sql_err = |e: sqlx::Error| Failure::from(store(e));
        let tag = sqlx::query(
            "SELECT entity_key, version FROM tasks.demo_record WHERE slug = $1 FOR UPDATE",
        )
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_err)?;
        let Some(tag) = tag else {
            // Another remove took it.
            return Ok(None);
        };
        let key: String = tag.try_get("entity_key").map_err(sql_err)?;
        let tagged: i64 = tag.try_get("version").map_err(sql_err)?;
        let Some(Which::Number(number)) = crate::repo::parse_key(&key) else {
            drop_tag(tx, slug).await.map_err(sql_err)?;
            return Ok(Some(Outcome::Kept));
        };
        let row = sqlx::query(
            "SELECT id, version, deleted_at IS NOT NULL AS trashed FROM tasks.task \
             WHERE number = $1 FOR UPDATE",
        )
        .bind(number)
        .fetch_optional(&mut **tx)
        .await
        .map_err(sql_err)?;
        let eligible = match &row {
            Some(r) => {
                let trashed: bool = r.try_get("trashed").map_err(sql_err)?;
                let version: i64 = r.try_get("version").map_err(sql_err)?;
                !trashed && version == tagged
            }
            None => false,
        };
        if let (true, Some(r)) = (eligible, &row) {
            let id: uuid::Uuid = r.try_get("id").map_err(sql_err)?;
            let live_children: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM tasks.task WHERE parent_id = $1 AND deleted_at IS NULL",
            )
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_err)?;
            if live_children == 0 {
                let expected = Version::try_from(tagged).map_err(|e| Failure::from(store(e)))?;
                service
                    .lifecycle_in(
                        tx,
                        cx,
                        Which::Number(number),
                        Lifecycle::Delete,
                        Some(expected),
                        None,
                    )
                    .await?;
                drop_tag(tx, slug).await.map_err(sql_err)?;
                return Ok(Some(Outcome::Removed));
            }
        }
        drop_tag(tx, slug).await.map_err(sql_err)?;
        Ok(Some(Outcome::Kept))
    })
}

/// How many tags the module holds (every tagged task, whether or not it was later trashed or
/// edited).
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn demo_status(deps: &TasksDeps) -> Result<u64, TasksError> {
    let cx = Ctx::system("tasks.demo", deps.clock.clone());
    let mut tx = fence::begin(&deps.db, &cx).await.map_err(failed)?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
