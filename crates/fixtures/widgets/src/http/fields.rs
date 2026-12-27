//! The widgets field registry (ADR-0004 D14, D16).

use std::sync::OnceLock;

use wrapt_core::query::SortDir;
use wrapt_http::query::{Field, FieldRegistry, FieldType, Lifecycle};

/// The declared widget statuses, in board order.
pub const STATUSES: &[&str] = &["todo", "doing", "done"];

fn build() -> FieldRegistry {
    FieldRegistry::builder("widgets", "fx_widgets.widget", "w")
        .id_column("w.id")
        .number_column("w.number")
        .lifecycle(Lifecycle {
            archived_at: Some("w.archived_at"),
            deleted_at: Some("w.deleted_at"),
        })
        .field(Field::new("title", FieldType::Text, "w.title").sortable())
        .field(Field::new("note", FieldType::Text, "w.note").nullable())
        .field(
            Field::new("status", FieldType::Enum(STATUSES), "w.status")
                .sortable()
                .groupable(),
        )
        .field(
            Field::new("priority", FieldType::Number, "w.priority")
                .nullable()
                .sortable()
                .groupable(),
        )
        .field(
            Field::new("due_on", FieldType::Date, "w.due_on")
                .nullable()
                .sortable(),
        )
        .field(Field::new("created_at", FieldType::Instant, "w.created_at").sortable())
        .field(Field::new("updated_at", FieldType::Instant, "w.updated_at").sortable())
        .field(
            Field::new("assignee", FieldType::User, "w.assignee")
                .nullable()
                .sortable()
                .groupable(),
        )
        .field(
            Field::new(
                "gadget",
                FieldType::Ref { prefixes: &["GD"] },
                "w.gadget_id",
            )
            .nullable(),
        )
        .field(Field::new("labels", FieldType::TextArray, "w.labels"))
        .field(
            Field::new("archived_at", FieldType::Instant, "w.archived_at")
                .nullable()
                .sortable(),
        )
        .default_sort("created_at", SortDir::Desc)
        .text_search(&["w.title", "w.note"])
        .linked()
        .build()
        // The registry is a constant of this crate; its construction is covered by tests.
        .unwrap_or_else(|e| panic!("the widgets field registry is invalid: {e}"))
}

/// The widgets field registry, built once.
#[must_use]
pub fn fields() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(build)
}
