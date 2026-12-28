//! The Directory resolver as the callers use it (DR4 design D4): its factory, the project a
//! caller resolves in, the key parser and the mapping of its answers to the CRM's types, so each
//! caller's adapter is a few lines and every adapter gives the CRM's answer.
//!
//! **How a caller uses it.**
//! 1. Authorization first, as the CRM adapter does: `module_access(cx, Read)` for the CRM
//!    module. The resolver itself already filters rows with the CRM's visibility predicate for
//!    the caller's principal (design D2), so a caller that cannot read a record gets the
//!    CRM's answer (`NoMatch` for a domain, no person, `None` by key).
//! 2. The project of a resolution: [`crm_project`] (the same project `Service::project` picks).
//! 3. The call: `resolve_organization`, `resolve_person`, `organization_by`, `person_by`,
//!    `organization_briefs`, `organization_page`, mapped with [`crm_company_resolution`] and
//!    [`crm_person_resolution`] where the caller speaks the CRM's types.
//!
//! The Directory carries no company relationship (a CRM facet, ADR-0126 section 11), so a mapped
//! `CompanyResolution` has `relationship: None`; no Directory-backed caller reads it.

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{
    COMPANY, CompanyResolution, EntityRef, MatchRule, PERSON, PersonResolution as CrmPerson,
};
use wrapt_directory::{DirectoryReader, ResolverConfig};
use wrapt_directory_api::{
    DirectoryError, DirectoryResolver, EntityLookup, ErasedLedger, ErasedProbe,
    OrganizationResolution, PersonResolution, ResolveRule, ResolvedRef,
};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectsError, resolve_project};

use crate::Platform;

/// The resolver over the platform's database, the workspace domains of the identity
/// configuration and the CRM's ledger of erased addresses.
#[must_use]
pub fn resolver(p: &Platform) -> Arc<dyn DirectoryResolver> {
    Arc::new(DirectoryReader::new(p.db.clone()).with_resolver(resolver_config(p)))
}

/// The resolver configuration the Directory's reader and its writers share (the writers apply the
/// same rules in `ensure_person`, DR5b). The ledger is built over the database alone: the CRM's
/// own dependencies hold the Directory's writer, so they cannot be built from here.
#[must_use]
pub fn resolver_config(p: &Platform) -> ResolverConfig {
    ResolverConfig {
        access_module: wrapt_crm_api::MODULE.to_owned(),
        instance_project: DEFAULT_PROJECT_ID,
        workspace_domains: p.identity.config().workspace_domains.clone(),
        erased: vec![wrapt_crm::erased_ledger_in(p.db.clone())],
        // The tombstone formats of an address the CRM never checked, asked before a person is
        // created (ADR-0126 section 10). Revenue's ledger is keyed by a Stripe customer id and
        // Campaigns' by a `P-n` key, so neither applies to a new address and neither is wired.
        creation_erased: vec![
            Arc::new(PrivacyErased(p.privacy.clone())),
            wrapt_analytics::erased_ledger_in(p.db.clone()),
        ],
    }
}

/// The privacy service's tombstones (`privacy.tombstone`, a keyed hash of the kind and the
/// normalised address; the service normalises the value itself).
struct PrivacyErased(wrapt_privacy::Privacy);

#[async_trait::async_trait]
impl ErasedLedger for PrivacyErased {
    async fn is_erased(&self, cx: &Ctx, probe: &ErasedProbe<'_>) -> Result<bool, DirectoryError> {
        use wrapt_privacy_api::{IdentifierKind, PrivacyService};
        self.0
            .is_tombstoned(cx, IdentifierKind::Email, probe.email)
            .await
            .map_err(|_| DirectoryError::Unavailable)
    }
}

/// The project a resolution for `cx` works in: the one the CRM would pick for the same caller.
/// The Default project while the principal reaches every project without choosing one (isolation
/// off, or the system); else the one project the registry resolves for the principal and the
/// module `crm`.
///
/// # Errors
/// The registry's, as the CRM maps them (`from_projects`).
pub async fn crm_project(p: &Platform, cx: &Ctx) -> Result<Uuid, ProjectsError> {
    crm_project_in(&p.projects, cx).await
}

/// [`crm_project`] over the project registry alone. An adapter the platform itself owns keeps
/// this handle, never a [`Platform`] clone (that would be a reference cycle).
///
/// # Errors
/// The registry's, as the CRM maps them (`from_projects`).
pub async fn crm_project_in(
    projects: &wrapt_projects::Projects,
    cx: &Ctx,
) -> Result<Uuid, ProjectsError> {
    let principal = cx.principal();
    if !principal.projects.is_scoped() || principal.is_system() {
        return Ok(DEFAULT_PROJECT_ID);
    }
    resolve_project(projects, principal, None, wrapt_crm_api::MODULE, false)
        .await
        .map(|r| r.project.id.as_uuid())
}

/// A key of `prefix` (`"C"` or `"P"`) or an id, as the CRM parses it: `C-12` is `Number(12)`, a
/// uuid is `Id`, anything else (another prefix, `C-012`, text) names nothing.
#[must_use]
pub fn lookup(prefix: &str, key: &str) -> Option<EntityLookup> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(EntityLookup::Id);
    }
    let parsed: wrapt_core::refs::HumanKey = key.parse().ok()?;
    if parsed.prefix().as_str() != prefix || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number())
        .ok()
        .map(EntityLookup::Number)
}

/// The CRM's rule for the Directory's.
#[must_use]
pub const fn crm_rule(rule: ResolveRule) -> MatchRule {
    match rule {
        ResolveRule::FreeMail => MatchRule::FreeMail,
        ResolveRule::Disposable => MatchRule::Disposable,
        ResolveRule::Internal => MatchRule::Internal,
        ResolveRule::Ignored => MatchRule::Ignored,
        ResolveRule::Override => MatchRule::Override,
        ResolveRule::DomainExact => MatchRule::DomainExact,
        ResolveRule::EmailExact => MatchRule::EmailExact,
        ResolveRule::EmailNormalised => MatchRule::EmailNormalised,
        ResolveRule::UnknownBusinessDomain => MatchRule::UnknownBusinessDomain,
        ResolveRule::Erased => MatchRule::Erased,
        ResolveRule::NoMatch | ResolveRule::SourceOff => MatchRule::NoMatch,
    }
}

fn organization_ref(found: ResolvedRef) -> EntityRef {
    EntityRef {
        key: format!("{COMPANY}-{}", found.number),
        name: found.name,
    }
}

fn person_ref(found: ResolvedRef) -> EntityRef {
    EntityRef {
        key: format!("{PERSON}-{}", found.number),
        name: found.name,
    }
}

/// The CRM's `CompanyResolution` for the Directory's answer.
#[must_use]
pub fn crm_company_resolution(answer: OrganizationResolution) -> CompanyResolution {
    CompanyResolution {
        company: answer.organization.map(organization_ref),
        rule: crm_rule(answer.rule),
        relationship: None,
    }
}

/// The CRM's `PersonResolution` (of `CreatePolicy::Never`) for the Directory's answer.
#[must_use]
pub fn crm_person_resolution(answer: PersonResolution) -> CrmPerson {
    CrmPerson {
        person: answer.person.map(person_ref),
        company: answer.organization.map(organization_ref),
        rule: crm_rule(answer.rule),
        created: false,
    }
}

/// The CRM's `require_row(cx, Read, ..)` for a row the Directory returned: the row's standard
/// columns and project as the CRM's guard carries them, decided in the CRM module (design D2).
#[must_use]
pub fn crm_row_readable(
    cx: &Ctx,
    id: Uuid,
    project_id: Uuid,
    standard: &wrapt_directory_api::StandardColumns,
) -> bool {
    use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility};
    let visibility = match standard.visibility {
        wrapt_directory_api::Visibility::Org => Visibility::Org,
        wrapt_directory_api::Visibility::Restricted => Visibility::Restricted,
    };
    let Ok(data_class) = standard
        .data_class
        .as_deref()
        .map(str::parse::<wrapt_core::principal::DataClass>)
        .transpose()
    else {
        return false;
    };
    let facts = ProjectFacts {
        project: Some(project_id),
        ..ProjectFacts::in_project(Uuid::nil())
    };
    matches!(
        wrapt_authz::decide_in_project(
            cx.principal(),
            Action::Read,
            &Resource {
                id,
                module: wrapt_crm_api::MODULE,
                visibility,
                acl_principals: &standard.acl_principals,
                data_class,
            },
            &facts,
        ),
        ProjectDecision::Allow
    )
}
