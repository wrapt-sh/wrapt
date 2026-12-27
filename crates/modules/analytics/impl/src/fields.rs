//! The dimension catalog (plan DT4 D9): which fields a metric or query may filter, break down or
//! select, with the type of each and the ClickHouse expression or join it needs. Pure data and
//! pure functions: validation uses it now, the compiler (plan A5 and later) extends it. Nothing
//! here builds SQL from user text; a field is either in a table below or matches a validated
//! pattern, and the compiler back-quotes and parameterises everything else.

/// Where a field lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// A column of `${analytics}.events`.
    EventColumn,
    /// A path inside the event's `properties` JSON column.
    EventProperty,
    /// An attribute of the event's account (`${analytics}.accounts`).
    Account,
    /// An attribute of the account's company (CRM firmographics through the dictionary).
    Company,
    /// An attribute of the resolved person (`${analytics}.persons`).
    Person,
}

impl FieldKind {
    /// The wire text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EventColumn => "event",
            Self::EventProperty => "property",
            Self::Account => "account",
            Self::Company => "company",
            Self::Person => "person",
        }
    }
}

/// The type of a field's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    /// Text.
    String,
    /// A number.
    Number,
    /// `true` or `false`.
    Bool,
    /// An RFC 3339 timestamp or a `YYYY-MM-DD` date, as text.
    Date,
    /// A JSON property whose type is not known in advance: text or number.
    Dynamic,
}

impl ValueType {
    /// The wire text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Number => "number",
            Self::Bool => "bool",
            Self::Date => "date",
            Self::Dynamic => "any",
        }
    }
}

/// A dimension table a field needs joined (the compiler builds the subquery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Join {
    /// A short id the compiler switches on.
    pub id: &'static str,
    /// The relation read (ClickHouse, with `${analytics}` and `${dim}` placeholders).
    pub relation: &'static str,
    /// The condition that keeps live rows only.
    pub live: &'static str,
    /// How the event row reaches it.
    pub via: &'static str,
}

/// Accounts: `${analytics}.accounts FINAL WHERE is_deleted = 0`, by `(namespace, account_id)`.
pub const ACCOUNTS: Join = Join {
    id: "accounts",
    relation: "${analytics}.accounts FINAL",
    live: "is_deleted = 0",
    via: "(namespace, account_id)",
};
/// Companies: the account-to-company dictionary, then the firmographics.
pub const COMPANIES: Join = Join {
    id: "companies",
    relation: "${dim}.crm_company_firmographics FINAL",
    live: "is_deleted = 0",
    via: "dictGet(${dim}.account_company_dict, 'company_id', (property_id, account_id))",
};
/// Persons: `${analytics}.persons FINAL`, by the resolved person.
pub const PERSONS: Join = Join {
    id: "persons",
    relation: "${analytics}.persons FINAL",
    live: "is_deleted = 0",
    via: "(namespace, person_id)",
};

/// One field of the catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldDef {
    /// The name in a filter or breakdown (`country`, `account.name`).
    pub name: &'static str,
    /// Where it lives.
    pub kind: FieldKind,
    /// The type of its values.
    pub value_type: ValueType,
    /// The ClickHouse expression over the relation (a column name); empty when the compiler
    /// derives it (`property` is resolved from a slug to `property_id`).
    pub expr: &'static str,
    /// The join the field needs, if any.
    pub join: Option<Join>,
    /// A one-line description for the dimension catalog.
    pub description: &'static str,
}

const fn col(name: &'static str, value_type: ValueType, description: &'static str) -> FieldDef {
    FieldDef {
        name,
        kind: FieldKind::EventColumn,
        value_type,
        expr: name,
        join: None,
        description,
    }
}

/// Event columns a filter or breakdown may use (plan D9). `property` is the property's slug,
/// resolved to `property_id`.
pub const EVENT_COLUMNS: &[FieldDef] = &[
    col("event", ValueType::String, "Event name"),
    col("namespace", ValueType::String, "Identity namespace"),
    FieldDef {
        name: "property",
        kind: FieldKind::EventColumn,
        value_type: ValueType::String,
        expr: "property_id",
        join: None,
        description: "Property slug (resolved to its id)",
    },
    col(
        "source",
        ValueType::String,
        "web, app, server, cli or import",
    ),
    col("environment", ValueType::String, "Environment"),
    col("host", ValueType::String, "Host"),
    col("path", ValueType::String, "Page path"),
    col("referrer_domain", ValueType::String, "Referrer domain"),
    col("referrer_class", ValueType::String, "Referrer class"),
    col("utm_source", ValueType::String, "UTM source"),
    col("utm_medium", ValueType::String, "UTM medium"),
    col("utm_campaign", ValueType::String, "UTM campaign"),
    col("utm_term", ValueType::String, "UTM term"),
    col("utm_content", ValueType::String, "UTM content"),
    col(
        "click_id_type",
        ValueType::String,
        "Advertising click id type",
    ),
    col("country", ValueType::String, "Country (ISO 3166-1 alpha-2)"),
    col("region", ValueType::String, "Region"),
    col("city", ValueType::String, "City"),
    col("browser", ValueType::String, "Browser"),
    col("os", ValueType::String, "Operating system"),
    col("device_type", ValueType::String, "Device type"),
    col("locale", ValueType::String, "Locale"),
    col("app_version", ValueType::String, "App version"),
    col("lib", ValueType::String, "Tracking library"),
    col("is_internal", ValueType::Bool, "Internal traffic"),
    col("is_bot", ValueType::Bool, "Bot traffic"),
    col(
        "schema_status",
        ValueType::String,
        "planned, unplanned or violation",
    ),
    col("screen_width", ValueType::Number, "Screen width in pixels"),
    col("account_id", ValueType::String, "Account id"),
    col(
        "user_id",
        ValueType::String,
        "Product user id (personal: needs analytics.pii)",
    ),
];

/// Fields whose values are ids of people: a query that filters or breaks down by one needs
/// `analytics.pii`.
pub const PERSON_ID_FIELDS: &[&str] = &["user_id"];

/// Whether a query, request or saved definition names a person-id field anywhere: a filter's
/// `field` at any depth (series, steps, cohorts, measures, anchors, outcomes) or a dimension in
/// `breakdown`, `segments` or `fields`. The walk is over the serialised value so a field added
/// to a shape later is covered without touching each query kind (DT6b review finding 1).
#[must_use]
pub fn names_person_field(value: &impl serde::Serialize) -> bool {
    fn personal(value: &serde_json::Value) -> bool {
        value
            .as_str()
            .is_some_and(|f| PERSON_ID_FIELDS.contains(&f))
    }
    fn walk(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(map) => map.iter().any(|(key, inner)| {
                let named = match key.as_str() {
                    "field" => personal(inner),
                    "breakdown" | "segments" | "fields" => match inner {
                        serde_json::Value::Array(items) => items.iter().any(personal),
                        other => personal(other),
                    },
                    _ => false,
                };
                named || walk(inner)
            }),
            serde_json::Value::Array(items) => items.iter().any(walk),
            _ => false,
        }
    }
    serde_json::to_value(value).is_ok_and(|v| walk(&v))
}

const fn attr(
    name: &'static str,
    kind: FieldKind,
    value_type: ValueType,
    expr: &'static str,
    join: Join,
    description: &'static str,
) -> FieldDef {
    FieldDef {
        name,
        kind,
        value_type,
        expr,
        join: Some(join),
        description,
    }
}

/// Fixed account attributes (`account.properties.<path>` is open).
pub const ACCOUNT_ATTRS: &[FieldDef] = &[
    attr(
        "account.name",
        FieldKind::Account,
        ValueType::String,
        "name",
        ACCOUNTS,
        "Account name",
    ),
    attr(
        "account.created_at",
        FieldKind::Account,
        ValueType::Date,
        "created_at",
        ACCOUNTS,
        "When the account was created",
    ),
];

/// Fixed company attributes.
pub const COMPANY_ATTRS: &[FieldDef] = &[
    attr(
        "company.id",
        FieldKind::Company,
        ValueType::String,
        "company_id",
        COMPANIES,
        "Company id",
    ),
    attr(
        "company.key",
        FieldKind::Company,
        ValueType::String,
        "company_key",
        COMPANIES,
        "Company key (C-n)",
    ),
    attr(
        "company.industry",
        FieldKind::Company,
        ValueType::String,
        "industry",
        COMPANIES,
        "Industry",
    ),
    attr(
        "company.org_size",
        FieldKind::Company,
        ValueType::String,
        "org_size",
        COMPANIES,
        "Organisation size",
    ),
    attr(
        "company.employee_range",
        FieldKind::Company,
        ValueType::String,
        "employee_range",
        COMPANIES,
        "Employee range",
    ),
    attr(
        "company.hq_country",
        FieldKind::Company,
        ValueType::String,
        "hq_country",
        COMPANIES,
        "Headquarters country",
    ),
];

/// Fixed person attributes.
pub const PERSON_ATTRS: &[FieldDef] = &[
    attr(
        "person.first_touch_channel",
        FieldKind::Person,
        ValueType::String,
        "first_touch_channel",
        PERSONS,
        "First-touch channel",
    ),
    attr(
        "person.first_touch_source",
        FieldKind::Person,
        ValueType::String,
        "first_touch_source",
        PERSONS,
        "First-touch source",
    ),
    attr(
        "person.first_touch_campaign",
        FieldKind::Person,
        ValueType::String,
        "first_touch_campaign",
        PERSONS,
        "First-touch campaign",
    ),
    attr(
        "person.email_domain",
        FieldKind::Person,
        ValueType::String,
        "email_domain",
        PERSONS,
        "Email domain",
    ),
];

/// A published Revenue view a `fact` may read (ADR-0075 section 4, plan D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevenueView {
    /// The `view` in a spec.
    pub name: &'static str,
    /// The published relation.
    pub relation: &'static str,
    /// Columns that bucket and window facts.
    pub time_columns: &'static [&'static str],
    /// Columns a `sum` or `mean` may read.
    pub numeric_columns: &'static [&'static str],
    /// Columns a filter may name, with their types.
    pub filter_columns: &'static [(&'static str, ValueType)],
}

/// `facts`: `revenue_api.account_revenue_facts`.
pub const REVENUE_FACTS: RevenueView = RevenueView {
    name: "facts",
    relation: "revenue_api.account_revenue_facts",
    time_columns: &["event_ts"],
    numeric_columns: &["mrr_delta_cents", "mrr_after_cents"],
    filter_columns: &[
        ("kind", ValueType::String),
        ("billing_interval", ValueType::String),
        ("plan_key", ValueType::String),
        ("currency", ValueType::String),
        ("inferred", ValueType::Bool),
    ],
};

/// `summary`: `revenue_api.account_revenue_summary`.
pub const REVENUE_SUMMARY: RevenueView = RevenueView {
    name: "summary",
    relation: "revenue_api.account_revenue_summary",
    time_columns: &["first_paid_at"],
    numeric_columns: &["initial_mrr_cents"],
    filter_columns: &[("initial_interval", ValueType::String)],
};

/// The Revenue time column a `conversion` outcome may name (`outcome: {revenue_fact: ...}`).
pub const REVENUE_OUTCOME_COLUMNS: &[&str] = &["first_paid_at"];

/// The view named `name`.
#[must_use]
pub fn revenue_view(name: &str) -> Option<&'static RevenueView> {
    [&REVENUE_FACTS, &REVENUE_SUMMARY]
        .into_iter()
        .find(|v| v.name == name)
}

/// Why a field is not usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldIssue {
    /// A stable code.
    pub code: &'static str,
    /// What is wrong.
    pub message: String,
}

fn issue(code: &'static str, message: impl Into<String>) -> FieldIssue {
    FieldIssue {
        code,
        message: message.into(),
    }
}

/// A field the catalog knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedField {
    /// The name as written.
    pub name: String,
    /// Where it lives.
    pub kind: FieldKind,
    /// The type of its values.
    pub value_type: ValueType,
    /// The column expression for fixed fields; empty for JSON paths.
    pub expr: &'static str,
    /// The join it needs.
    pub join: Option<Join>,
    /// The JSON path segments for `properties.*`, `account.properties.*` and
    /// `person.properties.*`.
    pub path: Vec<String>,
}

/// Longest property path (ADR-0065's pattern).
const MAX_PATH_LEN: usize = 64;

/// An event name: `^[a-z_$][a-z0-9_.]{0,63}$`.
#[must_use]
pub fn valid_event_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first == '_' || first == '$')
        && name.len() <= MAX_PATH_LEN
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.')
}

/// A property path (after `properties.`): the whole path matches `^[a-z_$][a-z0-9_.]{0,63}$` and
/// every dot-separated segment matches `^[a-z_$][a-z0-9_]{0,63}$`.
#[must_use]
pub fn valid_property_path(path: &str) -> bool {
    valid_event_name(path)
        && path.split('.').all(|segment| {
            let mut chars = segment.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_' || c == '$')
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// Resolves field names against the catalog.
#[derive(Debug, Clone, Copy, Default)]
pub struct FieldResolver;

impl FieldResolver {
    /// The fixed fields of the catalog, in a stable order.
    pub fn fixed() -> impl Iterator<Item = &'static FieldDef> {
        EVENT_COLUMNS
            .iter()
            .chain(ACCOUNT_ATTRS)
            .chain(COMPANY_ATTRS)
            .chain(PERSON_ATTRS)
    }

    /// Looks `name` up: an allow-listed column or attribute, or `properties.<path>`,
    /// `account.properties.<path>`, `person.properties.<path>` with a valid path.
    ///
    /// # Errors
    /// `unknown_field` or `invalid_field` with the reason.
    pub fn resolve(name: &str) -> Result<ResolvedField, FieldIssue> {
        if let Some(def) = Self::fixed().find(|f| f.name == name) {
            return Ok(ResolvedField {
                name: name.to_owned(),
                kind: def.kind,
                value_type: def.value_type,
                expr: def.expr,
                join: def.join,
                path: Vec::new(),
            });
        }
        for (prefix, kind, join) in [
            ("properties.", FieldKind::EventProperty, None),
            ("account.properties.", FieldKind::Account, Some(ACCOUNTS)),
            ("person.properties.", FieldKind::Person, Some(PERSONS)),
        ] {
            if let Some(path) = name.strip_prefix(prefix) {
                return Self::property_field(name, path, kind, join);
            }
        }
        // `account.plan` is shorthand for `account.properties.plan` when `plan` is not a column
        // of the dimension (ADR-0065's example filters on `account.plan`).
        for (prefix, kind, join) in [
            ("account.", FieldKind::Account, ACCOUNTS),
            ("person.", FieldKind::Person, PERSONS),
        ] {
            if let Some(path) = name.strip_prefix(prefix) {
                return Self::property_field(name, path, kind, Some(join));
            }
        }
        Err(issue(
            "unknown_field",
            format!("`{name}` is not a field of the dimension catalog"),
        ))
    }

    fn property_field(
        name: &str,
        path: &str,
        kind: FieldKind,
        join: Option<Join>,
    ) -> Result<ResolvedField, FieldIssue> {
        if !valid_property_path(path) {
            return Err(issue(
                "invalid_field",
                format!(
                    "`{path}` is not a property path: dot-separated segments of \
                     lower-case letters, digits, `_` or `$` (at most {MAX_PATH_LEN} characters)"
                ),
            ));
        }
        Ok(ResolvedField {
            name: name.to_owned(),
            kind,
            value_type: ValueType::Dynamic,
            expr: "properties",
            join,
            path: path.split('.').map(str::to_owned).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_fields_and_property_paths_resolve() {
        let country = FieldResolver::resolve("country").unwrap();
        assert_eq!(country.kind, FieldKind::EventColumn);
        assert_eq!(country.value_type, ValueType::String);
        let plan = FieldResolver::resolve("account.properties.plan").unwrap();
        assert_eq!(plan.kind, FieldKind::Account);
        assert_eq!(plan.path, ["plan"]);
        assert!(plan.join.is_some());
        let nested = FieldResolver::resolve("properties.cart.total").unwrap();
        assert_eq!(nested.path, ["cart", "total"]);
        assert_eq!(
            FieldResolver::resolve("company.industry").unwrap().kind,
            FieldKind::Company
        );
    }

    #[test]
    fn account_and_person_shorthand_is_a_property_path() {
        for prefix in ["account", "person"] {
            let short = FieldResolver::resolve(&format!("{prefix}.plan")).unwrap();
            let long = FieldResolver::resolve(&format!("{prefix}.properties.plan")).unwrap();
            assert_eq!(short.kind, long.kind);
            assert_eq!(short.path, long.path);
            assert_eq!(short.join, long.join);
            assert_eq!(short.value_type, long.value_type);
            assert_eq!(short.expr, long.expr);
        }
        // A known column still wins over the shorthand.
        assert!(
            FieldResolver::resolve("account.name")
                .unwrap()
                .path
                .is_empty()
        );
        let nested = FieldResolver::resolve("account.tier.level").unwrap();
        assert_eq!(nested.path, ["tier", "level"]);
    }

    #[test]
    fn unknown_and_malformed_fields_are_refused() {
        assert_eq!(
            FieldResolver::resolve("password").unwrap_err().code,
            "unknown_field"
        );
        assert_eq!(
            FieldResolver::resolve("account.Plan").unwrap_err().code,
            "invalid_field"
        );
        assert_eq!(
            FieldResolver::resolve("company.plan").unwrap_err().code,
            "unknown_field"
        );
        for bad in [
            "properties.",
            "properties.a b",
            "properties.A",
            "properties.a..b",
            "properties.1a",
            "properties.a;drop",
        ] {
            assert_eq!(
                FieldResolver::resolve(bad).unwrap_err().code,
                "invalid_field",
                "{bad}"
            );
        }
        let long = format!("properties.{}", "a".repeat(65));
        assert!(FieldResolver::resolve(&long).is_err());
    }

    #[test]
    fn names_match_the_adr_patterns() {
        assert!(valid_event_name("import_started"));
        assert!(valid_event_name("$pageview"));
        assert!(valid_event_name("cart.checkout_done"));
        assert!(!valid_event_name(""));
        assert!(!valid_event_name("Upper"));
        assert!(!valid_event_name("1abc"));
        assert!(!valid_event_name("a-b"));
        assert!(valid_property_path("a.b_c"));
        assert!(!valid_property_path("a.$b"));
    }
}
