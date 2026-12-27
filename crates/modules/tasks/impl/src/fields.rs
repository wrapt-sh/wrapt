//! ADR-0031 Tasks fields, defaults and viewer-scoped expressions for the platform compiler.

use std::sync::OnceLock;
use wrapt_core::query::SortDir;
use wrapt_http::query::{ContainsSql, Field, FieldRegistry, FieldType, Lifecycle};

/// The summary columns used by both the runner and its EXPLAIN/benchmark tests.
pub(crate) const SUMMARY_COLUMNS: &str = "t.id, t.number, t.title, t.status, t.priority, t.visibility, t.assignee_id, t.platform_project_id, t.type_key, t.due_date, t.rank, t.updated_at, t.version";

/// Status groups follow the board, with suggestion triage last.
pub(crate) const STATUSES: &[&str] = &[
    "backlog",
    "todo",
    "in_progress",
    "in_review",
    "done",
    "canceled",
    "suggested",
];
const TYPES: &[&str] = &["dev", "ab", "sales", "mkt", "infra", "harness"];
const PRIORITIES: &[&str] = &["urgent", "high", "medium", "low", "none"];
const DUE_BUCKETS: &[&str] = &[
    "overdue",
    "today",
    "this_week",
    "next_week",
    "later",
    "earlier",
];

/// Closed tasks and unaccepted suggestions never block other work.
const NON_BLOCKING_STATUSES_SQL: &str = "('done','canceled','suggested')";

/// The common EXISTS prefix; each caller appends the viewer's Content predicate and `)`.
pub(crate) fn blocked_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| format!("EXISTS(SELECT 1 FROM tasks.relation rel JOIN tasks.task b ON b.id=rel.from_id WHERE rel.to_id=t.id AND rel.kind='blocks' AND b.deleted_at IS NULL AND b.archived_at IS NULL AND b.status NOT IN {NON_BLOCKING_STATUSES_SQL} AND "))
}

fn blocked_field_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| format!("{}{{visible:b}})", blocked_sql()))
}

const STATUS_CATEGORY_SQL: &str = "CASE t.status WHEN 'backlog' THEN 'backlog' WHEN 'todo' THEN 'unstarted' WHEN 'in_progress' THEN 'started' WHEN 'in_review' THEN 'started' WHEN 'done' THEN 'completed' WHEN 'canceled' THEN 'canceled' ELSE 'triage' END";
const PRIORITY_SQL: &str = "CASE t.priority WHEN 1 THEN 'urgent' WHEN 2 THEN 'high' WHEN 3 THEN 'medium' WHEN 4 THEN 'low' ELSE 'none' END";
const LABELS_SQL: &str = "ARRAY(SELECT l.name FROM tasks.task_label tl JOIN tasks.label l ON l.id = tl.label_id WHERE tl.task_id = t.id)";
/// The label filter's `EXISTS` probe (PF-03): the exact name next to the lowercased predicate that
/// `label_name (lower(name))` and `task_label_label` can drive.
const LABELS_CONTAINS: ContainsSql = ContainsSql {
    prefix: "EXISTS(SELECT 1 FROM tasks.task_label tl JOIN tasks.label l ON l.id = tl.label_id WHERE tl.task_id = t.id AND ",
    suffix: ")",
    value: "l.name",
    lowered: "lower(l.name)",
};
const LABEL_GROUP_SQL: &str = "(SELECT l.name AS v, lower(l.name) AS o FROM tasks.task_label tl JOIN tasks.label l ON l.id = tl.label_id WHERE tl.task_id = t.id)";
const PARENT_GROUP_SQL: &str = "(SELECT 'T-' || p.number AS v, p.number AS o FROM tasks.task p WHERE p.id = t.parent_id AND p.deleted_at IS NULL AND {visible:p})";
const DUE_BUCKET_SQL: &str = "(SELECT CASE WHEN t.due_date IS NULL THEN NULL WHEN t.due_date < {date:today} THEN CASE WHEN t.status IN ('done','canceled') THEN 'earlier' ELSE 'overdue' END WHEN t.due_date = {date:today} THEN 'today' WHEN t.due_date <= {date:end_of_week} THEN 'this_week' WHEN t.due_date <= {date:end_of_week} + 7 THEN 'next_week' ELSE 'later' END AS v)";
const HAS_CHILDREN_SQL: &str = "EXISTS(SELECT 1 FROM tasks.task c WHERE c.parent_id = t.id AND c.deleted_at IS NULL AND {visible:c})";
const SOURCE_KIND_SQL: &str = "CASE split_part(t.source_ref, '-', 1) WHEN 'M' THEN 'meeting' WHEN 'L' THEN 'loop' WHEN 'TH' THEN 'thread' WHEN 'C' THEN 'crm' WHEN 'P' THEN 'crm' WHEN 'D' THEN 'crm' WHEN 'N' THEN 'note' WHEN 'T' THEN 'task' WHEN 'AB' THEN 'ab' ELSE 'other' END";
// `.jsonb_key` below opts a field into `t.custom @> ...` filters (the `task_custom` GIN index):
// only selects and multi-selects that `validate_custom` always validates, so their stored values
// are strings. A field that may hold unvalidated values keeps text extraction.
const CUSTOM_REPOS_SQL: &str = "ARRAY(SELECT jsonb_array_elements_text(COALESCE(NULLIF(t.custom->'repos', 'null'::jsonb), '[]'::jsonb)))";

/// Live pull-request links of the task (ADR-0035). Operators apply outside the expression,
/// so `has_pr` is a Bool over an `EXISTS` and `pr_state` a set of states (plan D12).
const HAS_PR_SQL: &str = "EXISTS(SELECT 1 FROM tasks.code_link c WHERE c.task_id = t.id AND c.kind = 'pr' AND c.removed_at IS NULL)";
const PR_STATE_SQL: &str = "ARRAY(SELECT DISTINCT c.state FROM tasks.code_link c WHERE c.task_id = t.id AND c.kind = 'pr' AND c.removed_at IS NULL)";

fn build() -> FieldRegistry {
    // The card's link flags wait for a graph batch count.
    let builder = FieldRegistry::builder("tasks", "tasks.task", "t")
        .id_column("t.id")
        .number_column("t.number")
        .lifecycle(Lifecycle {
            archived_at: Some("t.archived_at"),
            deleted_at: Some("t.deleted_at"),
        });
    let fields = [
        Field::new("title", FieldType::Text, "t.title").sortable(),
        Field::new("status", FieldType::Enum(STATUSES), "t.status").groupable(),
        Field::new(
            "status_category",
            FieldType::Enum(&[
                "backlog",
                "unstarted",
                "started",
                "completed",
                "canceled",
                "triage",
            ]),
            STATUS_CATEGORY_SQL,
        )
        .groupable(),
        Field::new("type", FieldType::Enum(TYPES), "t.type_key").groupable(),
        Field::new("priority", FieldType::Enum(PRIORITIES), PRIORITY_SQL).groupable(),
        Field::new(
            "priority_rank",
            FieldType::Number,
            "(CASE t.priority WHEN 0 THEN 5 ELSE t.priority END)::bigint",
        )
        .sortable(),
        Field::new("assignee", FieldType::User, "t.assignee_id")
            .nullable()
            .groupable(),
        Field::new("creator", FieldType::User, "t.created_by"),
        Field::new("labels", FieldType::TextArray, LABELS_SQL)
            .contains_sql(LABELS_CONTAINS)
            .group_lateral(LABEL_GROUP_SQL, FieldType::Text, true),
        Field::new("due", FieldType::Date, "t.due_date")
            .nullable()
            .sortable()
            .group_lateral(DUE_BUCKET_SQL, FieldType::Enum(DUE_BUCKETS), false),
        Field::new("created_at", FieldType::Instant, "t.created_at").sortable(),
        Field::new("updated_at", FieldType::Instant, "t.updated_at").sortable(),
        Field::new("completed_at", FieldType::Instant, "t.completed_at")
            .nullable()
            .sortable(),
        Field::new("canceled_at", FieldType::Instant, "t.canceled_at")
            .nullable()
            .sortable(),
        Field::new("archived_at", FieldType::Instant, "t.archived_at")
            .nullable()
            .sortable(),
        Field::new("parent", FieldType::Ref { prefixes: &["T"] }, "t.parent_id")
            .nullable()
            .group_lateral(PARENT_GROUP_SQL, FieldType::Text, true),
        Field::new("has_children", FieldType::Bool, HAS_CHILDREN_SQL),
        Field::new("blocked", FieldType::Bool, blocked_field_sql()),
        Field::new(
            "subscribed",
            FieldType::Bool,
            "EXISTS(SELECT 1 FROM tasks.subscription s WHERE s.task_id = t.id AND s.user_id = {me})",
        ),
        Field::new(
            "source_kind",
            FieldType::Enum(&[
                "meeting", "loop", "thread", "crm", "note", "task", "ab", "other",
            ]),
            SOURCE_KIND_SQL,
        )
        .groupable(),
        Field::new("source_ref", FieldType::Text, "t.source_ref").nullable(),
        Field::new(
            "visibility",
            FieldType::Enum(&["org", "restricted"]),
            "t.visibility",
        ),
        Field::new(
            "custom.kind",
            FieldType::Enum(&["feature", "bug", "chore", "spike"]),
            "t.custom->>'kind'",
        )
        .nullable()
        .groupable()
        .jsonb_key("t.custom", "kind"),
        Field::new(
            "custom.surface",
            FieldType::Enum(&["web", "app", "email", "api", "other"]),
            "t.custom->>'surface'",
        )
        .nullable()
        .groupable()
        .jsonb_key("t.custom", "surface"),
        Field::new("custom.repos", FieldType::TextArray, CUSTOM_REPOS_SQL)
            .jsonb_key("t.custom", "repos"),
        Field::new("has_pr", FieldType::Bool, HAS_PR_SQL),
        Field::new("pr_state", FieldType::TextArray, PR_STATE_SQL),
        Field::new(
            "custom.expected_effect",
            FieldType::Decimal,
            "CASE WHEN jsonb_typeof(t.custom->'expected_effect') = 'number' THEN (t.custom->>'expected_effect')::numeric END",
        )
        .nullable()
        .sortable(),
        Field::new("rank", FieldType::Text, "t.rank").sortable(),
    ];
    fields
        .into_iter()
        .fold(builder, wrapt_http::query::FieldRegistryBuilder::field)
        .default_sort("priority_rank", SortDir::Asc)
        .default_sort("rank", SortDir::Asc)
        .text_search(&["t.title", "t.description_md"])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the Tasks field registry is invalid: {e}"))
}

/// Tasks' static query contract, initialized once.
pub(crate) fn fields() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(build)
}
