//! The query registries of companies, deals and people (CC4 D5, ADR-0004 D14). Every field reads
//! the stored rows; mirrored task data is filter-only and per viewer: the service writes the
//! task ids the viewer can read into the transaction setting `crm.readable_tasks` before it runs
//! a query, and the deal fields below match only linked tasks in that list.
//! Email is deliberately not a field: a filter on it would be an oracle (D5).

use std::sync::OnceLock;

use wrapt_core::query::SortDir;
use wrapt_http::query::{Field, FieldRegistry, FieldType, Lifecycle};

/// The transaction setting that holds the viewer's readable linked task ids.
pub(crate) const READABLE_TASKS_SETTING: &str = "crm.readable_tasks";

const STAGES: &[&str] = &["inbound", "contacted", "demo", "pilot", "won", "lost"];
const COMPANY_STATUSES: &[&str] = &["active", "hidden", "merged"];
const ORIGINS: &[&str] = &[
    "manual", "meeting", "loop", "import", "product", "stripe", "web_form",
];
const RELATIONSHIPS: &[&str] = &[
    "customer", "prospect", "partner", "vendor", "investor", "other",
];

/// The company's open, live deal.
macro_rules! open_deal {
    ($($select:literal),+) => {
        concat!(
            "(SELECT ", $($select,)+ " FROM crm.deal od JOIN crm.stage os ON os.id = od.stage_id \
             WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL \
             ORDER BY od.created_at, od.id LIMIT 1)"
        )
    };
}

const HAS_OPEN_DEAL: &str = "EXISTS(SELECT 1 FROM crm.deal od WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL)";

/// The same predicate as `HAS_OPEN_DEAL`, as a literal for `concat!`.
macro_rules! has_open_deal {
    () => {
        "EXISTS(SELECT 1 FROM crm.deal od WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL)"
    };
}

/// The tasks the viewer can read, as an array; null (no match) when the setting is unset.
macro_rules! readable_tasks {
    () => {
        "string_to_array(NULLIF(current_setting('crm.readable_tasks', true), ''), ',')::uuid[]"
    };
}

/// A linked task that is the deal's current or a candidate next action for this viewer.
macro_rules! next_action_rows {
    ($select:literal) => {
        concat!(
            "(SELECT ",
            $select,
            " FROM crm.linked_task lt WHERE lt.deal_id = d.id \
             AND lt.next_action_kind IS NOT NULL AND lt.status NOT IN ('done', 'canceled') \
             AND lt.task_id = ANY(",
            readable_tasks!(),
            ") \
             ORDER BY lt.due_date NULLS LAST, lt.set_at, lt.task_id LIMIT 1)"
        )
    };
}

/// The "Existing customer" checkbox of the company alias, as a literal for `concat!`, never NULL
/// (so a negated filter keeps companies without it).
macro_rules! existing_customer {
    ($alias:literal) => {
        concat!(
            "COALESCE(",
            $alias,
            ".custom->>'existing_customer' = 'true', false)"
        )
    };
}

macro_rules! custom_number {
    ($alias:literal, $key:literal) => {
        concat!(
            "CASE WHEN jsonb_typeof(",
            $alias,
            ".custom->'",
            $key,
            "') = 'number' THEN (",
            $alias,
            ".custom->>'",
            $key,
            "')::numeric::bigint END"
        )
    };
}

macro_rules! custom_list {
    ($alias:literal, $key:literal) => {
        concat!(
            "ARRAY(SELECT jsonb_array_elements_text(CASE WHEN jsonb_typeof(",
            $alias,
            ".custom->'",
            $key,
            "') = 'array' THEN ",
            $alias,
            ".custom->'",
            $key,
            "' ELSE '[]'::jsonb END))"
        )
    };
}

const COMPANY_RELEVANT: &str = concat!(
    "(c.status = 'active' AND (c.owner_id IS NOT NULL OR ",
    "EXISTS(SELECT 1 FROM crm.deal od WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL) OR ",
    "EXISTS(SELECT 1 FROM crm.company_summary cs WHERE cs.company_id = c.id AND ",
    "(cs.last_meeting_at >= {date:-90d} OR (cs.next_meeting_at >= {date:today} AND cs.next_meeting_at < {date:+91d})))))"
);

/// The membership rule of the `customers` view (CC5 D8, CRM-FR-27): an active company that is a
/// customer by hand or has a paying or past-due customer in Revenue.
const COMPANY_CUSTOMER: &str = concat!(
    "(c.status = 'active' AND (c.relationship = 'customer' OR ",
    "EXISTS(SELECT 1 FROM crm.company_summary cs WHERE cs.company_id = c.id AND ",
    "jsonb_array_length(cs.customer_of) > 0)))"
);

/// Select list of a company row (alias `c`).
pub(crate) const COMPANY_SELECT: &str = concat!(
    "c.id, c.number, c.name, c.status, c.owner_id, c.created_at, c.updated_at, ",
    "COALESCE(c.relationship, CASE WHEN EXISTS(SELECT 1 FROM crm.deal od WHERE od.company_id = c.id \
     AND od.status = 'open' AND od.deleted_at IS NULL) THEN 'prospect' END) AS relationship, ",
    "(SELECT cd.domain FROM crm.company_domain cd WHERE cd.company_id = c.id \
     ORDER BY cd.is_primary DESC, cd.domain LIMIT 1) AS primary_domain, ",
    open_deal!("'D-' || od.number"),
    " AS open_deal, ",
    open_deal!("os.key"),
    " AS open_stage, ",
    open_deal!("od.id"),
    " AS open_deal_id, ",
    open_deal!("od.value_cents"),
    " AS open_value_cents, ",
    open_deal!("od.value_one_time_cents"),
    " AS open_one_time_cents, ",
    open_deal!("(od.value_cents * os.win_probability_pct * 2 + 100) / 200"),
    " AS open_weighted_cents, ",
    "(SELECT 'D-' || cdl.number FROM crm.deal cdl WHERE cdl.company_id = c.id AND cdl.status IN ('won', 'lost') \
     AND cdl.deleted_at IS NULL AND NOT ",
    has_open_deal!(),
    " ORDER BY cdl.closed_at DESC NULLS LAST, cdl.number DESC LIMIT 1) AS closed_deal, ",
    "(SELECT cs2.key FROM crm.deal cdl JOIN crm.stage cs2 ON cs2.id = cdl.stage_id WHERE cdl.company_id = c.id \
     AND cdl.status IN ('won', 'lost') AND cdl.deleted_at IS NULL AND NOT ",
    has_open_deal!(),
    " ORDER BY cdl.closed_at DESC NULLS LAST, cdl.number DESC LIMIT 1) AS closed_stage, ",
    custom_list!("c", "use_cases"),
    " AS use_cases, ",
    custom_number!("c", "seats"),
    " AS seats, ",
    "(SELECT cs.last_activity_at FROM crm.company_summary cs WHERE cs.company_id = c.id) AS last_activity_at, ",
    "(SELECT cs.last_meeting_at FROM crm.company_summary cs WHERE cs.company_id = c.id) AS last_meeting_at, ",
    "(SELECT cs.next_meeting_at FROM crm.company_summary cs WHERE cs.company_id = c.id) AS next_meeting_at"
);

// `.jsonb_key` opts a company field into `c.custom @> ...` filters (the `company_custom` GIN
// index): multi-selects and a checkbox that `custom::merge` always validates as strings or a
// boolean. `custom.support_channels` is hidden by `visible_if`, so its stored values are not
// validated (`[1]` is accepted); it and `custom.existing_customer` (two keys, a legacy shim) keep
// text extraction.
fn companies_registry() -> FieldRegistry {
    let fields = [
        Field::new("name", FieldType::Text, "c.name").sortable(),
        Field::new("source", FieldType::Text, "c.source")
            .nullable()
            .sortable(),
        Field::new("status", FieldType::Enum(COMPANY_STATUSES), "c.status").groupable(),
        Field::new("origin", FieldType::Enum(ORIGINS), "c.origin").groupable(),
        Field::new(
            "relationship",
            FieldType::Enum(RELATIONSHIPS),
            "COALESCE(c.relationship, CASE WHEN EXISTS(SELECT 1 FROM crm.deal od WHERE od.company_id = c.id \
             AND od.status = 'open' AND od.deleted_at IS NULL) THEN 'prospect' END)",
        )
        .nullable()
        .groupable(),
        Field::new("owner", FieldType::User, "c.owner_id")
            .nullable()
            .groupable(),
        Field::new("stage", FieldType::Enum(STAGES), open_deal!("os.key"))
            .nullable()
            .groupable(),
        Field::new("deal_owner", FieldType::User, open_deal!("od.owner_id"))
            .nullable()
            .groupable(),
        Field::new("has_open_deal", FieldType::Bool, HAS_OPEN_DEAL),
        Field::new(
            "last_activity_at",
            FieldType::Instant,
            "(SELECT cs.last_activity_at FROM crm.company_summary cs WHERE cs.company_id = c.id)",
        )
        .nullable()
        .sortable(),
        Field::new("created_at", FieldType::Instant, "c.created_at").sortable(),
        Field::new("updated_at", FieldType::Instant, "c.updated_at").sortable(),
        Field::new(
            "custom.org_size",
            FieldType::Number,
            custom_number!("c", "org_size"),
        )
        .nullable()
        .sortable(),
        Field::new(
            "custom.seats",
            FieldType::Number,
            custom_number!("c", "seats"),
        )
        .nullable()
        .sortable(),
        Field::new(
            "custom.use_cases",
            FieldType::TextArray,
            custom_list!("c", "use_cases"),
        )
        .jsonb_key("c.custom", "use_cases"),
        Field::new(
            "custom.support_channels",
            FieldType::TextArray,
            custom_list!("c", "support_channels"),
        ),
        Field::new(
            "custom.industry",
            FieldType::TextArray,
            custom_list!("c", "industry"),
        )
        .jsonb_key("c.custom", "industry"),
        Field::new(
            "custom.regions",
            FieldType::TextArray,
            custom_list!("c", "regions"),
        )
        .jsonb_key("c.custom", "regions"),
        Field::new(
            "custom.languages",
            FieldType::TextArray,
            custom_list!("c", "languages"),
        )
        .jsonb_key("c.custom", "languages"),
        Field::new(
            "custom.existing_customer",
            FieldType::Bool,
            existing_customer!("c"),
        )
        .jsonb_key("c.custom", "existing_customer"),
        // The membership rule of the `relevant` view (D5); the views module combines it.
        Field::new("relevant", FieldType::Bool, COMPANY_RELEVANT),
        // The membership rule of the `customers` view.
        Field::new("customer", FieldType::Bool, COMPANY_CUSTOMER),
        // The project (ADR-0112).
        Field::new("project", FieldType::Id, "c.project_id"),
        // Filter-only: the CRM has adopted the company (the service ANDs it into every list).
        Field::new("adopted", FieldType::Bool, "(c.origin <> 'directory')"),
    ];
    let builder = FieldRegistry::builder("crm", "crm.company", "c")
        .id_column("c.id")
        .number_column("c.number")
        .lifecycle(Lifecycle {
            archived_at: Some("c.archived_at"),
            deleted_at: Some("c.deleted_at"),
        });
    fields
        .into_iter()
        .fold(builder, wrapt_http::query::FieldRegistryBuilder::field)
        .default_sort("name", SortDir::Asc)
        .text_search(&[
            "c.name",
            "(SELECT string_agg(cd.domain, ' ') FROM crm.company_domain cd WHERE cd.company_id = c.id)",
        ])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the CRM company registry is invalid: {e}"))
}

/// The company registry, initialised once.
pub(crate) fn companies() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(companies_registry)
}

/// The company of a deal row (alias `d`), as one JSON object for the card.
macro_rules! deal_company {
    ($select:expr) => {
        concat!(
            "(SELECT ",
            $select,
            " FROM crm.company dc WHERE dc.id = d.company_id)"
        )
    };
}

/// The columns of a deal card (alias `d`); the viewer-scoped parts are added afterwards.
macro_rules! deal_card_columns {
    () => {
        concat!(
            "d.id, d.number, d.version, d.status, d.rank, d.owner_id, d.value_cents, d.stage_entered_at, \
             d.lost_reason, d.closed_at, d.company_id, \
             (SELECT s.key FROM crm.stage s WHERE s.id = d.stage_id) AS stage_key, ",
            deal_company!("dc.number"), " AS company_number, ",
            deal_company!("dc.name"), " AS company_name, ",
            deal_company!(custom_number!("dc", "seats")), " AS seats, ",
            deal_company!(custom_list!("dc", "use_cases")), " AS use_cases, ",
            deal_company!(existing_customer!("dc")), " AS existing_customer"
        )
    };
}

/// Select list of a deal card.
pub(crate) const DEAL_CARD_SELECT: &str = deal_card_columns!();

/// The columns of a board card read in the grouped board statement (alias `d`): the deal itself,
/// with `company_id` so the company's parts are read once for all cards afterwards
/// ([`BOARD_COMPANY_SELECT`]), plus the window aggregates of each stage's whole filtered set:
/// the count, the summed values and the cards without a value.
pub(crate) const BOARD_GROUPED_SELECT: &str = "d.id, d.number, d.version, d.status, d.rank, d.owner_id, d.value_cents, d.stage_entered_at, \
     d.lost_reason, d.closed_at, d.company_id, \
     (SELECT s.key FROM crm.stage s WHERE s.id = d.stage_id) AS stage_key, \
     count(*) OVER (PARTITION BY d.stage_id) AS col_count, \
     COALESCE(sum(d.value_cents) OVER (PARTITION BY d.stage_id), 0)::bigint AS col_value, \
     COALESCE(sum(d.value_one_time_cents) OVER (PARTITION BY d.stage_id), 0)::bigint AS col_one_time, \
     COALESCE(sum(CASE (SELECT s.kind FROM crm.stage s WHERE s.id = d.stage_id) \
         WHEN 'won' THEN d.value_cents \
         WHEN 'open' THEN (d.value_cents * (SELECT s.win_probability_pct FROM crm.stage s WHERE s.id = d.stage_id) * 2 + 100) / 200 \
         END) OVER (PARTITION BY d.stage_id), 0)::bigint AS col_weighted, \
     count(*) FILTER (WHERE d.value_cents IS NULL AND d.value_one_time_cents IS NULL) \
         OVER (PARTITION BY d.stage_id) AS col_without_value";

/// The company parts of board cards, one row per company (alias `dc`), read in one statement.
pub(crate) const BOARD_COMPANY_SELECT: &str = concat!(
    "dc.id, dc.number, dc.name, ",
    custom_number!("dc", "seats"),
    " AS seats, ",
    custom_list!("dc", "use_cases"),
    " AS use_cases, ",
    existing_customer!("dc"),
    " AS existing_customer"
);

fn deals_registry() -> FieldRegistry {
    let fields = [
        Field::new("company", FieldType::Ref { prefixes: &["C"] }, "d.company_id"),
        Field::new(
            "pipeline",
            FieldType::Text,
            "(SELECT p.slug FROM crm.pipeline p WHERE p.id = d.pipeline_id)",
        ),
        Field::new(
            "stage",
            FieldType::Enum(STAGES),
            "(SELECT s.key FROM crm.stage s WHERE s.id = d.stage_id)",
        )
        .groupable(),
        Field::new(
            "stage_kind",
            FieldType::Enum(&["open", "won", "lost"]),
            "(SELECT s.kind FROM crm.stage s WHERE s.id = d.stage_id)",
        )
        .groupable(),
        Field::new(
            "status",
            FieldType::Enum(&["open", "won", "lost", "merged"]),
            "d.status",
        )
        .groupable(),
        Field::new("owner", FieldType::User, "d.owner_id")
            .nullable()
            .groupable(),
        Field::new("value", FieldType::Number, "d.value_cents")
            .nullable()
            .sortable(),
        Field::new(
            "has_next_action",
            FieldType::Bool,
            concat!(
                "EXISTS(SELECT 1 FROM crm.linked_task lt WHERE lt.deal_id = d.id \
                 AND lt.next_action_kind IS NOT NULL AND lt.status NOT IN ('done', 'canceled') \
                 AND lt.task_id = ANY(", readable_tasks!(), "))"
            ),
        ),
        Field::new(
            "next_action_kind",
            FieldType::Enum(&["follow_up", "meeting"]),
            next_action_rows!("lt.next_action_kind"),
        )
        .nullable(),
        Field::new(
            "next_action_due",
            FieldType::Date,
            next_action_rows!("lt.due_date"),
        )
        .nullable(),
        Field::new("stage_entered_at", FieldType::Instant, "d.stage_entered_at").sortable(),
        Field::new("closed_at", FieldType::Instant, "d.closed_at")
            .nullable()
            .sortable(),
        Field::new("created_at", FieldType::Instant, "d.created_at").sortable(),
        Field::new("updated_at", FieldType::Instant, "d.updated_at").sortable(),
        Field::new("rank", FieldType::Text, "d.rank").sortable(),
        Field::new(
            "company_status",
            FieldType::Enum(COMPANY_STATUSES),
            deal_company!("dc.status"),
        ),
        // Filter-only: the deal's company exists and the viewer can read it (the service ANDs it
        // into every deal query as its base filter).
        Field::new(
            "company_readable",
            FieldType::Bool,
            "EXISTS(SELECT 1 FROM crm.company rc WHERE rc.id = d.company_id AND rc.deleted_at IS NULL AND {visible:rc})",
        ),
        Field::new(
            "custom.pilot_start",
            FieldType::Date,
            "CASE WHEN (d.custom->>'pilot_start') ~ '^\\d{4}-\\d{2}-\\d{2}$' THEN (d.custom->>'pilot_start')::date END",
        )
        .nullable()
        .sortable(),
        // The project of the deal's pipeline (ADR-0112); a deal has no column of its own.
        Field::new(
            "project",
            FieldType::Id,
            "COALESCE((SELECT pl.project_id FROM crm.pipeline pl WHERE pl.id = d.pipeline_id), '01930000-0000-7000-8000-00000000de01'::uuid)",
        ),
    ];
    let builder = FieldRegistry::builder("crm", "crm.deal", "d")
        .id_column("d.id")
        .number_column("d.number")
        .lifecycle(Lifecycle {
            archived_at: Some("d.archived_at"),
            deleted_at: Some("d.deleted_at"),
        });
    fields
        .into_iter()
        .fold(builder, wrapt_http::query::FieldRegistryBuilder::field)
        .default_sort("rank", SortDir::Asc)
        .text_search(&[deal_company!("dc.name")])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the CRM deal registry is invalid: {e}"))
}

/// The deal registry, initialised once.
pub(crate) fn deals() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(deals_registry)
}

/// Select list of a person row (alias `p`).
pub(crate) const PERSON_SELECT: &str = "p.id, p.number, p.full_name, p.status, p.last_meeting_at, p.created_at, \
     COALESCE((SELECT a.title FROM crm.affiliation a WHERE a.person_id = p.id AND a.is_current \
     ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1), p.title) AS title, \
     (SELECT c.number FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
     WHERE a.person_id = p.id AND a.is_current AND c.deleted_at IS NULL \
     ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1) AS company_number, \
     (SELECT c.name FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
     WHERE a.person_id = p.id AND a.is_current AND c.deleted_at IS NULL \
     ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1) AS company_name, \
     EXISTS(SELECT 1 FROM crm.person_email e WHERE e.person_id = p.id) AS has_email, \
     (SELECT e.email FROM crm.person_email e WHERE e.person_id = p.id \
     ORDER BY e.is_primary DESC, e.email LIMIT 1) AS primary_email";

fn people_registry() -> FieldRegistry {
    let fields = [
        Field::new("name", FieldType::Text, "p.full_name")
            .nullable()
            .sortable(),
        Field::new(
            "title",
            FieldType::Text,
            "COALESCE((SELECT a.title FROM crm.affiliation a WHERE a.person_id = p.id AND a.is_current \
             ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1), p.title)",
        )
        .nullable()
        .sortable(),
        Field::new(
            "company",
            FieldType::Ref { prefixes: &["C"] },
            "(SELECT a.company_id FROM crm.affiliation a WHERE a.person_id = p.id AND a.is_current \
             ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1)",
        )
        .nullable(),
        // Filter-only: the owner of the person's current primary company, the one the `company`
        // field names. The Contacts screen's Owner selector filters by it.
        Field::new(
            "owner",
            FieldType::User,
            "(SELECT pc.owner_id FROM crm.company pc WHERE pc.id = (SELECT a.company_id \
             FROM crm.affiliation a WHERE a.person_id = p.id AND a.is_current \
             ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1))",
        )
        .nullable(),
        Field::new(
            "status",
            FieldType::Enum(&["active", "merged", "erased"]),
            "p.status",
        )
        .groupable(),
        Field::new("last_meeting_at", FieldType::Instant, "p.last_meeting_at")
            .nullable()
            .sortable(),
        Field::new("created_at", FieldType::Instant, "p.created_at").sortable(),
        // The project (ADR-0112).
        Field::new("project", FieldType::Id, "p.project_id"),
        // Filter-only: the CRM has adopted the person (the service ANDs it into every list).
        Field::new("adopted", FieldType::Bool, "(p.origin <> 'directory')"),
    ];
    let builder = FieldRegistry::builder("crm", "crm.person", "p")
        .id_column("p.id")
        .number_column("p.number")
        .lifecycle(Lifecycle {
            archived_at: Some("p.archived_at"),
            deleted_at: Some("p.deleted_at"),
        });
    fields
        .into_iter()
        .fold(builder, wrapt_http::query::FieldRegistryBuilder::field)
        .default_sort("name", SortDir::Asc)
        .text_search(&[
            "p.full_name",
            "COALESCE((SELECT a.title FROM crm.affiliation a WHERE a.person_id = p.id AND a.is_current \
             ORDER BY a.is_primary_contact DESC, a.created_at, a.company_id LIMIT 1), p.title)",
        ])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the CRM people registry is invalid: {e}"))
}

/// The people registry, initialised once.
pub(crate) fn people() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(people_registry)
}
