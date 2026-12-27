//! Company resolution as one SQL builder (ADR-0066 "Resolution and precedence", PRD-06 WEB-FR-39
//! and WEB-FR-42, plan DT5c D1). The session job writes `sessions.company_id`/`company_source`
//! with it and the web company reads apply the same expressions to events at read time, so the
//! two cannot drift.
//!
//! Order, for one row (a session or an event):
//!
//! 1. **Consent** (ADR-0068 "Purpose restrictions"): only `not_required` and `granted` resolve;
//!    `exempt`, `denied` and `unknown` give no company, source or domain.
//! 2. **identified**: the person's `email_domain` (`person_domain_dict`), unless it is a
//!    free-mail domain, looked up in `dim.company_domains_by_project_dict` (keyed by the property's
//!    project and the domain, ADR-0112) at every suffix of at least two
//!    labels, longest first. CRM domains are registrable domains (ADR-0082), so the longest
//!    suffix the CRM holds is the registrable match without a public-suffix list in SQL.
//! 3. **account**: the row's account, else the person's first account (`person_account_dict`,
//!    ADR-0062 rule 7), in `dim.account_company_dict`.
//! 4. An identified person with a business domain that no company holds gives a NULL company,
//!    source `identified` and the registrable domain (WEB-FR-42's "domain if unknown"). An account
//!    company outranks this: it is a known company.
//!
//! The company id of a merged company maps to its survivor (`company_redirects_dict`, one hop).

use std::sync::{Arc, RwLock};

use crate::compile::Dbs;
use crate::compile::units::ZERO_UUID;
use crate::sessions::sql::ch_string_literal;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

/// The configured free-mail list (`[analytics] free_mail_domains`), set once by the app's wiring.
static CONFIGURED: RwLock<Option<Arc<Vec<String>>>> = RwLock::new(None);

/// Replaces the free-mail list with `domains` (normalised); an empty list restores the default
/// ([`wrapt_analytics_api::free_mail::DEFAULT`]). Called by the app's wiring from
/// `[analytics] free_mail_domains`.
pub fn set_free_mail_domains<I, S>(domains: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let list = wrapt_analytics_api::free_mail::normalise(domains);
    if let Ok(mut guard) = CONFIGURED.write() {
        *guard = if list.is_empty() {
            None
        } else {
            Some(Arc::new(list))
        };
    }
}

/// The free-mail list in force: the configured one, else the default.
#[must_use]
pub fn free_mail_domains() -> Vec<String> {
    CONFIGURED
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|l| l.as_ref().clone()))
        .unwrap_or_else(wrapt_analytics_api::free_mail::default_list)
}

/// What [`company_sql`] reads. Every field but the databases and the list is a ClickHouse
/// expression over the caller's row.
#[derive(Debug, Clone)]
pub struct CompanyInputs<'a> {
    /// The databases (`analytics` for the person dictionaries, `dim` for the company ones).
    pub dbs: &'a Dbs,
    /// The namespace of the row (a String).
    pub namespace: &'a str,
    /// The property id of the row (UInt16).
    pub property_id: &'a str,
    /// The resolved person (UUID), e.g. `resolved_person(dbs, "person_id")`.
    pub person: &'a str,
    /// The row's account id (String, empty when none).
    pub account_id: &'a str,
    /// The row's `consent_analytics`.
    pub consent: &'a str,
    /// The free-mail domains, lower case.
    pub free_mail: &'a [String],
    /// Whether `projects.isolation` is on: the domain is then looked up in the project-keyed
    /// dictionary with the property's project (strict, no cross-project fallback). Off, it is the
    /// workspace-wide `company_domains_dict`, exactly as before projects.
    pub project_keyed: bool,
}

/// The project of a property id expression (UInt16): its `dim.property_project_dict` row, else
/// the first project (a property with no project reads as the first project's).
#[must_use]
pub(crate) fn property_project_sql(dim: &str, property_id: &str) -> String {
    format!(
        "dictGetOrDefault('{dim}.property_project_dict', 'project_id', tuple({property_id}), toUUID('{DEFAULT_PROJECT_ID}'))"
    )
}

/// The three output expressions of [`company_sql`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanySql {
    /// `Nullable(UUID)`: the company, NULL for none or an unknown business domain.
    pub company_id: String,
    /// `String`: `identified`, `account` or empty.
    pub company_source: String,
    /// `String`: the matched CRM domain (`identified`), the registrable domain of an unknown
    /// business domain, else empty.
    pub company_domain: String,
}

/// The company expressions for `input`.
#[must_use]
pub fn company_sql(input: &CompanyInputs<'_>) -> CompanySql {
    let (a, d) = (&input.dbs.analytics, &input.dbs.dim);
    let (ns, person) = (input.namespace, input.person);
    let domain = format!(
        "lower(dictGetOrDefault('{a}.person_domain_dict', 'email_domain', tuple({ns}, {person}), ''))"
    );
    let free = if input.free_mail.is_empty() {
        "0".to_owned()
    } else {
        let list: Vec<String> = input
            .free_mail
            .iter()
            .map(|v| ch_string_literal(v))
            .collect();
        format!("{domain} IN ({})", list.join(", "))
    };
    let business = format!("({domain} != '' AND NOT {free})");
    // `range(1, n)` is 1..n-1: the suffixes that keep at least two labels, longest first.
    let labels = format!("splitByChar('.', {domain})");
    let suffixes = format!(
        "arrayMap(i -> arrayStringConcat(arraySlice({labels}, i), '.'), range(1, length({labels})))"
    );
    // The company dictionary is keyed (project, domain) with the row's property's project, so the
    // same domain is each project's own company (ADR-0112 decision 12). A property with no
    // mapping row is the first project's, as a null project is.
    let (dict, key_prefix) = if input.project_keyed {
        (
            "company_domains_by_project_dict",
            format!("{}, ", property_project_sql(d, input.property_id)),
        )
    } else {
        // Isolation off: the workspace-wide dictionary, exactly the text of before projects.
        ("company_domains_dict", String::new())
    };
    let matched = format!(
        "if({business}, arrayFirst(s -> dictHas('{d}.{dict}', tuple({key_prefix}s)), {suffixes}), '')"
    );
    let by_domain = format!(
        "if({matched} != '', dictGetOrDefault('{d}.{dict}', 'company_id', tuple({key_prefix}{matched}), {ZERO_UUID}), {ZERO_UUID})"
    );
    let account = format!(
        "if({acc} != '', {acc}, dictGetOrDefault('{a}.person_account_dict', 'account_id', tuple({ns}, {person}), ''))",
        acc = input.account_id
    );
    let by_account = format!(
        "dictGetOrDefault('{d}.account_company_dict', 'company_id', tuple({}, {account}), {ZERO_UUID})",
        input.property_id
    );
    let gate = format!("{} IN ('not_required', 'granted')", input.consent);
    let found = format!("if({by_domain} != {ZERO_UUID}, {by_domain}, {by_account})");
    let survivor =
        format!("dictGetOrDefault('{d}.company_redirects_dict', 'to_id', tuple({found}), {found})");
    let company_id = format!(
        "if({gate} AND {found} != {ZERO_UUID}, toNullable({survivor}), CAST(NULL, 'Nullable(UUID)'))"
    );
    let company_source = format!(
        "if({gate}, multiIf({by_domain} != {ZERO_UUID}, 'identified', {by_account} != {ZERO_UUID}, 'account', {business}, 'identified', ''), '')"
    );
    let company_domain = format!(
        "if({gate}, multiIf({by_domain} != {ZERO_UUID}, {matched}, {by_account} != {ZERO_UUID}, '', {business}, cutToFirstSignificantSubdomain({domain}), ''), '')"
    );
    CompanySql {
        company_id,
        company_source,
        company_domain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(free: &[String]) -> CompanySql {
        let dbs = Dbs::new("a_db", "d_db").unwrap();
        company_sql(&CompanyInputs {
            dbs: &dbs,
            namespace: "namespace",
            property_id: "property_id",
            person: "p",
            account_id: "account_id",
            consent: "consent_analytics",
            free_mail: free,
            project_keyed: true,
        })
    }

    #[test]
    fn every_free_mail_value_goes_through_the_string_literal() {
        let evil = "x'); DROP TABLE t; --".to_owned();
        let out = sql(&[evil.clone(), "a\\b".to_owned(), "gmail.com".to_owned()]);
        let literal = ch_string_literal(&evil);
        assert!(out.company_source.contains(&literal));
        assert!(out.company_source.contains("'a\\\\b'"));
        assert!(out.company_source.contains("'gmail.com'"));
        assert!(!out.company_source.contains("'x'); DROP"));
    }

    #[test]
    fn consent_gates_all_three_outputs_and_the_dictionaries_are_named() {
        let out = sql(&["gmail.com".to_owned()]);
        for e in [&out.company_id, &out.company_source, &out.company_domain] {
            assert!(e.contains("consent_analytics IN ('not_required', 'granted')"));
        }
        assert!(out.company_id.contains("d_db.company_redirects_dict"));
        assert!(out.company_id.contains("a_db.person_account_dict"));
        assert!(out.company_domain.contains("a_db.person_domain_dict"));
    }

    #[test]
    fn an_empty_list_excludes_nothing() {
        let out = sql(&[]);
        assert!(out.company_id.contains("!= '' AND NOT 0)"));
    }

    #[test]
    fn the_configured_list_replaces_the_default_and_empty_restores_it() {
        set_free_mail_domains([" Mail.Example "]);
        assert_eq!(free_mail_domains(), ["mail.example"]);
        set_free_mail_domains(Vec::<String>::new());
        assert!(free_mail_domains().contains(&"gmail.com".to_owned()));
    }
}
