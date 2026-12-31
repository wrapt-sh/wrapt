//! System-only exports of CRM identity data for the Analytics sync job (CC6 D14 to D16,
//! ADR-0082, ADR-0062). The trait is not reachable over HTTP or MCP: the CRM builds it for the
//! worker. Every export returns one page per call, ordered by a stable keyset, so a caller
//! pages with the `next` cursor until it is `None`.
//!
//! `removed` is true for soft states (an unlinked account, a deleted or merged company and its
//! domains and firmographics, an erased or merged person). Hard deletions are absent rows; the
//! sync's full refresh tombstones them.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::{CompanyStatus, CrmError, Relationship, SourceKind};

/// Largest page an export serves.
pub const MAX_EXPORT_PAGE: u32 = 5000;

/// Which page of an export to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPage {
    /// The `next` of the previous batch; `None` for the first page. Opaque to the caller.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Rows per page, 1 to 5000.
    pub limit: u32,
}

/// One page of an export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBatch<T> {
    /// The rows, in cursor order.
    pub rows: Vec<T>,
    /// The cursor of the following page; `None` on the last page.
    #[serde(default)]
    pub next: Option<String>,
}

/// A registrable domain of a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyDomainRow {
    /// The registrable domain, lowercase.
    pub domain: String,
    /// The company id.
    pub company_id: Uuid,
    /// The company key, `C-n`.
    pub company_key: String,
    /// True when the company is deleted or merged.
    pub removed: bool,
}

/// A registrable domain of a company with the project the company belongs to (ADR-0112, PJ7
/// T7b). `project_id` is `None` until the CRM carries projects (PJ6): the consumer reads it as the
/// first project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCompanyDomainRow {
    /// The registrable domain, lowercase.
    pub domain: String,
    /// The company id.
    pub company_id: Uuid,
    /// The company key, `C-n`.
    pub company_key: String,
    /// The project of the company; `None` means the first project.
    #[serde(default)]
    pub project_id: Option<Uuid>,
    /// True when the company is deleted or merged.
    pub removed: bool,
}

/// A product account linked to a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCompanyRow {
    /// The account namespace; Analytics maps it to its properties.
    pub namespace: String,
    /// The account id inside the namespace.
    pub account_id: String,
    /// The company id.
    pub company_id: Uuid,
    /// The company key, `C-n`.
    pub company_key: String,
    /// True when the account is unlinked, or the company is deleted or merged.
    pub removed: bool,
}

/// A merged company and its survivor, so history written under the old id resolves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectRow {
    /// The merged-away company id.
    pub from_id: Uuid,
    /// The merged-away company key.
    pub from_key: String,
    /// The survivor's id.
    pub to_id: Uuid,
    /// The survivor's key.
    pub to_key: String,
}

/// A company for the analytics dimension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyDimRow {
    /// The company id.
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The status.
    pub status: CompanyStatus,
    /// The account owner.
    pub owner_id: Option<Uuid>,
    /// The effective relationship.
    pub relationship: Option<Relationship>,
    /// True when the company is deleted or merged.
    pub removed: bool,
}

/// A person's email as a one-way key, never the address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonKeyRow {
    /// HMAC-SHA256 of the canonical email with the shared pepper, 64 lowercase hex characters.
    pub email_hmac: String,
    /// The person id.
    pub person_id: Uuid,
    /// The person key, `P-n`.
    pub person_key: String,
    /// The person's primary company, if any.
    pub company_id: Option<Uuid>,
    /// True when the person is erased or merged.
    pub removed: bool,
}

/// Firmographic facts of a company.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmographicsRow {
    /// The company id.
    pub company_id: Uuid,
    /// The organisation size (employees).
    pub org_size: Option<i64>,
    /// The bucket of `org_size`, see [`employee_range`].
    pub employee_range: Option<String>,
    /// The industry.
    pub industry: Option<String>,
    /// The headquarters country.
    pub hq_country: Option<String>,
    /// The founding year.
    pub founded_year: Option<i32>,
    /// Where the facts came from.
    pub source_kind: Option<SourceKind>,
    /// When the facts were observed.
    pub observed_at: Option<Timestamp>,
    /// True when the company is deleted or merged.
    pub removed: bool,
}

/// Bucket of an organisation size for `dim.crm_company_firmographics.employee_range`
/// (ADR-0061). Zero, negative and unknown sizes have no bucket.
#[must_use]
pub fn employee_range(org_size: Option<i64>) -> Option<&'static str> {
    Some(match org_size? {
        ..=0 => return None,
        1..=10 => "1-10",
        11..=50 => "11-50",
        51..=200 => "51-200",
        201..=500 => "201-500",
        501..=1000 => "501-1000",
        1001..=5000 => "1001-5000",
        _ => "5001+",
    })
}

/// The CRM's exports for the Analytics sync (D14). `since` returns the rows whose change time
/// is at or after it; without it every row is returned.
#[wrapt_core::contract]
#[async_trait]
pub trait CrmExports: Send + Sync {
    /// Company domains, keyed `(change time, domain)`.
    async fn company_domains(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, CrmError>;

    /// Company domains with the company's project, same keyset and paging as
    /// [`CrmExports::company_domains`]. The default carries no project (`None`, the first
    /// project); the CRM overrides it when companies belong to projects (PJ6).
    async fn company_domains_by_project(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<ProjectCompanyDomainRow>, CrmError> {
        let batch = self.company_domains(since, page).await?;
        Ok(ExportBatch {
            rows: batch
                .rows
                .into_iter()
                .map(|r| ProjectCompanyDomainRow {
                    domain: r.domain,
                    company_id: r.company_id,
                    company_key: r.company_key,
                    project_id: None,
                    removed: r.removed,
                })
                .collect(),
            next: batch.next,
        })
    }

    /// Product account links, keyed `(change time, namespace, account id)`.
    async fn account_companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, CrmError>;

    /// Merged companies and their survivors, keyed `(change time, company id)`.
    async fn company_redirects(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, CrmError>;

    /// Companies, keyed `(change time, company id)`.
    async fn companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDimRow>, CrmError>;

    /// Person email keys, keyed `(change time, email HMAC)`; empty without a pepper.
    async fn person_email_keys(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, CrmError>;

    /// Firmographics, keyed `(change time, company id)`.
    async fn company_firmographics(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<FirmographicsRow>, CrmError>;
}
