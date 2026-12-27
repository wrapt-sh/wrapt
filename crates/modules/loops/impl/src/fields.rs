//! The Loops field registry for the platform query compiler (ADR-0004 D14, D16).

use std::sync::OnceLock;

use wrapt_core::query::SortDir;
use wrapt_http::query::{Field, FieldRegistry, FieldType, Lifecycle};

const STATUSES: &[&str] = &["draft", "active", "paused", "archived"];
const CLASSES: &[&str] = &["workflow", "agent", "sandbox"];
const RUN_STATUSES: &[&str] = &[
    "queued",
    "running",
    "succeeded",
    "needs_review",
    "failed",
    "skipped",
    "cancelled",
    "timed_out",
    "test",
];
const PAUSE_CAUSES: &[&str] = &["manual", "auto_failures", "permission_revoked", "frozen"];

/// The class of the newest version (the draft, else the current one).
const CLASS_SQL: &str = "(SELECT v.class FROM loops.loop_version v \
    WHERE v.id = COALESCE(l.draft_version_id, l.current_version_id))";

/// Whether the loop has a run in progress: queued or running, any mode (HL4, Home's Live now).
const RUNNING_SQL: &str = "EXISTS (SELECT 1 FROM loops.run r \
    WHERE r.loop_id = l.id AND r.status IN ('queued', 'running'))";

fn build() -> FieldRegistry {
    FieldRegistry::builder("loops", "loops.loop", "l")
        .id_column("l.id")
        .number_column("l.number")
        .lifecycle(Lifecycle {
            archived_at: Some("l.archived_at"),
            deleted_at: Some("l.deleted_at"),
        })
        .field(Field::new("name", FieldType::Text, "l.name").sortable())
        .field(
            Field::new("status", FieldType::Enum(STATUSES), "l.status")
                .sortable()
                .groupable(),
        )
        .field(
            Field::new("owner", FieldType::User, "l.owner_id")
                .sortable()
                .groupable(),
        )
        .field(Field::new("class", FieldType::Enum(CLASSES), CLASS_SQL).groupable())
        .field(Field::new("running", FieldType::Bool, RUNNING_SQL))
        .field(Field::new("task", FieldType::Text, "l.task_ref").nullable())
        .field(Field::new("created_at", FieldType::Instant, "l.created_at").sortable())
        .field(Field::new("updated_at", FieldType::Instant, "l.updated_at").sortable())
        .field(
            Field::new(
                "last_run_status",
                FieldType::Enum(RUN_STATUSES),
                "l.last_run_status",
            )
            .nullable()
            .sortable()
            .groupable(),
        )
        .field(
            Field::new("last_run_at", FieldType::Instant, "l.last_run_at")
                .nullable()
                .sortable(),
        )
        .field(
            Field::new(
                "paused_cause",
                FieldType::Enum(PAUSE_CAUSES),
                "l.paused_cause",
            )
            .nullable()
            .groupable(),
        )
        .field(
            Field::new("archived_at", FieldType::Instant, "l.archived_at")
                .nullable()
                .sortable(),
        )
        .default_sort("created_at", SortDir::Desc)
        .text_search(&["l.name"])
        .linked()
        .build()
        // The registry is a constant of this crate; its construction is covered by tests.
        .unwrap_or_else(|e| panic!("the loops field registry is invalid: {e}"))
}

/// The loops field registry, built once.
pub(crate) fn fields() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(build)
}
