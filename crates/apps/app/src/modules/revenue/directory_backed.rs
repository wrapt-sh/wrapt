//! Revenue's `CompanyDirectory` over the Directory (DR4 task 2) and the adapter that picks
//! between it and the CRM's.
//!
//! [`DirectoryCompanies`] gives, for the same input and caller, the answer of
//! [`CrmDirectory`](super::directory::CrmDirectory): the same errors mapped the same way, the same
//! module-level read check (`module_access(cx, Read)` of the CRM module, design D2) where the CRM
//! makes one, the CRM's row check on the one company it returns, the same chunking of key
//! batches, the same normalisation, minimum length, limit of five and ten-minute names cache of the
//! name search. The Directory carries no CRM kill switch: its reads are for the times the CRM is
//! off, so `crm.enabled` does not close them (the reason for the adapter), and a manual link
//! never answers `CrmUnavailable` while the Directory serves.
//!
//! [`SwitchingCompanies`] is the production adapter: the Directory when
//! [`DirectoryGate::serves`](crate::modules::directory::DirectoryGate::serves) for the caller,
//! the CRM's otherwise, so an installation whose back-fill has not finished behaves as before.

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use tokio::sync::Mutex;
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{CompanyResolution, MAX_COMPANY_BRIEFS, MatchRule};
use wrapt_directory_api::{
    DirectoryError, DirectoryResolver, EntityLookup, Organization, ProjectFilter, SourceArrival,
};
use wrapt_revenue::{AccountCompany, CompanyDirectory, CompanyInfo, PayingCustomer};
use wrapt_revenue_api::RevenueError;

use super::directory::{CACHE, CrmDirectory, normal};
use crate::Platform;
use crate::modules::directory::creation::Creator;
use crate::modules::directory::resolve::{
    crm_company_resolution, crm_project_in, lookup, resolver,
};
use crate::modules::directory::sources::{PAYING_CUSTOMERS, paying_request};
use crate::modules::directory::{DirectoryGate, gate};

/// The page size of the company listing behind the name search.
const PAGE: i64 = 500;

type Companies = Option<(Instant, Vec<(String, String)>)>;

/// `CompanyDirectory` over the Directory's resolver.
pub(crate) struct DirectoryCompanies {
    projects: wrapt_projects::Projects,
    reads: Arc<dyn DirectoryResolver>,
    names: Mutex<Companies>,
}

impl DirectoryCompanies {
    pub(crate) fn new(p: &Platform) -> Self {
        Self {
            projects: p.projects.clone(),
            reads: resolver(p),
            names: Mutex::new(None),
        }
    }

    /// The CRM's `module_access(cx, Read)`: `Err` is the CRM's `Forbidden`.
    fn module_read(cx: &Ctx) -> Result<(), ()> {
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
        .map_err(|_: AuthzError| ())
    }

    /// The CRM's `require_row(cx, Read, ..)` for the organization a read returned.
    fn row_readable(cx: &Ctx, o: &Organization) -> bool {
        let standard = &o.row.standard;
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
        let facts = wrapt_authz::ProjectFacts {
            project: Some(o.row.project_id),
            ..wrapt_authz::ProjectFacts::in_project(Uuid::nil())
        };
        matches!(
            wrapt_authz::decide_in_project(
                cx.principal(),
                Action::Read,
                &Resource {
                    id: o.row.id,
                    module: wrapt_crm_api::MODULE,
                    visibility,
                    acl_principals: &standard.acl_principals,
                    data_class,
                },
                &facts,
            ),
            wrapt_authz::ProjectDecision::Allow
        )
    }

    fn failure(error: &DirectoryError) -> RevenueError {
        tracing::warn!(error = %error, "revenue: the Directory call failed");
        RevenueError::Unavailable
    }

    async fn keyed(&self, cx: &Ctx, key: &str) -> Result<Option<CompanyInfo>, RevenueError> {
        let Some(which) = lookup(wrapt_crm_api::COMPANY.as_str(), key) else {
            return Ok(None);
        };
        match self.reads.organization_by(cx, which).await {
            Ok(Some(found))
                if Self::row_readable(cx, &found.organization)
                    && found
                        .asked
                        .as_ref()
                        .is_none_or(|a| Self::row_readable(cx, a)) =>
            {
                let row = &found.organization.row;
                Ok(Some(CompanyInfo {
                    id: row.id,
                    key: format!("{}-{}", wrapt_crm_api::COMPANY, row.number),
                    name: row.name.clone(),
                }))
            }
            Ok(_) => Ok(None),
            Err(e) => Err(Self::failure(&e)),
        }
    }

    /// `(key, name)` of every readable organization, as the CRM export gives them.
    async fn companies(&self, cx: &Ctx) -> Result<Vec<(String, String)>, RevenueError> {
        let mut cache = self.names.lock().await;
        if let Some((at, list)) = cache.as_ref()
            && at.elapsed() < CACHE
        {
            return Ok(list.clone());
        }
        let agent = cx.principal().kind == PrincipalKind::Agent
            || cx.principal().plugin_id.is_some()
            || cx.principal().agent.is_some()
            || cx.actor().kind() == ActorKind::Agent;
        let mut list: Vec<(String, String)> = Vec::new();
        // The CRM refuses its export to an unauthorized caller and to agents; the names cache
        // keeps that empty answer.
        if Self::module_read(cx).is_ok() && !agent {
            let filter = self.filter(cx).await?;
            let mut after = None;
            loop {
                let page = self
                    .reads
                    .organization_page(cx, &filter, after, PAGE)
                    .await
                    .map_err(|e| Self::failure(&e))?;
                let Some(last) = page.last().map(|o| o.row.number) else {
                    break;
                };
                let full = i64::try_from(page.len()).unwrap_or(0) == PAGE;
                list.extend(page.into_iter().map(|o| {
                    (
                        format!("{}-{}", wrapt_crm_api::COMPANY, o.row.number),
                        o.row.name,
                    )
                }));
                if !full {
                    break;
                }
                after = Some(last);
            }
        }
        *cache = Some((Instant::now(), list.clone()));
        Ok(list)
    }

    /// The projects the listing covers: all while the principal reaches every project, else the
    /// one the CRM resolves for it.
    async fn filter(&self, cx: &Ctx) -> Result<ProjectFilter, RevenueError> {
        let principal = cx.principal();
        if !principal.projects.is_scoped() || principal.is_system() {
            return Ok(ProjectFilter::Any);
        }
        crm_project_in(&self.projects, cx)
            .await
            .map(ProjectFilter::One)
            .map_err(|_| RevenueError::Unavailable)
    }
}

#[async_trait]
impl CompanyDirectory for DirectoryCompanies {
    async fn resolve(&self, cx: &Ctx, hint: &str) -> Result<CompanyResolution, RevenueError> {
        let none = || CompanyResolution {
            company: None,
            rule: MatchRule::NoMatch,
            relationship: None,
        };
        if Self::module_read(cx).is_err() {
            return Ok(none());
        }
        let project = match crm_project_in(&self.projects, cx).await {
            Ok(project) => project,
            Err(wrapt_projects_api::ProjectsError::NotFound) => return Ok(none()),
            Err(e) => {
                tracing::warn!(error = %e, "revenue: the project could not be resolved");
                return Err(RevenueError::Unavailable);
            }
        };
        match self.reads.resolve_organization(cx, project, hint).await {
            Ok(answer) => Ok(crm_company_resolution(answer)),
            Err(e) => Err(Self::failure(&e)),
        }
    }

    async fn by_key(&self, cx: &Ctx, key: &str) -> Result<Option<CompanyInfo>, RevenueError> {
        self.keyed(cx, key).await
    }

    async fn by_keys(&self, cx: &Ctx, keys: &[String]) -> Result<Vec<CompanyInfo>, RevenueError> {
        let mut found = Vec::new();
        for chunk in keys.chunks(MAX_COMPANY_BRIEFS) {
            let which: Vec<EntityLookup> = chunk
                .iter()
                .filter_map(|k| lookup(wrapt_crm_api::COMPANY.as_str(), k))
                .collect();
            let briefs = self
                .reads
                .organization_briefs(cx, &which)
                .await
                .map_err(|e| Self::failure(&e))?;
            found.extend(briefs.into_iter().map(|b| CompanyInfo {
                id: b.id,
                key: format!(
                    "{}-{}",
                    wrapt_crm_api::COMPANY,
                    b.redirected_from.unwrap_or(b.number)
                ),
                name: b.name,
            }));
        }
        Ok(found)
    }

    async fn search(&self, cx: &Ctx, name: &str) -> Result<Vec<CompanyInfo>, RevenueError> {
        let wanted = normal(name);
        if wanted.len() < 3 {
            return Ok(Vec::new());
        }
        let mut found = Vec::new();
        for (key, company) in self.companies(cx).await? {
            let n = normal(&company);
            let like = n == wanted
                || n.starts_with(&format!("{wanted} "))
                || wanted.starts_with(&format!("{n} "));
            if like && let Some(info) = self.by_key(cx, &key).await? {
                found.push(info);
            }
            if found.len() == 5 {
                break;
            }
        }
        Ok(found)
    }

    async fn account_company(
        &self,
        cx: &Ctx,
        account_ref: &str,
    ) -> Result<AccountCompany, RevenueError> {
        match self.reads.account_organization(cx, account_ref).await {
            Ok(found) => Ok(AccountCompany::Linked(found.map(|o| CompanyInfo {
                id: o.id,
                key: format!("{}-{}", wrapt_crm_api::COMPANY, o.number),
                name: o.name,
            }))),
            Err(e) => Err(Self::failure(&e)),
        }
    }
}

/// The production `CompanyDirectory`: the Directory while it serves the caller, else the CRM's.
pub(crate) struct SwitchingCompanies {
    gate: DirectoryGate,
    /// Revenue's own delegated writer, for its creation source.
    creator: Creator,
    directory: DirectoryCompanies,
    crm: CrmDirectory,
}

impl SwitchingCompanies {
    pub(crate) fn new(p: &Platform) -> Self {
        Self {
            gate: gate(p),
            creator: Creator::new(p, "revenue", wrapt_revenue::SCHEMA),
            directory: DirectoryCompanies::new(p),
            crm: CrmDirectory::new(p),
        }
    }
}

#[async_trait]
impl CompanyDirectory for SwitchingCompanies {
    fn available(&self) -> bool {
        self.crm.available()
    }

    async fn available_for(&self, cx: &Ctx) -> bool {
        self.gate.serves(cx).await || self.crm.available()
    }

    async fn resolve(&self, cx: &Ctx, hint: &str) -> Result<CompanyResolution, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.resolve(cx, hint).await
        } else {
            self.crm.resolve(cx, hint).await
        }
    }

    async fn by_key(&self, cx: &Ctx, key: &str) -> Result<Option<CompanyInfo>, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.by_key(cx, key).await
        } else {
            self.crm.by_key(cx, key).await
        }
    }

    async fn by_key_strict(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<CompanyInfo>, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.by_key_strict(cx, key).await
        } else {
            self.crm.by_key_strict(cx, key).await
        }
    }

    async fn by_keys(&self, cx: &Ctx, keys: &[String]) -> Result<Vec<CompanyInfo>, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.by_keys(cx, keys).await
        } else {
            self.crm.by_keys(cx, keys).await
        }
    }

    async fn search(&self, cx: &Ctx, name: &str) -> Result<Vec<CompanyInfo>, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.search(cx, name).await
        } else {
            self.crm.search(cx, name).await
        }
    }

    async fn account_company(
        &self,
        cx: &Ctx,
        account_ref: &str,
    ) -> Result<AccountCompany, RevenueError> {
        if self.gate.serves(cx).await {
            self.directory.account_company(cx, account_ref).await
        } else {
            Ok(AccountCompany::Projection)
        }
    }

    // The Directory alone knows these, whether its copy of the CRM's rows is complete or not.
    async fn made_from_paying(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
        domain: &str,
    ) -> Result<Option<CompanyInfo>, RevenueError> {
        let failed = |e: DirectoryError| DirectoryCompanies::failure(&e);
        let project = self
            .creator
            .source_project(cx, project)
            .await
            .map_err(failed)?;
        let Some(found) = self
            .directory
            .reads
            .resolve_organization_for(cx, project, domain, "revenue")
            .await
            .map_err(failed)?
            .organization
        else {
            return Ok(None);
        };
        let made = self
            .creator
            .source_made(cx, &[found.id])
            .await
            .map_err(failed)?;
        Ok(made.contains_key(&found.id).then(|| CompanyInfo {
            id: found.id,
            key: format!("{}-{}", wrapt_crm_api::COMPANY, found.number),
            name: found.name,
        }))
    }

    async fn create_paying(
        &self,
        cx: &Ctx,
        customer: &PayingCustomer,
        since: Timestamp,
    ) -> Result<bool, RevenueError> {
        let failed = |e: DirectoryError| DirectoryCompanies::failure(&e);
        let on = self
            .creator
            .source_on_since(cx, PAYING_CUSTOMERS)
            .await
            .map_err(failed)?;
        // A Directory that does not serve yet could make a second organization of one the CRM
        // knows: the next run asks again.
        if on.is_none_or(|on| since < on) || !self.gate.serves(cx).await {
            return Ok(false);
        }
        let project = self
            .creator
            .source_project(cx, customer.project)
            .await
            .map_err(failed)?;
        let request = paying_request(customer, project, SourceArrival::At(since));
        match self.creator.ensure_organization(cx, &request).await {
            Ok(done) => Ok(done.organization.is_some()),
            // A domain that is none is nobody's.
            Err(DirectoryError::Invalid(_)) => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }
}
