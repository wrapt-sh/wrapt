//! Workspaces (DT6b I3, PA-FR-37 and PA-FR-38): the identity graph's accounts through the analytics
//! account directory, the CRM company chip through `wrapt-crm-api`'s company directory, weekly
//! active users and the account metrics through the C3 query layer, and MRR and plan from
//! Revenue's published views, only for callers holding `dc:revenue`.
//!
//! The list is sorted by weekly active users, then name, in memory over the (at most 1000)
//! accounts of the filter; a cursor is the offset into that order.

use std::collections::HashMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::{ACCOUNTS_MAX, AccountCard, AnalyticsError};
use wrapt_authz::Action;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, FieldError};
use wrapt_crm_api::{CompanyBrief, CrmError, MAX_COMPANY_BRIEFS};
use wrapt_product_api::{
    ListWorkspaces, ProductError, WORKSPACES_MAX, Workspace, WorkspaceColumn, WorkspaceCompany,
    WorkspaceDay, WorkspaceDetail, WorkspaceList, WorkspaceMetricValue, WorkspaceRevenue,
    WorkspaceStage,
};

use crate::WORKSPACES;
use crate::activity::{Count, Span, count_of};
use crate::service::{Service, unavailable};
use crate::settings::{WorkspaceMeasure, WorkspaceSettings};

const DEFAULT_LIMIT: u32 = 50;
const WEEK: Span = Span::Last(7);
const DETAIL_DAYS: u32 = 28;

pub(crate) fn analytics_error(error: AnalyticsError) -> ProductError {
    match error {
        AnalyticsError::Disabled => ProductError::AnalyticsUnavailable,
        AnalyticsError::NotFound => ProductError::NotFound,
        AnalyticsError::Forbidden => ProductError::Forbidden,
        AnalyticsError::Unavailable
        | AnalyticsError::QueryTimeout
        | AnalyticsError::QueryTooLarge
        | AnalyticsError::Busy { .. } => ProductError::Unavailable,
        other => unavailable(other),
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> ProductError {
    ProductError::Validation(vec![FieldError::new(pointer, code, message)])
}

fn offset(cursor: Option<&str>) -> Result<usize, ProductError> {
    match cursor {
        None => Ok(0),
        Some(c) => c
            .strip_prefix("o:")
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| invalid("/cursor", "invalid_cursor", "not a cursor of this list")),
    }
}

fn columns(settings: &WorkspaceSettings) -> Vec<WorkspaceColumn> {
    settings
        .metrics
        .iter()
        .map(|m| WorkspaceColumn {
            key: m.key.clone(),
            label: m.label.clone(),
        })
        .collect()
}

fn company_chip(brief: &CompanyBrief) -> WorkspaceCompany {
    WorkspaceCompany {
        key: brief.key.clone(),
        name: brief.name.clone(),
        stage: brief.stage.as_ref().map(|s| WorkspaceStage {
            key: s.key.clone(),
            label: s.label.clone(),
        }),
    }
}

impl Service {
    fn settings_of(&self) -> WorkspaceSettings {
        self.deps.settings.get(&WORKSPACES)
    }

    /// The company chips of `ids`, by company id; companies the caller cannot read are absent.
    async fn companies(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, CompanyBrief>, ProductError> {
        let mut out = HashMap::new();
        // The CRM plugin is not enabled: no chips, the table still reads (PL7).
        let Some(companies) = self.deps.companies.get() else {
            return Ok(out);
        };
        for chunk in ids.chunks(MAX_COMPANY_BRIEFS) {
            match companies.company_briefs(cx, chunk).await {
                Ok(briefs) => out.extend(briefs.into_iter().map(|b| (b.id, b))),
                // The CRM is off or cannot answer: the chips are absent, the table still reads.
                Err(CrmError::Disabled) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "company chips are unavailable");
                }
            }
        }
        Ok(out)
    }

    async fn revenue_of(
        &self,
        cx: &Ctx,
        cards: &[&AccountCard],
    ) -> Result<HashMap<(String, String), WorkspaceRevenue>, ProductError> {
        let asked: Vec<(String, String)> = cards
            .iter()
            .map(|c| (c.namespace.clone(), c.account_id.clone()))
            .collect();
        let rows = self
            .deps
            .accounts
            .account_revenue(cx, &asked)
            .await
            .map_err(analytics_error)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                (
                    (r.namespace, r.account_id),
                    WorkspaceRevenue {
                        mrr_cents: r.mrr_cents,
                        currency: r.currency,
                        plan: r.plan,
                        status: r.status,
                    },
                )
            })
            .collect())
    }

    /// Fills the rows for `cards` (the page): active users `wau` (already read), account metrics,
    /// company chips and revenue.
    async fn rows(
        &self,
        cx: &Ctx,
        settings: &WorkspaceSettings,
        cards: Vec<(AccountCard, u64)>,
    ) -> Result<Vec<Workspace>, ProductError> {
        let mut namespaces: Vec<&str> = cards.iter().map(|(c, _)| c.namespace.as_str()).collect();
        namespaces.sort_unstable();
        namespaces.dedup();
        // metric key -> (namespace, account) -> value
        let mut values: HashMap<(String, String, String), f64> = HashMap::new();
        for ns in namespaces {
            let keys: Vec<String> = cards
                .iter()
                .filter(|(c, _)| c.namespace == ns)
                .map(|(c, _)| c.account_id.clone())
                .collect();
            for m in &settings.metrics {
                let count = match m.measure {
                    WorkspaceMeasure::Count => Count::Events,
                    WorkspaceMeasure::Unique => Count::Users,
                };
                let found = self
                    .activity
                    .by_account(
                        cx,
                        ns,
                        std::slice::from_ref(&m.event),
                        count,
                        &WEEK,
                        Some(&keys),
                    )
                    .await
                    .map_err(analytics_error)?;
                for (account, v) in found {
                    values.insert((m.key.clone(), ns.to_owned(), account), v);
                }
            }
        }
        let ids: Vec<Uuid> = cards.iter().filter_map(|(c, _)| c.company_id).collect();
        let briefs = self.companies(cx, &ids).await?;
        let revenue = if cx.principal().data_classes.contains(DataClass::Revenue) {
            let refs: Vec<&AccountCard> = cards.iter().map(|(c, _)| c).collect();
            self.revenue_of(cx, &refs).await?
        } else {
            HashMap::new()
        };
        Ok(cards
            .into_iter()
            .map(|(card, wau)| {
                let metrics = settings
                    .metrics
                    .iter()
                    .map(|m| WorkspaceMetricValue {
                        key: m.key.clone(),
                        value: values
                            .get(&(
                                m.key.clone(),
                                card.namespace.clone(),
                                card.account_id.clone(),
                            ))
                            .copied()
                            .unwrap_or(0.0),
                    })
                    .collect();
                Workspace {
                    name: card
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| card.account_id.clone()),
                    company: card
                        .company_id
                        .and_then(|id| briefs.get(&id))
                        .map(company_chip),
                    revenue: revenue
                        .get(&(card.namespace.clone(), card.account_id.clone()))
                        .cloned(),
                    namespace: card.namespace,
                    account_id: card.account_id,
                    created_at: card.created_at,
                    weekly_active_users: wau,
                    metrics,
                }
            })
            .collect())
    }
}

#[async_trait]
impl wrapt_product_api::ProductWorkspaces for Service {
    async fn workspaces(
        &self,
        cx: &Ctx,
        query: ListWorkspaces,
    ) -> Result<WorkspaceList, ProductError> {
        self.gate(cx, Action::Read)?;
        let limit = match query.limit {
            None => DEFAULT_LIMIT,
            Some(n) if (1..=WORKSPACES_MAX).contains(&n) => n,
            Some(_) => {
                return Err(invalid("/limit", "invalid_limit", "the limit is 1 to 200"));
            }
        };
        let start = offset(query.cursor.as_deref())?;
        let settings = self.settings_of();
        let accounts = self
            .deps
            .accounts
            .accounts(
                cx,
                query.namespace.as_deref(),
                query.q.as_deref(),
                ACCOUNTS_MAX,
            )
            .await
            .map_err(analytics_error)?;
        let mut namespaces: Vec<&str> = accounts.iter().map(|a| a.namespace.as_str()).collect();
        namespaces.sort_unstable();
        namespaces.dedup();
        let mut wau: HashMap<(String, String), u64> = HashMap::new();
        for ns in namespaces {
            let found = self
                .activity
                .by_account(cx, ns, &settings.active_events, Count::Users, &WEEK, None)
                .await
                .map_err(analytics_error)?;
            for (account, v) in found {
                wau.insert((ns.to_owned(), account), count_of(v));
            }
        }
        let mut ranked: Vec<(AccountCard, u64)> = accounts
            .into_iter()
            .map(|a| {
                let n = wau
                    .get(&(a.namespace.clone(), a.account_id.clone()))
                    .copied()
                    .unwrap_or(0);
                (a, n)
            })
            .collect();
        ranked.sort_by(|(a, an), (b, bn)| {
            bn.cmp(an).then_with(|| {
                let name = |c: &AccountCard| {
                    c.name
                        .clone()
                        .unwrap_or_else(|| c.account_id.clone())
                        .to_lowercase()
                };
                name(a)
                    .cmp(&name(b))
                    .then_with(|| a.account_id.cmp(&b.account_id))
            })
        });
        let total = ranked.len();
        let page: Vec<(AccountCard, u64)> = ranked
            .into_iter()
            .skip(start)
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .collect();
        let next = (start + page.len() < total).then(|| format!("o:{}", start + page.len()));
        let items = self.rows(cx, &settings, page).await?;
        Ok(WorkspaceList {
            items,
            columns: columns(&settings),
            revenue: cx.principal().data_classes.contains(DataClass::Revenue),
            total: u64::try_from(total).unwrap_or(u64::MAX),
            next_cursor: next,
        })
    }

    async fn workspace(
        &self,
        cx: &Ctx,
        namespace: &str,
        account_id: &str,
    ) -> Result<WorkspaceDetail, ProductError> {
        self.gate(cx, Action::Read)?;
        let settings = self.settings_of();
        let card = self
            .deps
            .accounts
            .account(cx, namespace, account_id)
            .await
            .map_err(analytics_error)?
            .ok_or(ProductError::NotFound)?;
        let keys = [account_id.to_owned()];
        let wau = self
            .activity
            .by_account(
                cx,
                namespace,
                &settings.active_events,
                Count::Users,
                &WEEK,
                Some(&keys),
            )
            .await
            .map_err(analytics_error)?
            .get(account_id)
            .map_or(0, |v| count_of(*v));
        let activity = self
            .activity
            .daily_users(
                cx,
                namespace,
                &settings.active_events,
                account_id,
                DETAIL_DAYS,
            )
            .await
            .map_err(analytics_error)?
            .into_iter()
            .map(|(date, active_users)| WorkspaceDay { date, active_users })
            .collect();
        let workspace = self
            .rows(cx, &settings, vec![(card, wau)])
            .await?
            .pop()
            .ok_or(ProductError::Internal)?;
        Ok(WorkspaceDetail {
            workspace,
            columns: columns(&settings),
            activity,
        })
    }
}
