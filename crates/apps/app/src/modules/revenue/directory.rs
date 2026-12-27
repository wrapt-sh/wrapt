//! The CRM as Revenue's mapping job sees it (plan DT7c D16): `CompanyDirectory` over
//! [`CrmService`]. The resolver is C4 `resolve_company`; a company by key is `CrmService::company`
//! (which follows a merge to the survivor); the CRM has no name search, so the Unmapped queue's
//! name-only suggestions read the companies list of the system CSV export (key and name only),
//! cached for ten minutes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex;
use wrapt_core::Ctx;
use wrapt_crm_api::{
    CompanyResolution, CrmError, CrmService, ExportEntity, MAX_COMPANY_BRIEFS, MatchRule,
};
use wrapt_plugins_api::Optional;
use wrapt_revenue::{CompanyDirectory, CompanyInfo};
use wrapt_revenue_api::RevenueError;

use crate::Platform;

pub(super) const CACHE: Duration = Duration::from_secs(600);

/// `(key, name)` pairs and when they were read.
type Companies = Option<(Instant, Vec<(String, String)>)>;

/// `CompanyDirectory` over the CRM service.
///
/// The CRM is an optional neighbour of Revenue (PL7 Revenue): the handle is `None` while the CRM
/// plugin is not enabled, and then nothing resolves and nothing is found.
pub(crate) struct CrmDirectory {
    crm: Optional<dyn CrmService>,
    names: Mutex<Companies>,
}

impl CrmDirectory {
    pub(crate) fn new(p: &Platform) -> Self {
        Self {
            crm: Optional::bound(
                wrapt_crm_api::MODULE,
                Arc::new(p.plugin_gate.clone()),
                wrapt_crm::service(super::super::crm::deps(p, &wrapt_crm::LateCrm::new())),
            ),
            names: Mutex::new(None),
        }
    }

    /// `(key, name)` of every readable company.
    async fn companies(&self, cx: &Ctx) -> Result<Vec<(String, String)>, RevenueError> {
        let mut cache = self.names.lock().await;
        if let Some((at, list)) = cache.as_ref()
            && at.elapsed() < CACHE
        {
            return Ok(list.clone());
        }
        let Some(crm) = self.crm.get() else {
            return Ok(Vec::new());
        };
        let csv = match crm.export(cx, ExportEntity::Companies).await {
            Ok(csv) => csv,
            // Not cached: the list is empty only while the CRM is off, and must come back after
            // an enable (ADR-0115, PL7 CRM).
            Err(CrmError::Disabled) => return Ok(Vec::new()),
            Err(CrmError::Forbidden) => String::new(),
            Err(_) => return Err(RevenueError::Unavailable),
        };
        let list: Vec<(String, String)> = records(&csv)
            .into_iter()
            .skip(1)
            .filter_map(|r| Some((r.first()?.clone(), r.get(1)?.clone())))
            .collect();
        *cache = Some((Instant::now(), list.clone()));
        Ok(list)
    }
}

/// RFC 4180 records of `text`.
fn records(text: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', true) => quoted = false,
            ('"', false) if field.is_empty() => quoted = true,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                out.push(std::mem::take(&mut row));
            }
            (c, _) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        out.push(row);
    }
    out
}

pub(super) fn normal(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn failure(error: &CrmError) -> RevenueError {
    tracing::warn!(error = %error, "revenue: the CRM call failed");
    RevenueError::Unavailable
}

fn no_match() -> CompanyResolution {
    CompanyResolution {
        company: None,
        rule: MatchRule::NoMatch,
        relationship: None,
    }
}

#[async_trait]
impl CompanyDirectory for CrmDirectory {
    fn available(&self) -> bool {
        self.crm.is_available()
    }

    async fn resolve(&self, cx: &Ctx, hint: &str) -> Result<CompanyResolution, RevenueError> {
        let Some(crm) = self.crm.get() else {
            return Ok(no_match());
        };
        match crm.resolve_company(cx, hint).await {
            Ok(answer) => Ok(answer),
            Err(CrmError::Disabled | CrmError::Forbidden | CrmError::NotFound) => {
                Ok(CompanyResolution {
                    company: None,
                    rule: MatchRule::NoMatch,
                    relationship: None,
                })
            }
            Err(e) => Err(failure(&e)),
        }
    }

    async fn by_key(&self, cx: &Ctx, key: &str) -> Result<Option<CompanyInfo>, RevenueError> {
        let Some(crm) = self.crm.get() else {
            return Ok(None);
        };
        match crm.company(cx, key).await {
            Ok(c) => Ok(Some(CompanyInfo {
                id: c.id.as_uuid(),
                key: c.key,
                name: c.name,
            })),
            Err(CrmError::NotFound | CrmError::Disabled | CrmError::Forbidden) => Ok(None),
            Err(e) => Err(failure(&e)),
        }
    }

    async fn by_key_strict(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<CompanyInfo>, RevenueError> {
        let Some(crm) = self.crm.get() else {
            return Err(RevenueError::CrmUnavailable);
        };
        match crm.company(cx, key).await {
            Ok(c) => Ok(Some(CompanyInfo {
                id: c.id.as_uuid(),
                key: c.key,
                name: c.name,
            })),
            Err(CrmError::Disabled) => Err(RevenueError::CrmUnavailable),
            Err(CrmError::NotFound | CrmError::Forbidden) => Ok(None),
            Err(e) => Err(failure(&e)),
        }
    }

    async fn by_keys(&self, cx: &Ctx, keys: &[String]) -> Result<Vec<CompanyInfo>, RevenueError> {
        let mut found = Vec::new();
        for chunk in keys.chunks(MAX_COMPANY_BRIEFS) {
            let Some(crm) = self.crm.get() else {
                return Ok(Vec::new());
            };
            match crm.company_names(cx, chunk).await {
                // A merged key is answered under the key that was asked for, as the survivor's
                // name, until the `crm_merged` consumer repoints the link.
                Ok(briefs) => found.extend(briefs.into_iter().map(|b| CompanyInfo {
                    id: b.id,
                    key: b.redirected_from.unwrap_or(b.key),
                    name: b.name,
                })),
                Err(CrmError::Disabled | CrmError::Forbidden | CrmError::NotFound) => {}
                Err(e) => return Err(failure(&e)),
            }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_records_keep_quotes_commas_and_newlines() {
        let r = records("Key,Name\r\nC-1,\"Acme, \"\"Robotics\"\"\"\nC-2,\"Two\nLines\"\n");
        assert_eq!(r[1], vec!["C-1", "Acme, \"Robotics\""]);
        assert_eq!(r[2], vec!["C-2", "Two\nLines"]);
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn names_compare_without_case_and_punctuation() {
        assert_eq!(normal("  Acme,  Robotics Ltd. "), "acme robotics ltd");
    }
}
