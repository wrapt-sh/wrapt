//! System-only exports of the Directory's base rows for the Analytics sync (ADR-0126 section 14,
//! plan DR4 task 6). The trait is not reachable over HTTP or MCP: the composition root builds it
//! for the sync job. It mirrors the CRM's exports of the same tables (`CrmExports`): every export
//! returns one page per call, ordered by a stable keyset, so a caller pages with the `next`
//! cursor until it is `None`; `since` returns the rows whose change time is at or after it, and
//! without it every current row is returned.
//!
//! `removed` is true for soft states: an unlinked account, a trashed or merged organization and
//! its domains, a trashed, merged or erased person. A hard-deleted domain or address is a closed
//! identifier: with `since` the Directory also returns it as a `removed` row (the CRM cannot, a
//! deleted row leaves no trace), so an incremental export is a superset of the CRM's, and
//! applying it by key gives the same state. A full export (`since = None`) returns no closed
//! row and equals the CRM's.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::DirectoryError;

/// Largest page an export serves.
pub const MAX_EXPORT_PAGE: u32 = 5000;

/// Which page of an export to read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportPage {
    /// The `next` of the previous batch; `None` for the first page. Opaque to the caller.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Rows per page, 1 to 5000 (larger values are served as 5000).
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

/// The status of an organization as the Analytics dimension knows it. A trashed organization is
/// `active` with `removed` set; the Directory does not remember whether it was hidden before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportCompanyStatus {
    /// Live (or trashed: see `removed`).
    Active,
    /// Hidden from suggestions.
    Hidden,
    /// Merged into another organization.
    Merged,
}

impl ExportCompanyStatus {
    /// The wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Hidden => "hidden",
            Self::Merged => "merged",
        }
    }
}

/// A registrable domain of an organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyDomainRow {
    /// The registrable domain, lowercase.
    pub domain: String,
    /// The organization id.
    pub company_id: Uuid,
    /// The organization key, `C-n`.
    pub company_key: String,
    /// True when the organization is trashed or merged, or the domain was released.
    pub removed: bool,
}

/// A registrable domain of an organization with its project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectCompanyDomainRow {
    /// The registrable domain, lowercase.
    pub domain: String,
    /// The organization id.
    pub company_id: Uuid,
    /// The organization key, `C-n`.
    pub company_key: String,
    /// The project of the domain; `None` means the first project (the Directory always knows it).
    #[serde(default)]
    pub project_id: Option<Uuid>,
    /// True when the organization is trashed or merged, or the domain was released.
    pub removed: bool,
}

/// A product account linked to an organization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountCompanyRow {
    /// The account namespace.
    pub namespace: String,
    /// The account id inside the namespace.
    pub account_id: String,
    /// The organization id.
    pub company_id: Uuid,
    /// The organization key, `C-n`.
    pub company_key: String,
    /// True when the account is unlinked, or the organization is trashed or merged.
    pub removed: bool,
}

/// A merged organization and its survivor, so history written under the old id resolves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectRow {
    /// The merged-away organization id.
    pub from_id: Uuid,
    /// The merged-away organization key.
    pub from_key: String,
    /// The survivor's id.
    pub to_id: Uuid,
    /// The survivor's key.
    pub to_key: String,
}

/// The base part of an organization for the analytics dimension (no owner, no relationship:
/// those are CRM facets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompanyBaseRow {
    /// The organization id.
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// The name.
    pub name: String,
    /// The status.
    pub status: ExportCompanyStatus,
    /// True when the organization is trashed or merged.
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
    /// The person's organization: the holder of the address's domain, else the person's only
    /// current affiliation.
    pub company_id: Option<Uuid>,
    /// True when the person is erased, merged or trashed, or the address was released.
    pub removed: bool,
}

/// The Directory's exports for the Analytics sync. `since` returns the rows whose change time is
/// at or after it; without it every current row is returned. A fenced Directory answers
/// [`DirectoryError::Fenced`], never an empty page.
#[wrapt_core::contract]
#[async_trait]
pub trait DirectoryExports: Send + Sync {
    /// Organization domains, keyed `(change time, domain, project, identifier)`.
    ///
    /// # Errors
    /// [`DirectoryError`] for a bad cursor, a fence or a database failure.
    async fn company_domains(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, DirectoryError>;

    /// Organization domains with their project, same keyset and paging as
    /// [`DirectoryExports::company_domains`].
    ///
    /// # Errors
    /// [`DirectoryError`].
    async fn company_domains_by_project(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<ProjectCompanyDomainRow>, DirectoryError>;

    /// Product account links (one row per account), keyed `(change time, namespace, account id)`.
    ///
    /// # Errors
    /// [`DirectoryError`].
    async fn account_companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, DirectoryError>;

    /// Merged organizations and their survivors, keyed `(change time, organization id)`.
    ///
    /// # Errors
    /// [`DirectoryError`].
    async fn company_redirects(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, DirectoryError>;

    /// Organizations (base part), keyed `(change time, organization id)`.
    ///
    /// # Errors
    /// [`DirectoryError`].
    async fn companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyBaseRow>, DirectoryError>;

    /// Person email keys, keyed `(change time, email, identifier)`; empty without a pepper.
    ///
    /// # Errors
    /// [`DirectoryError`].
    async fn person_email_keys(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, DirectoryError>;
}

/// The Analytics-owned cleanup of the Directory-derived ClickHouse dimensions (ADR-0126 sections
/// 11 and 14). The Directory's purge handler calls it after its fence; the composition root binds
/// Analytics' implementation. The trait lives here, not in the Analytics API, so the Directory
/// (a foundation) needs no manifest edge to a plugin that depends on it.
#[wrapt_core::contract]
#[async_trait]
pub trait DirectoryDimensionsPurge: Send + Sync {
    /// Physically deletes the base `dim` rows Analytics copied from the Directory, and clears the
    /// Directory sync's cursor (the CRM sync owns them again). Serialised against a sync in
    /// flight, idempotent, and a no-op when no ClickHouse is configured.
    ///
    /// # Errors
    /// [`DirectoryError::Unavailable`] when ClickHouse is configured but cannot be reached or a
    /// store does not answer; the purge fails and is retried.
    async fn purge_directory_dimensions(&self, cx: &wrapt_core::Ctx) -> Result<(), DirectoryError>;
}
