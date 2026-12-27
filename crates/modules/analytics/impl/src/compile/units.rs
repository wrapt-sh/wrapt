//! Unit expressions (plan DT4 D8): what one "unit" of a metric is, as a ClickHouse expression
//! over an `${analytics}.events` row.

use wrapt_analytics_api::MetricUnit;

use super::sql::Dbs;

/// The zero UUID: "no company".
pub const ZERO_UUID: &str = "toUUID('00000000-0000-0000-0000-000000000000')";

/// A unit as an expression and the rule that keeps events that have one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitExpr {
    /// The unit key of an event row. For `user` this is the raw `person_id`; the resolved person
    /// comes from [`resolved_person`] once per distinct person, after pre-aggregation.
    pub key: String,
    /// The predicate that drops events without this unit.
    pub valid: Option<String>,
    /// The unit is a resolved person: exclude `exempt` consent too (plan D10).
    pub person_level: bool,
    /// The key is the raw person and must be resolved after pre-aggregation.
    pub needs_resolution: bool,
    /// The key is a WEB-FR-26 visitor key.
    pub visitor: bool,
}

/// The company of an event row (the zero UUID when the account has none).
#[must_use]
pub fn company_of(dbs: &Dbs, property_id: &str, account_id: &str, attribute: &str) -> String {
    let default = if attribute == "company_key" {
        "''"
    } else {
        ZERO_UUID
    };
    format!(
        "dictGetOrDefault('{}.account_company_dict', '{attribute}', ({property_id}, {account_id}), {default})",
        dbs.dim
    )
}

/// The person `person` resolved through the merge overrides.
#[must_use]
pub fn resolved_person(dbs: &Dbs, person: &str) -> String {
    format!(
        "dictGetOrDefault('{}.person_overrides_dict', 'person_id', tuple({person}), {person})",
        dbs.analytics
    )
}

/// The visitor key of WEB-FR-26: the cookie id; else, for cookie-less traffic, the daily hash
/// (one key per hash and property-local salt day: the cookie-less `person_id` is derived from
/// the property, that day and the hash at collection); else the identified person.
pub const VISITOR_KEY: &str = "if(anonymous_id != '', concat('a:', anonymous_id), \
if(id_mode = 'cookieless', concat('h:', toString(visitor_hash), ':', toString(person_id)), \
concat('p:', toString(person_id))))";

/// The expression of `unit` for event rows.
#[must_use]
pub fn unit_expr(unit: MetricUnit, dbs: &Dbs) -> UnitExpr {
    match unit {
        MetricUnit::Account => UnitExpr {
            key: "account_id".to_owned(),
            valid: Some("account_id != ''".to_owned()),
            person_level: false,
            needs_resolution: false,
            visitor: false,
        },
        MetricUnit::Company => {
            let company = company_of(dbs, "property_id", "account_id", "company_id");
            UnitExpr {
                valid: Some(format!("{company} != {ZERO_UUID}")),
                key: company,
                person_level: false,
                needs_resolution: false,
                visitor: false,
            }
        }
        MetricUnit::User => UnitExpr {
            key: "person_id".to_owned(),
            valid: None,
            person_level: true,
            needs_resolution: true,
            visitor: false,
        },
        MetricUnit::Visitor => UnitExpr {
            key: VISITOR_KEY.to_owned(),
            valid: None,
            person_level: false,
            needs_resolution: false,
            visitor: true,
        },
        MetricUnit::Session => UnitExpr {
            key: "session_id".to_owned(),
            valid: Some("session_id != ''".to_owned()),
            person_level: false,
            needs_resolution: false,
            visitor: false,
        },
    }
}
