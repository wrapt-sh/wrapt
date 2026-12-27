//! The `crm.projects` consumer (ADR-0112): a new project gets its default pipeline,
//! so the CRM works there with no manual seed. The default is the seed's stage ladder with a
//! manual value mode in the project's currency; an admin edits it afterwards. It is idempotent:
//! a project that already has a pipeline (the Default project keeps the migrated one, a replayed
//! event finds the one it made) is left alone.
//!
//! Custom field definitions are not copied yet: `custom_field_def (entity_type, key)` is unique
//! workspace-wide until the contract step (PJ8, ADR-0112 "Migration"), so a second project cannot
//! hold the seed's keys. They follow with the per-project unique index becoming the only one.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_projects_api::ProjectCreatedV1;

use crate::{LateCrm, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const PROJECTS_CONSUMER: &str = "crm.projects";

/// The `crm.projects` consumer over the late-bound CRM handles.
#[must_use]
pub fn projects_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        PROJECTS_CONSUMER,
        EventFilter::Types(vec!["projects.project.created"]),
        Arc::new(Projects(late)),
    )
}

struct Projects(LateCrm);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the crm project provisioning is unavailable")
}

/// The default stages: key, name, kind, win probability (the pricing ladder of the seed).
const STAGES: [(&str, &str, &str, i32); 6] = [
    ("inbound", "Inbound", "open", 10),
    ("contacted", "Contacted", "open", 35),
    ("demo", "Demo", "open", 55),
    ("pilot", "Pilot", "open", 80),
    ("won", "Won", "won", 100),
    ("lost", "Lost", "lost", 0),
];

/// The slug of a project's default pipeline: `sales-<project slug>`, at most 64 characters.
fn pipeline_slug(project_slug: &str) -> String {
    let mut slug = format!("sales-{project_slug}");
    slug.truncate(64);
    slug.trim_end_matches('-').to_owned()
}

/// Creates the default pipeline of `project` when it has none. Returns whether it made one.
///
/// # Errors
/// A database failure.
pub(crate) async fn provision(
    tx: &mut Tx,
    project: Uuid,
    project_slug: &str,
) -> Result<bool, sqlx::Error> {
    let has: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM crm.pipeline WHERE project_id = $1)")
            .bind(project)
            .fetch_one(&mut **tx)
            .await?;
    if has {
        return Ok(false);
    }
    let id = Uuid::now_v7();
    let made: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO crm.pipeline (id, slug, name, value_mode, lost_reasons, project_id) \
         VALUES ($1, $2, 'Sales', 'manual', \
                 ARRAY['No budget', 'Chose a competitor', 'Building in-house', 'No response', 'Not a fit'], $3) \
         ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(id)
    .bind(pipeline_slug(project_slug))
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(id) = made else { return Ok(false) };
    for (position, (key, name, kind, pct)) in (0_i64..).zip(STAGES) {
        sqlx::query(
            "INSERT INTO crm.stage (id, pipeline_id, key, name, position, kind, win_probability_pct) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(key)
        .bind(name)
        .bind(position)
        .bind(kind)
        .bind(pct)
        .execute(&mut **tx)
        .await?;
    }
    Ok(true)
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
            // Reads wait for the CRM to be wired, like the other consumers.
            self.0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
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
            provision(&mut tx, created.project_id, &created.slug)
                .await
                .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
