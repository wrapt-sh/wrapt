//! The demo dataset (OS6f, ADR-0120 section 7): one fictional draft loop, an example weekly digest
//! that writes into the first Notes space, tagged in `loops.demo_record`, archived again on
//! removal. It stays a draft (never published), so nothing runs on its own.
//!
//! Loops has no purge fence and no plugin purge handler, so there is no fence to pass and no
//! delete order to extend. `apply_demo` holds a transaction-scoped advisory lock for the whole run
//! (a second apply waits, finds the tag and skips) and tags the loop straight after creating it
//! (a crash between the two leaves an untagged ordinary loop, which is never archived). It uses no
//! idempotency key: the tag table is the guard. `remove_demo` locks the tag row, archives the loop
//! through the service at the tagged version and drops the tag; a loop a person edited (the
//! version moved), archived or deleted is kept and its tag dropped.
use serde_json::json;
use sqlx::Row;
use wrapt_core::{Ctx, Version};
use wrapt_loops_api::{CreateLoop, LoopDefinition, LoopsError, LoopsService};

use crate::LoopsDeps;
use crate::service::{Service, unavailable};

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "loops.demo.apply";
/// The tag slug and kind of the one demo loop.
const SLUG: &str = "digest";
const KIND: &str = "loop";
const NAME: &str = "Example weekly digest";

/// What `apply_demo` did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DemoApply {
    /// Loops created.
    pub created: u32,
    /// Why it created nothing on purpose (`no_space`: the digest needs a Notes space).
    pub skipped: Option<&'static str>,
}

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Loops archived.
    pub removed: u32,
    /// Tagged loops kept (edited, already archived, or gone).
    pub kept: u32,
}

/// Creates the demo loop when it has no tag yet, as `cx` in the first project. `notes_space` is
/// the id of the first Notes space the caller can see; without one (and without a tag) the apply
/// skips.
///
/// # Errors
/// [`LoopsError`] when the module is off, a create is refused or the database fails.
pub async fn apply_demo(
    deps: &LoopsDeps,
    cx: &Ctx,
    notes_space: Option<String>,
) -> Result<DemoApply, LoopsError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    // The lock transaction stays open for the whole run; the service and the tag write use their
    // own transactions.
    let mut lock = service.begin(cx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(unavailable)?;
    let result = run_apply(&service, cx, notes_space).await;
    lock.rollback().await.map_err(unavailable)?;
    result
}

async fn run_apply(
    service: &Service,
    cx: &Ctx,
    notes_space: Option<String>,
) -> Result<DemoApply, LoopsError> {
    let mut tx = service.begin(cx).await?;
    let tagged: Option<String> =
        sqlx::query_scalar("SELECT entity_key FROM loops.demo_record WHERE slug = $1")
            .bind(SLUG)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    if tagged.is_some() {
        return Ok(DemoApply::default());
    }
    let Some(space) = notes_space else {
        return Ok(DemoApply {
            created: 0,
            skipped: Some("no_space"),
        });
    };
    let created = service
        .create(
            cx,
            CreateLoop {
                project: Some(wrapt_projects_api::DEFAULT_PROJECT_ID.to_string()),
                name: NAME.to_owned(),
                task_ref: None,
                definition: LoopDefinition {
                    template: Some("weekly_digest".to_owned()),
                    inputs: json!({"space": space, "period_days": 7})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    ..LoopDefinition::default()
                },
                keep_unavailable_plugin_tools: false,
            },
        )
        .await?;
    let mut tx = service.begin(cx).await?;
    sqlx::query(
        "INSERT INTO loops.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
         VALUES ($1, $2, $3, $4, NULL, clock_timestamp())",
    )
    .bind(SLUG)
    .bind(&created.loop_.key)
    .bind(KIND)
    .bind(created.loop_.version.get())
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(DemoApply {
        created: 1,
        skipped: None,
    })
}

/// Archives the demo loop when nobody edited it; keeps and reports it otherwise.
///
/// # Errors
/// [`LoopsError`] when the module is off or the database fails.
pub async fn remove_demo(deps: &LoopsDeps, cx: &Ctx) -> Result<DemoRemoval, LoopsError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    // The tag row stays locked until the loop is archived, so a second removal waits and then
    // finds no tag.
    let mut tx = service.begin(cx).await?;
    let tag =
        sqlx::query("SELECT entity_key, version FROM loops.demo_record WHERE slug = $1 FOR UPDATE")
            .bind(SLUG)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
    let Some(tag) = tag else {
        tx.rollback().await.map_err(unavailable)?;
        return Ok(DemoRemoval::default());
    };
    let key: String = tag.try_get("entity_key").map_err(unavailable)?;
    let tagged: i64 = tag.try_get("version").map_err(unavailable)?;
    let archived = match Version::try_from(tagged) {
        Ok(expected) => match LoopsService::archive(&service, cx, &key, Some(expected)).await {
            Ok(_) => true,
            // Edited since, archived or gone, or not the caller's to archive: kept.
            Err(
                LoopsError::VersionConflict { .. }
                | LoopsError::LoopNotActive(_)
                | LoopsError::NotFound
                | LoopsError::Forbidden
                | LoopsError::NotOwner,
            ) => false,
            Err(e) => {
                tx.rollback().await.map_err(unavailable)?;
                return Err(e);
            }
        },
        Err(_) => false,
    };
    sqlx::query("DELETE FROM loops.demo_record WHERE slug = $1")
        .bind(SLUG)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(if archived {
        DemoRemoval {
            removed: 1,
            kept: 0,
        }
    } else {
        DemoRemoval {
            removed: 0,
            kept: 1,
        }
    })
}

/// How many tags the module holds (a tagged loop counts whether or not it was later archived or
/// edited).
///
/// # Errors
/// [`LoopsError::Unavailable`] when the store does not answer.
pub async fn demo_status(deps: &LoopsDeps) -> Result<u64, LoopsError> {
    let cx = Ctx::system("loops.demo", deps.clock.clone());
    let service = Service::new(deps.clone());
    let mut tx = service.begin(&cx).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
