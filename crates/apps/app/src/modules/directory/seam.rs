//! The test seam of the Directory-backed caller reads (DR4 design D3, plan DR4 task 1).
//!
//! Each caller that moves to the Directory (Revenue, Meetings, Campaigns, Mail, Analytics) reads
//! people, organizations and accounts through one port. This module builds that port with the
//! read path FORCED, bypassing [`DirectoryGate`](super::DirectoryGate), so the replay tests can run
//! the same recorded input through both paths and compare:
//!
//! | Caller | Factory | CRM path (today) |
//! |---|---|---|
//! | Revenue | [`revenue_companies`] | the app's `CrmDirectory` |
//! | Campaigns | [`campaigns_people_by_email`] | the app's `CrmByEmail` |
//! | Mail | [`mail_sources`] | the CRM arms of Outreach's `AppSources` |
//! | Meetings | [`meetings_match`] | `match_participants`, then `resolve_person` (never create) per address, as the job does |
//! | Analytics | [`analytics_base_rows`] | `wrapt_crm::exports` paged to the end |
//!
//! Every `ReadPath::Directory` arm that is not built yet is a stub that answers the port's "unavailable" error until the
//! caller's builder replaces it with the real Directory-backed adapter. Production wiring is NOT
//! switched here: it still builds the CRM adapters directly, and each caller's builder moves it to
//! "gate serves ? Directory : CRM" with these factories.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use wrapt_campaigns::ports::PersonByEmail;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{CreatePolicy, CrmError, ExportBatch, ExportPage, MatchRequest, MatchRule};
use wrapt_directory_api::DirectoryError;
use wrapt_meetings::{DirectoryLinkError, ParticipantDirectory};
use wrapt_outreach_api::SourceAccess;
use wrapt_revenue::CompanyDirectory;

use super::resolve::crm_person_resolution;
use crate::Platform;
use crate::modules::meetings_directory::DirectoryParticipants;

/// Which implementation a seam factory builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadPath {
    /// Today's CRM-backed implementation.
    Crm,
    /// The Directory-backed implementation (a stub until the caller's builder replaces it).
    Directory,
}

/// Why a seam function that has no port of its own failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeamError {
    /// The path is not built yet (the stub) or the Directory does not answer.
    Unavailable,
    /// The CRM path failed; the text is the CRM's error.
    Failed(String),
}

impl fmt::Display for SeamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("the read path is unavailable"),
            Self::Failed(e) => write!(f, "the CRM failed: {e}"),
        }
    }
}

impl std::error::Error for SeamError {}

// ------------------------------------------------------------------------------------- Revenue

/// Revenue's `CompanyDirectory` with the path forced.
#[must_use]
pub fn revenue_companies(p: &Platform, path: ReadPath) -> Arc<dyn CompanyDirectory> {
    match path {
        ReadPath::Crm => Arc::new(crate::modules::revenue::directory::CrmDirectory::new(p)),
        ReadPath::Directory => {
            Arc::new(crate::modules::revenue::directory_backed::DirectoryCompanies::new(p))
        }
    }
}

// ----------------------------------------------------------------------------------- Campaigns

/// Campaigns' `PersonByEmail` with the path forced.
#[must_use]
pub fn campaigns_people_by_email(p: &Platform, path: ReadPath) -> Arc<dyn PersonByEmail> {
    match path {
        ReadPath::Crm => Arc::new(crate::modules::campaigns::CrmByEmail(
            crate::modules::crm::service(p),
        )),
        ReadPath::Directory => Arc::new(
            crate::modules::campaigns_directory::DirectoryByEmail::new(p),
        ),
    }
}

// ----------------------------------------------------------------------------------------- Mail

/// Outreach's `SourceAccess` with the path forced. Only the CRM sources (`SourceKind::CrmPerson`
/// and `CrmCompany`) are routed; the CRM path is the same code `AppSources` runs for them.
#[must_use]
pub fn mail_sources(p: &Platform, path: ReadPath) -> Arc<dyn SourceAccess> {
    match path {
        ReadPath::Crm => Arc::new(crate::modules::outreach::CrmSources::new(p)),
        ReadPath::Directory => Arc::new(crate::modules::outreach::DirectoryCrmSources::new(p)),
    }
}

// -------------------------------------------------------------------------------------- Meetings

/// What the Meetings match is asked: the participants of one meeting (the same request the job
/// sends the CRM).
pub type ParticipantInput = MatchRequest;

/// What the CRM path says about one participant address, as the Meetings job learns it by calling
/// `resolve_person` with `CreatePolicy::Never` after `match_participants`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddressLink {
    /// The address as given.
    pub email: String,
    /// The person's key (`P-n`) when the address belongs to a person.
    pub person: Option<String>,
    /// The company key (`C-n`) the person is at for this address.
    pub company: Option<String>,
    /// The rule that decided.
    pub rule: MatchRule,
}

/// The links of one participant list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParticipantLinks {
    /// One entry per participant, in input order.
    pub addresses: Vec<AddressLink>,
    /// The keys of the companies the participants belong to, sorted.
    pub companies: Vec<String>,
    /// The primary company's key.
    pub primary_company: Option<String>,
}

/// Runs the participant match of one meeting with the path forced.
///
/// `Crm` calls `match_participants` (which may create a person at a known organization, record a
/// suggestion for an unknown business domain and give the relationship category) and then
/// `resolve_person(.., Never)` for every address, as the Meetings job does. `Directory` is the
/// matcher Meetings uses while the CRM cannot answer ([`DirectoryParticipants`]): it links known
/// people and organizations and creates, records and suggests nothing.
///
/// # Errors
/// [`SeamError`].
pub async fn meetings_match(
    p: &Platform,
    path: ReadPath,
    cx: &Ctx,
    input: &ParticipantInput,
) -> Result<ParticipantLinks, SeamError> {
    match path {
        ReadPath::Directory => {
            let directory = DirectoryParticipants::forced(p);
            let refused = |e: DirectoryLinkError| match e {
                // The CRM's refusal of a caller who may not write, as its error reads.
                DirectoryLinkError::Forbidden => SeamError::Failed(CrmError::Forbidden.to_string()),
                DirectoryLinkError::Unavailable => SeamError::Unavailable,
            };
            let links = directory.link(cx, input.clone()).await.map_err(refused)?;
            let mut addresses = Vec::new();
            for participant in &input.participants {
                let r = crm_person_resolution(
                    directory
                        .address(cx, &participant.email)
                        .await
                        .map_err(refused)?,
                );
                addresses.push(AddressLink {
                    email: participant.email.clone(),
                    person: r.person.map(|x| x.key),
                    company: r.company.map(|x| x.key),
                    rule: r.rule,
                });
            }
            let companies: BTreeSet<String> = links
                .matches
                .companies
                .into_iter()
                .map(|c| c.company.key)
                .collect();
            Ok(ParticipantLinks {
                addresses,
                companies: companies.into_iter().collect(),
                primary_company: links.matches.primary_company.map(|c| c.key),
            })
        }
        ReadPath::Crm => {
            let crm = crate::modules::crm::service(p);
            let failed = |e: CrmError| SeamError::Failed(e.to_string());
            let matches = crm
                .match_participants(cx, input.clone())
                .await
                .map_err(failed)?;
            let mut addresses = Vec::new();
            for participant in &input.participants {
                let display = participant
                    .display_name
                    .as_deref()
                    .filter(|n| !n.trim().is_empty());
                let r = crm
                    .resolve_person(cx, &participant.email, display, CreatePolicy::Never)
                    .await
                    .map_err(failed)?;
                addresses.push(AddressLink {
                    email: participant.email.clone(),
                    person: r.person.map(|x| x.key),
                    company: r.company.map(|x| x.key),
                    rule: r.rule,
                });
            }
            let companies: BTreeSet<String> = matches
                .companies
                .into_iter()
                .map(|c| c.company.key)
                .collect();
            Ok(ParticipantLinks {
                addresses,
                companies: companies.into_iter().collect(),
                primary_company: matches.primary_company.map(|c| c.key),
            })
        }
    }
}

// ------------------------------------------------------------------------------------ Analytics

/// A base table of the Analytics dimension sync that the Directory takes over (plan DR4 task 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseTable {
    /// `dim.crm_company_domains`.
    CompanyDomains,
    /// `dim.crm_company_domains` with the project.
    CompanyDomainsByProject,
    /// `dim.crm_account_companies`.
    AccountCompanies,
    /// `dim.crm_company_redirects`.
    CompanyRedirects,
    /// The base part of `dim.crm_companies`: id, key, name, status, removed.
    Companies,
    /// `dim.crm_person_email_keys`.
    PersonEmailKeys,
}

impl BaseTable {
    /// Every table.
    pub const ALL: [Self; 6] = [
        Self::CompanyDomains,
        Self::CompanyDomainsByProject,
        Self::AccountCompanies,
        Self::CompanyRedirects,
        Self::Companies,
        Self::PersonEmailKeys,
    ];
}

/// The pepper the seam keys person emails with when the platform has none, so `person_email_keys`
/// is not empty in tests. Both paths use [`seam_pepper`].
const SEAM_PEPPER: &[u8] = b"directory-replay-pepper";

/// The pepper both read paths key email HMACs with: the platform's, else a fixed test one.
#[must_use]
pub fn seam_pepper(p: &Platform) -> Vec<u8> {
    crate::modules::analytics::email_pepper(p).unwrap_or_else(|| SEAM_PEPPER.to_vec())
}

/// Rows per page of the seam: small, so the paging itself is compared.
const SEAM_PAGE: u32 = 3;

/// Every row of one base table as JSON values, normalised for comparison (sorted by their text).
///
/// `Crm` pages `wrapt_crm::exports(..)` to the end; `Directory` pages
/// [`exports`](super::exports) the same way, with the same page size and pepper.
///
/// # Errors
/// [`SeamError`].
pub async fn analytics_base_rows(
    p: &Platform,
    path: ReadPath,
    table: BaseTable,
) -> Result<Vec<Value>, SeamError> {
    analytics_base_rows_since(p, path, table, None).await
}

/// [`analytics_base_rows`] for the rows changed at or after `since` (all rows without it).
///
/// # Errors
/// [`SeamError`].
pub async fn analytics_base_rows_since(
    p: &Platform,
    path: ReadPath,
    table: BaseTable,
    since: Option<Timestamp>,
) -> Result<Vec<Value>, SeamError> {
    let mut rows: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    match path {
        ReadPath::Crm => {
            let exports = crate::modules::crm::exports(p, Some(seam_pepper(p)));
            let failed = |e: CrmError| SeamError::Failed(e.to_string());
            loop {
                let page = ExportPage {
                    cursor: cursor.take(),
                    limit: SEAM_PAGE,
                };
                let next = match table {
                    BaseTable::CompanyDomains => collect(
                        &mut rows,
                        exports.company_domains(since, page).await.map_err(failed)?,
                    ),
                    BaseTable::CompanyDomainsByProject => collect(
                        &mut rows,
                        exports
                            .company_domains_by_project(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::AccountCompanies => collect(
                        &mut rows,
                        exports
                            .account_companies(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::CompanyRedirects => collect(
                        &mut rows,
                        exports
                            .company_redirects(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::Companies => {
                        let batch = exports.companies(since, page).await.map_err(failed)?;
                        let next = batch.next.clone();
                        for row in batch.rows {
                            rows.push(serde_json::json!({
                                "id": row.id, "key": row.key, "name": row.name,
                                "status": row.status, "removed": row.removed,
                            }));
                        }
                        next
                    }
                    BaseTable::PersonEmailKeys => collect(
                        &mut rows,
                        exports
                            .person_email_keys(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                };
                match next {
                    Some(n) => cursor = Some(n),
                    None => break,
                }
            }
        }
        ReadPath::Directory => {
            let exports = super::exports(p, Some(seam_pepper(p)));
            let failed = |e: DirectoryError| match e {
                DirectoryError::Unavailable => SeamError::Unavailable,
                other => SeamError::Failed(other.to_string()),
            };
            loop {
                let page = wrapt_directory_api::ExportPage {
                    cursor: cursor.take(),
                    limit: SEAM_PAGE,
                };
                let next = match table {
                    BaseTable::CompanyDomains => collect_directory(
                        &mut rows,
                        exports.company_domains(since, page).await.map_err(failed)?,
                    ),
                    BaseTable::CompanyDomainsByProject => collect_directory(
                        &mut rows,
                        exports
                            .company_domains_by_project(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::AccountCompanies => collect_directory(
                        &mut rows,
                        exports
                            .account_companies(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::CompanyRedirects => collect_directory(
                        &mut rows,
                        exports
                            .company_redirects(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                    BaseTable::Companies => collect_directory(
                        &mut rows,
                        exports.companies(since, page).await.map_err(failed)?,
                    ),
                    BaseTable::PersonEmailKeys => collect_directory(
                        &mut rows,
                        exports
                            .person_email_keys(since, page)
                            .await
                            .map_err(failed)?,
                    ),
                };
                match next {
                    Some(n) => cursor = Some(n),
                    None => break,
                }
            }
        }
    }
    rows.sort_by_key(Value::to_string);
    Ok(rows)
}

/// Appends the Directory batch's rows as JSON and returns its cursor.
fn collect_directory<T: Serialize>(
    rows: &mut Vec<Value>,
    batch: wrapt_directory_api::ExportBatch<T>,
) -> Option<String> {
    rows.extend(
        batch
            .rows
            .iter()
            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null)),
    );
    batch.next
}

/// Appends the batch's rows as JSON and returns its cursor.
fn collect<T: Serialize>(rows: &mut Vec<Value>, batch: ExportBatch<T>) -> Option<String> {
    rows.extend(
        batch
            .rows
            .iter()
            .map(|r| serde_json::to_value(r).unwrap_or(Value::Null)),
    );
    batch.next
}
