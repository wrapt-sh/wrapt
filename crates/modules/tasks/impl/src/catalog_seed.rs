//! The default catalog of a project (ADR-0112, PJ8c types seed): its own task types, type fields
//! and custom field definitions, the project-independent defaults the migrations shipped (PRD-14
//! PRJ-FR-52: a new project takes nothing from another project). [`seed_project`] is the one
//! definition of "the default types". It runs on the `projects.project.created` event (the
//! `tasks.projects` consumer), in the backfill job for every project that holds tasks but no type
//! (the reconciliation that does not depend on retained events), and on first use of a project
//! that has no types (ensure on miss), so a project is never left without a catalog.

use crate::{LateTasks, SCHEMA};
use futures_core::future::BoxFuture;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectCreatedV1};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const PROJECTS_CONSUMER: &str = "tasks.projects";

/// A default task type: key, label, colour, icon, description template, position.
type TypeRow = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i64,
);
/// A default custom field definition: key, label, kind, options (JSON), position.
type FieldRow = (&'static str, &'static str, &'static str, &'static str, i64);

/// The default task types, the same six the migrations ship (project-independent: a new project
/// takes nothing from another project, PRD-14 PRJ-FR-52).
const TYPES: [TypeRow; 6] = [
    (
        "dev",
        "Development",
        "#5E6AD2",
        "code",
        "## Problem\n\n## Proposal\n\n## Acceptance criteria\n",
        0,
    ),
    (
        "ab",
        "A/B test",
        "#A86BC2",
        "flask",
        "## Hypothesis\n\n## Evidence\n\n## Metric and guardrails\n\n## Variants\n\n## Risks\n",
        1,
    ),
    (
        "sales",
        "Sales",
        "#45A887",
        "handshake",
        "## Context\n\n## Ask\n\n## Next step\n",
        2,
    ),
    (
        "mkt",
        "Marketing",
        "#D59748",
        "megaphone",
        "## Goal\n\n## Audience\n\n## Channels\n\n## Measurement\n",
        3,
    ),
    (
        "infra",
        "Infrastructure",
        "#5A94C5",
        "server",
        "## Change\n\n## Risk\n\n## Rollback\n\n## Verification\n",
        4,
    ),
    (
        "harness",
        "Wrapt",
        "#C66A80",
        "sparkles",
        "## Problem\n\n## Proposal\n",
        5,
    ),
];

/// The default task custom field definitions (sixteen).
const FIELDS: [FieldRow; 16] = [
    (
        "kind",
        "Kind",
        "select",
        r#"{"choices":["feature","bug","chore","spike"]}"#,
        0,
    ),
    (
        "repos",
        "Repositories",
        "multi_select",
        r#"{"choices":[],"allow_other":true}"#,
        1,
    ),
    ("component", "Component", "text", "{}", 2),
    ("hypothesis", "Hypothesis", "text", r#"{"max_len":2000}"#, 3),
    ("primary_metric", "Primary metric", "text", "{}", 4),
    ("guardrails", "Guardrails", "text", r#"{"max_lines":2}"#, 5),
    (
        "surface",
        "Surface",
        "select",
        r#"{"choices":["web","app","email","api","other"],"allow_other":false}"#,
        6,
    ),
    ("audience", "Audience", "text", "{}", 7),
    (
        "expected_effect",
        "Expected effect (%)",
        "number",
        r#"{"integer":false,"min":-100,"max":1000}"#,
        8,
    ),
    ("company", "Company", "ref", r#"{"prefixes":["C"]}"#, 9),
    ("contact", "Contact", "ref", r#"{"prefixes":["P"]}"#, 10),
    (
        "next_action_kind",
        "Next action",
        "select",
        r#"{"choices":["follow_up","meeting"],"allow_other":false}"#,
        11,
    ),
    (
        "channels",
        "Channels",
        "multi_select",
        r#"{"choices":[],"allow_other":true}"#,
        12,
    ),
    ("campaign", "Campaign", "text", r#"{"max_len":40}"#, 13),
    ("launch_date", "Launch date", "date", "{}", 14),
    ("target_metric", "Target metric", "text", "{}", 15),
];

/// Which fields a type has, in order: `(type key, field keys)`.
const MAPPINGS: [(&str, &[&str]); 4] = [
    ("dev", &["kind", "repos", "component"]),
    (
        "ab",
        &[
            "hypothesis",
            "primary_metric",
            "guardrails",
            "surface",
            "audience",
            "expected_effect",
        ],
    ),
    ("sales", &["company", "contact", "next_action_kind"]),
    (
        "mkt",
        &["channels", "campaign", "launch_date", "target_metric"],
    ),
];

/// Gives `project` its own default types, type fields and field definitions when it has no task
/// type at all. Returns whether it seeded. Never touches the first project (it keeps the migrated
/// catalog), and never reseeds a project that has types (an administrator may have removed one).
/// Safe to repeat and to race: a transaction lock per project, and every insert is
/// `ON CONFLICT DO NOTHING` on the per-project unique indexes.
///
/// # Errors
/// A database failure.
pub(crate) async fn seed_project(tx: &mut Tx, project: Uuid) -> Result<bool, sqlx::Error> {
    if project == DEFAULT_PROJECT_ID {
        return Ok(false);
    }
    seed_catalog(tx, project).await
}

/// [`seed_project`] for the first project, whose catalog the migrations ship: restores it when a
/// purge that failed after its rows were deleted left it without a task type, so enabling the
/// plugin again leaves the first project able to create tasks (PL7, ADR-0115). Never touches a
/// catalog that has types.
///
/// # Errors
/// A database failure.
pub(crate) async fn restore_default_catalog(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    seed_catalog(tx, DEFAULT_PROJECT_ID).await
}

async fn seed_catalog(tx: &mut Tx, project: Uuid) -> Result<bool, sqlx::Error> {
    let exists = "SELECT EXISTS (SELECT 1 FROM tasks.task_type WHERE project_id = $1)";
    if sqlx::query_scalar(exists)
        .bind(project)
        .fetch_one(&mut **tx)
        .await?
    {
        return Ok(false);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('tasks.catalog:' || $1::text, 0))")
        .bind(project)
        .execute(&mut **tx)
        .await?;
    // Checked again under the lock: a concurrent seed may have finished.
    if sqlx::query_scalar(exists)
        .bind(project)
        .fetch_one(&mut **tx)
        .await?
    {
        return Ok(false);
    }
    for (key, label, color, icon, template, position) in TYPES {
        sqlx::query(
            "INSERT INTO tasks.task_type (key, label, color, icon, template_md, position, project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (project_id, key) DO NOTHING",
        )
        .bind(key)
        .bind(label)
        .bind(color)
        .bind(icon)
        .bind(template)
        .bind(position)
        .bind(project)
        .execute(&mut **tx)
        .await?;
    }
    for (key, label, kind, options, position) in FIELDS {
        sqlx::query(
            "INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, options, required, position, project_id) \
             VALUES ($1, 'task', $2, $3, $4, $5::jsonb, false, $6, $7) \
             ON CONFLICT (project_id, entity_type, key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(key)
        .bind(label)
        .bind(kind)
        .bind(options)
        .bind(position)
        .bind(project)
        .execute(&mut **tx)
        .await?;
    }
    for (type_key, fields) in MAPPINGS {
        for (position, field_key) in (0_i64..).zip(fields) {
            sqlx::query(
                "INSERT INTO tasks.type_field (type_key, field_key, position, rule, project_id) \
                 VALUES ($1, $2, $3, '{}', $4) ON CONFLICT (project_id, type_key, field_key) DO NOTHING",
            )
            .bind(type_key)
            .bind(field_key)
            .bind(position)
            .bind(project)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(true)
}

/// The projects that hold tasks but no task type, which the composite key of release 3 cannot
/// accept: the reconciliation of the backfill, from Tasks' own rows (no creation event needed).
///
/// # Errors
/// A database failure.
pub(crate) async fn unseeded_projects(tx: &mut Tx) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT t.platform_project_id FROM tasks.task t \
          WHERE t.platform_project_id IS NOT NULL AND t.platform_project_id <> $1 \
            AND NOT EXISTS (SELECT 1 FROM tasks.task_type y WHERE y.project_id = t.platform_project_id) \
          ORDER BY 1",
    )
    .bind(DEFAULT_PROJECT_ID)
    .fetch_all(&mut **tx)
    .await
}

/// Seeds the catalog of every new project, and (replaying the log) of every existing one.
#[must_use]
pub fn projects_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        PROJECTS_CONSUMER,
        EventFilter::Types(vec![wrapt_projects_api::events::PROJECT_CREATED]),
        Arc::new(Projects(late)),
    )
}

struct Projects(LateTasks);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the tasks catalog is unavailable")
}

impl EventHandler for Projects {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the project event version is unknown",
                ));
            }
            // Reads wait for Tasks to be wired, like the other consumers. The module gate does not
            // apply: a project must not miss its catalog because Tasks was off when it was made.
            self.0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let created: ProjectCreatedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the project event payload is unknown"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            seed_project(&mut tx, created.project_id)
                .await
                .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
