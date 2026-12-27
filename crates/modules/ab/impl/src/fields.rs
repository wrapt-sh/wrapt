//! The query registry of the experiment list (ABT-FR-38): the filters `owner`, `surface`,
//! `property`, `metric`, `decision`, `has_alert`, `needs_decision`, `origin_task`, `status` and
//! the text search over title, hypothesis, metric names and decision rationale (ABT-FR-39).

use std::sync::OnceLock;

use wrapt_core::query::SortDir;
use wrapt_http::query::{Field, FieldRegistry, FieldRegistryBuilder, FieldType, Lifecycle};

/// The newest decision of an experiment.
macro_rules! latest_decision {
    ($column:literal) => {
        concat!(
            "(SELECT d.",
            $column,
            " FROM experiments.decision d WHERE d.experiment_id = e.id \
             ORDER BY d.decided_at DESC, d.id DESC LIMIT 1)"
        )
    };
}

/// The newest result snapshot of an experiment.
macro_rules! latest_snapshot {
    ($column:literal) => {
        concat!(
            "(SELECT s.",
            $column,
            " FROM experiments.result_snapshot s WHERE s.experiment_id = e.id \
             ORDER BY s.computed_at DESC, s.id DESC LIMIT 1)"
        )
    };
}

const OPEN_ALERT: &str = "EXISTS(SELECT 1 FROM experiments.alert a WHERE a.experiment_id = e.id AND a.resolved_at IS NULL)";

/// The columns of a registry row (alias `e`).
pub(crate) const SUMMARY_SELECT: &str = concat!(
    "e.id, e.number, e.version, e.title, e.status, e.surface, e.owner_id, e.origin_task_key, \
     e.updated_at, e.project_id, COALESCE(e.stopped_at, e.planned_end_at) AS end_date, ",
    latest_snapshot!("stats"),
    " AS stats, ",
    latest_snapshot!("decision_grade"),
    " AS grade, ",
    latest_decision!("outcome"),
    " AS decision, EXISTS(SELECT 1 FROM experiments.alert a WHERE a.experiment_id = e.id \
     AND a.resolved_at IS NULL) AS has_alert"
);

fn registry() -> FieldRegistry {
    let fields = [
        Field::new("title", FieldType::Text, "e.title").sortable(),
        Field::new(
            "status",
            FieldType::Enum(&[
                "draft", "review", "running", "stopped", "decided", "archived",
            ]),
            "e.status",
        )
        .groupable(),
        Field::new("owner", FieldType::User, "e.owner_id").groupable(),
        Field::new("surface", FieldType::Enum(&["web", "product"]), "e.surface").groupable(),
        Field::new("property", FieldType::Text, "e.property_slug").nullable(),
        Field::new(
            "metric",
            FieldType::TextArray,
            "ARRAY(SELECT x FROM experiments.experiment_metric m, \
             LATERAL unnest(ARRAY[m.metric_key, m.metric_name]) x \
             WHERE m.experiment_id = e.id AND x IS NOT NULL)",
        ),
        Field::new(
            "decision",
            FieldType::Enum(&["ship", "rollback", "iterate"]),
            latest_decision!("outcome"),
        )
        .nullable(),
        Field::new("has_alert", FieldType::Bool, OPEN_ALERT),
        Field::new(
            "needs_decision",
            FieldType::Bool,
            "(e.status = 'stopped' AND NOT EXISTS(SELECT 1 FROM experiments.decision d WHERE d.experiment_id = e.id))",
        ),
        Field::new("origin_task", FieldType::Text, "e.origin_task_key"),
        Field::new("created_at", FieldType::Instant, "e.created_at").sortable(),
        Field::new("updated_at", FieldType::Instant, "e.updated_at").sortable(),
        Field::new("number", FieldType::Number, "e.number").sortable(),
        Field::new("project", FieldType::Id, "e.project_id").nullable(),
    ];
    let builder = FieldRegistry::builder("ab", "experiments.experiment", "e")
        .id_column("e.id")
        .number_column("e.number")
        // `archived` is a status here: archived experiments belong to the Past view.
        .lifecycle(Lifecycle {
            archived_at: None,
            deleted_at: Some("e.deleted_at"),
        });
    fields
        .into_iter()
        .fold(builder, FieldRegistryBuilder::field)
        .default_sort("updated_at", SortDir::Desc)
        .text_search(&[
            "e.title",
            "e.hypothesis",
            "(SELECT string_agg(m.metric_name, ' ') FROM experiments.experiment_metric m WHERE m.experiment_id = e.id)",
            "(SELECT string_agg(d.rationale, ' ') FROM experiments.decision d WHERE d.experiment_id = e.id)",
        ])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the A/B experiment registry is invalid: {e}"))
}

/// The experiment registry, initialised once.
pub(crate) fn experiments() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(registry)
}
