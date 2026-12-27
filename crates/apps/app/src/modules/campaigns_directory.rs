//! Campaigns' `PersonByEmail` over the Directory (DR4 task 4, ADR-0126 section 11).
//!
//! [`DirectoryByEmail`] gives, for the same address, caller and project, the answer of the CRM
//! adapter ([`CrmByEmail`](super::campaigns::CrmByEmail)): only the address as the Directory
//! holds it links (`EmailExact`; a normalised match such as `alex+event@` for `alex@` is not a
//! match), an erased address is `Erased`, an address that is not an email is `Invalid`, and a
//! refusal of the CRM's module check, a project the registry cannot give or a Directory that
//! cannot answer is the port's error. It makes the CRM's module-level check of a lookup that
//! creates nothing (`Action::Read` of the CRM module, design D2; the resolver itself filters rows
//! with the CRM's visibility predicate for the caller) and works in the project the caller names
//! (the campaign's), else the project the CRM would choose for that caller. The Directory carries
//! no CRM kill switch: its reads are for the times the CRM is off, so `crm.enabled` does not close
//! them.
//!
//! [`SwitchingByEmail`] is the production adapter: the Directory when
//! [`DirectoryGate::serves`] for the caller, the CRM's otherwise, so an installation whose
//! back-fill has not finished behaves as before. Its `serves` is what lets the attendee import run
//! while the CRM plugin is off. Creating a person (`ensure_person` of the partner paths) is the
//! CRM's while it answers and the Directory's while it does not (DR5b, `campaigns.rs`).

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::{Action, Resource, Visibility, require};
use wrapt_campaigns::ports::{EmailLookup, EmailMatch, PersonByEmail, PortError};
use wrapt_core::Ctx;
use wrapt_directory_api::{DirectoryError, DirectoryResolver};
use wrapt_identifiers::{normalize_domain, normalize_email};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectsError, resolve_project};

use super::campaigns::CrmByEmail;
use crate::Platform;
use crate::modules::directory::resolve::{crm_person_resolution, resolver};
use crate::modules::directory::{DirectoryGate, gate};
use wrapt_crm_api::MatchRule;

/// `PersonByEmail` over the Directory's resolver.
pub(crate) struct DirectoryByEmail {
    projects: wrapt_projects::Projects,
    reads: Arc<dyn DirectoryResolver>,
}

impl DirectoryByEmail {
    pub(crate) fn new(p: &Platform) -> Self {
        Self {
            projects: p.projects.clone(),
            reads: resolver(p),
        }
    }

    /// The CRM's `module_access(cx, Read)`: `Err` is its `Forbidden`.
    fn module_read(cx: &Ctx) -> Result<(), PortError> {
        require(
            cx.principal(),
            Action::Read,
            &Resource {
                id: Uuid::nil(),
                module: wrapt_crm_api::MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|_| PortError)
    }

    /// The project of a lookup, as the CRM's `Service::project` picks it for a read: the one
    /// named, else the Default project while the principal reaches every project without
    /// choosing one, else the one project the registry resolves for the principal. `Ok(None)` is
    /// the CRM's `NotFound` (a project that is not there), which the port reports as `NotFound`.
    async fn project(
        &self,
        cx: &Ctx,
        named: Option<Uuid>,
    ) -> Result<Result<Uuid, EmailLookup>, PortError> {
        let principal = cx.principal();
        if named.is_none() && (!principal.projects.is_scoped() || principal.is_system()) {
            return Ok(Ok(DEFAULT_PROJECT_ID));
        }
        let selector = named.map(|id| id.to_string());
        match resolve_project(
            &self.projects,
            principal,
            selector.as_deref(),
            wrapt_crm_api::MODULE,
            false,
        )
        .await
        {
            Ok(r) => Ok(Ok(r.project.id.as_uuid())),
            Err(ProjectsError::NotFound) => Ok(Err(EmailLookup::NotFound)),
            Err(ProjectsError::Invalid(_)) => Ok(Err(EmailLookup::Invalid)),
            Err(e) => {
                tracing::warn!(error = %e, "campaigns: the project of a lookup is unavailable");
                Err(PortError)
            }
        }
    }
}

#[async_trait]
impl PersonByEmail for DirectoryByEmail {
    async fn find(&self, cx: &Ctx, email: &str) -> Result<EmailLookup, PortError> {
        self.find_in(cx, email, None).await
    }

    async fn find_in(
        &self,
        cx: &Ctx,
        email: &str,
        project: Option<Uuid>,
    ) -> Result<EmailLookup, PortError> {
        Self::module_read(cx)?;
        let Ok(n) = normalize_email(email) else {
            return Ok(EmailLookup::Invalid);
        };
        if normalize_domain(&n.domain).is_err() {
            return Ok(EmailLookup::Invalid);
        }
        let project = match self.project(cx, project).await? {
            Ok(project) => project,
            Err(answer) => return Ok(answer),
        };
        match self.reads.resolve_person(cx, project, email).await {
            // ADR-0104: only the address as held links; a normalised match is a suggestion.
            Ok(answer) => {
                let r = crm_person_resolution(answer);
                Ok(match (r.person, r.rule) {
                    (Some(p), MatchRule::EmailExact) => EmailLookup::Found(EmailMatch {
                        key: p.key,
                        name: p.name,
                    }),
                    (_, MatchRule::Erased) => EmailLookup::Erased,
                    _ => EmailLookup::NotFound,
                })
            }
            Err(DirectoryError::Invalid(_)) => Ok(EmailLookup::Invalid),
            Err(DirectoryError::NotFound) => Ok(EmailLookup::NotFound),
            Err(e) => {
                tracing::warn!(error = %e, "campaigns: the Directory call failed");
                Err(PortError)
            }
        }
    }

    async fn serves(&self, _: &Ctx) -> bool {
        true
    }
}

/// The production `PersonByEmail`: the Directory while it serves the caller, else the CRM's.
pub(crate) struct SwitchingByEmail {
    gate: DirectoryGate,
    directory: DirectoryByEmail,
    crm: CrmByEmail,
}

impl SwitchingByEmail {
    pub(crate) fn new(p: &Platform, crm: CrmByEmail) -> Self {
        Self {
            gate: gate(p),
            directory: DirectoryByEmail::new(p),
            crm,
        }
    }
}

#[async_trait]
impl PersonByEmail for SwitchingByEmail {
    async fn find(&self, cx: &Ctx, email: &str) -> Result<EmailLookup, PortError> {
        self.find_in(cx, email, None).await
    }

    async fn find_in(
        &self,
        cx: &Ctx,
        email: &str,
        project: Option<Uuid>,
    ) -> Result<EmailLookup, PortError> {
        if self.gate.serves(cx).await {
            self.directory.find_in(cx, email, project).await
        } else {
            self.crm.find_in(cx, email, project).await
        }
    }

    async fn serves(&self, cx: &Ctx) -> bool {
        self.gate.serves(cx).await
    }
}
