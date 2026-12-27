//! The Unmapped queue and manual links (plan DT7c D16, D17, task H3): `RevenueMapping` over the
//! mapping job's store. Every write goes through [`Service::map_customer`] with an [`Edit`], so a
//! manual link follows the same transaction, history, dictionary push and event as an automatic
//! one. Manual wins over every automatic method and is set or removed only by people: agents are
//! refused here (they propose, group J).

use async_trait::async_trait;
use serde::Deserialize;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::{Ctx, FieldError};
use wrapt_revenue_api::{
    AcceptSuggestion, CompanyChip, CustomerLink, LinkCustomer, LinkResult, LinkSuggestion,
    RevenueError, RevenueMapping, UnmappedCustomer, UnmappedList,
};

use crate::access::Need;
use crate::mapping::{Edit, MapSource, Mapped};
use crate::project::{KeyScope, source_id_by_key};
use crate::service::{Service, unavailable};

/// `(account_ref, company_id, company_key, company_name)` of an open suggestion.
type SuggestionRow = (Option<String>, Option<Uuid>, Option<String>, Option<String>);

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

fn invalid(pointer: &str, code: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// `namespace:account_id`, as the product traits and the CRM write it.
pub(crate) fn account_ref_ok(value: &str) -> bool {
    value.split_once(':').is_some_and(|(ns, id)| {
        !ns.is_empty()
            && !id.is_empty()
            && value.len() <= 240
            && !value.chars().any(|c| c.is_whitespace() || c.is_control())
    })
}

#[derive(Deserialize)]
struct Display {
    name: Option<String>,
    email: Option<String>,
}

impl Service {
    /// Methodology inputs and mappings are revenue-admin capabilities (PRD-09 section 11): an org
    /// admin holding `dc:revenue`, and a person (an agent proposes instead).
    pub(crate) fn admin_people_only(&self, cx: &Ctx) -> Result<(), RevenueError> {
        self.check(cx, Need::Admin)?;
        if cx.principal().kind == PrincipalKind::Agent || cx.principal().plugin_id.is_some() {
            return Err(RevenueError::Forbidden);
        }
        Ok(())
    }

    /// The mapping view of the source named `key` in the project `scope` selects.
    pub(crate) async fn source_for(
        &self,
        cx: &Ctx,
        key: &str,
        scope: &KeyScope,
    ) -> Result<MapSource, RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let id = source_id_by_key(&mut tx, key, scope).await;
        let _ = tx.rollback().await;
        self.map_sources(Some(id?))
            .await?
            .into_iter()
            .next()
            .ok_or(RevenueError::NotFound)
    }

    /// The customer's name for a screen: the Stripe name, else the email's domain.
    pub(crate) async fn display_name(&self, warehouse_id: &str, customer: &str) -> Option<String> {
        let ch = self.deps.clickhouse.as_ref()?;
        let database = ch
            .databases()
            .get("revenue_raw")
            .unwrap_or("revenue_raw")
            .to_owned();
        let payload: Option<String> = ch
            .client()
            .with_database(&database)
            .query(
                "SELECT payload FROM stripe_customers WHERE source_id = ? AND id = ?
                 ORDER BY _fetched_at DESC LIMIT 1",
            )
            .bind(warehouse_id)
            .bind(customer)
            .fetch_optional()
            .await
            .ok()?;
        let d: Display = serde_json::from_str(&payload?).ok()?;
        d.name
            .filter(|n| !n.trim().is_empty())
            .or_else(|| d.email.and_then(|e| crate::mapping::host_of(&e)))
    }

    async fn chip(&self, cx: &Ctx, key: &str) -> CompanyChip {
        let name = match self.deps.crm.by_key(cx, key).await {
            Ok(Some(c)) => c.name,
            _ => key.to_owned(),
        };
        CompanyChip {
            key: key.to_owned(),
            name,
        }
    }

    async fn link_of(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
    ) -> Result<LinkResult, RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let row = sqlx::query(
            "SELECT account_ref, account_method, company_key, company_method, valid_from
             FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
        )
        .bind(source.link.id)
        .bind(customer)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        let Some(row) = row else {
            return Ok(LinkResult { link: None });
        };
        let company_key: Option<String> = row.try_get("company_key").map_err(unavailable)?;
        let company = match company_key {
            Some(key) => Some(self.chip(cx, &key).await),
            None => None,
        };
        Ok(LinkResult {
            link: Some(CustomerLink {
                source: source.link.key.clone(),
                customer_id: customer.to_owned(),
                account_ref: row.try_get("account_ref").map_err(unavailable)?,
                account_method: row.try_get("account_method").map_err(unavailable)?,
                company,
                company_method: row.try_get("company_method").map_err(unavailable)?,
                valid_from: row.try_get("valid_from").map_err(unavailable)?,
            }),
        })
    }

    /// Runs `edit` for a customer that exists, then answers with its link.
    async fn edit_link(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
        edit: Edit,
    ) -> Result<LinkResult, RevenueError> {
        if !self.customer_exists(cx, source, customer).await? {
            return Err(RevenueError::NotFound);
        }
        match self.map_customer(cx, source, customer, &edit).await? {
            Mapped::Skipped(_) => Err(RevenueError::NotFound),
            Mapped::Done { .. } => self.link_of(cx, source, customer).await,
        }
    }

    /// Whether Revenue knows the customer: a state row, a link, or a Stripe customer.
    async fn customer_exists(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
    ) -> Result<bool, RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = $2)
                 OR EXISTS (SELECT 1 FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = $2)",
        )
        .bind(source.link.id)
        .bind(customer)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        if known {
            return Ok(true);
        }
        Ok(self
            .stripe_customer_exists(source, customer)
            .await?
            .unwrap_or(false))
    }

    /// The manual link, with the approved proposal's key in the evidence when one asked for it.
    pub(crate) async fn link_with(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
        customer_id: &str,
        input: LinkCustomer,
        proposal: Option<String>,
    ) -> Result<LinkResult, RevenueError> {
        self.admin_people_only(cx)?;
        let scope = self.key_scope(cx, project).await?;
        self.authorize_source_key_in(cx, Action::Write, source, &scope)
            .await?;
        if input.account_ref.is_none() && input.company_key.is_none() {
            return Err(invalid(
                "/",
                "required",
                "Give an account_ref, a company_key or both.",
            ));
        }
        if let Some(account) = &input.account_ref
            && !account_ref_ok(account)
        {
            return Err(invalid(
                "/account_ref",
                "invalid",
                "An account reads namespace:account_id.",
            ));
        }
        let source = self.source_for(cx, source, &scope).await?;
        // A switched-off CRM answers `None` for every key: say so instead of "unknown company".
        if input.company_key.is_some() && !self.deps.crm.available_for(cx).await {
            return Err(RevenueError::CrmUnavailable);
        }
        let company =
            match &input.company_key {
                Some(key) => {
                    Some(self.deps.crm.by_key_strict(cx, key).await?.ok_or_else(|| {
                        invalid("/company_key", "unknown", "No such CRM company.")
                    })?)
                }
                None => None,
            };
        self.edit_link(
            cx,
            &source,
            customer_id,
            Edit {
                account: input.account_ref,
                company,
                created_by: Self::actor(cx),
                via: Some("manual"),
                proposal,
                ..Edit::default()
            },
        )
        .await
    }

    /// The current link of a customer as a reviewer or a revert needs it.
    pub(crate) async fn current_link(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<Option<CustomerLink>, RevenueError> {
        let source = self.source_for(cx, source, &KeyScope::visible(cx)).await?;
        Ok(self.link_of(cx, &source, customer_id).await?.link)
    }

    /// Whether the customer is known for the source (its state, a link or Stripe's records).
    pub(crate) async fn knows_customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<bool, RevenueError> {
        let source = self.source_for(cx, source, &KeyScope::visible(cx)).await?;
        self.customer_exists(cx, &source, customer_id).await
    }

    /// The name to show for a customer: its Stripe name, or the domain of its email.
    pub(crate) async fn customer_label(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Option<String> {
        let found = self
            .source_for(cx, source, &KeyScope::visible(cx))
            .await
            .ok()?;
        self.display_name(&found.link.warehouse_id, customer_id)
            .await
    }

    /// A company as `{key, name}` for a reviewer.
    pub(crate) async fn company_chip(&self, cx: &Ctx, key: &str) -> CompanyChip {
        self.chip(cx, key).await
    }

    /// Undoes the manual link an approved proposal made: the manual parts go, and the manual
    /// parts the link replaced (if it replaced any) come back. `VersionConflict` when somebody
    /// changed the link since.
    pub(crate) async fn revert_proposed_link(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        marker: &str,
    ) -> Result<(), RevenueError> {
        self.admin_people_only(cx)?;
        self.authorize_source_key(cx, Action::Write, source).await?;
        let src = self.source_for(cx, source, &KeyScope::visible(cx)).await?;
        let mut tx = self.begin_w(cx).await?;
        let current: Option<(Option<String>, wrapt_core::Timestamp)> = sqlx::query_as(
            "SELECT evidence->>'proposal', valid_from FROM revenue.customer_link
             WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to IS NULL",
        )
        .bind(src.link.id)
        .bind(customer_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some((Some(by), since)) = current else {
            let _ = tx.rollback().await;
            return Err(RevenueError::VersionConflict);
        };
        if by != marker {
            let _ = tx.rollback().await;
            return Err(RevenueError::VersionConflict);
        }
        let before: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT CASE WHEN account_method = 'manual' THEN account_ref END,
                    CASE WHEN company_method = 'manual' THEN company_key END
             FROM revenue.customer_link
             WHERE source_id = $1 AND stripe_customer_id = $2 AND valid_to = $3
             ORDER BY valid_from DESC LIMIT 1",
        )
        .bind(src.link.id)
        .bind(customer_id)
        .bind(since)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        self.unlink_customer(cx, source, customer_id).await?;
        if let Some((account_ref, company_key)) = before
            && (account_ref.is_some() || company_key.is_some())
        {
            self.link_with(
                cx,
                source,
                None,
                customer_id,
                LinkCustomer {
                    account_ref,
                    company_key,
                },
                None,
            )
            .await?;
        }
        Ok(())
    }

    fn actor(cx: &Ctx) -> Option<Uuid> {
        if wrapt_authz::is_system(cx.principal()) {
            None
        } else {
            Some(cx.principal().user_id.as_uuid())
        }
    }
}

/// The unmapped queue's statement; `$extra` is a further condition (a macro, so the SQL stays a
/// literal).
macro_rules! unmapped_sql {
    ($extra:literal) => {
        concat!(
            "SELECT s.id AS source_id, s.key, s.warehouse_id, cs.stripe_customer_id, cs.mrr_cents, cs.currency,
                    l.account_ref, l.account_method, l.company_key, l.company_method, l.valid_from
             FROM revenue.customer_state cs
             JOIN revenue.source s ON s.id = cs.source_id
             LEFT JOIN revenue.customer_link l
               ON l.source_id = cs.source_id AND l.stripe_customer_id = cs.stripe_customer_id AND l.valid_to IS NULL
             WHERE (l.account_ref IS NULL OR l.company_id IS NULL
                    OR EXISTS (SELECT 1 FROM revenue.link_suggestion q
                               WHERE q.source_id = cs.source_id AND q.stripe_customer_id = cs.stripe_customer_id
                                 AND q.status = 'open'))
               AND NOT EXISTS (SELECT 1 FROM revenue.privacy_tombstone t
                               WHERE t.source_id = cs.source_id AND t.stripe_customer_id = cs.stripe_customer_id) ",
            $extra,
            " ORDER BY cs.mrr_cents DESC, s.key, cs.stripe_customer_id
             LIMIT $1"
        )
    };
}

impl Service {
    /// Sets the manual account and/or company of a customer; `project` names the project of the
    /// source key (the `project` query parameter; see [`KeyScope`] for what none means).
    ///
    /// # Errors
    /// `NotFound` for an unknown or hidden source, `SourceKeyAmbiguous`, `Forbidden`, `Invalid`.
    pub async fn link_customer_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
        customer_id: &str,
        input: LinkCustomer,
    ) -> Result<LinkResult, RevenueError> {
        self.link_with(cx, source, project, customer_id, input, None)
            .await
    }

    /// Removes the manual parts of a customer's link; `project` as for
    /// [`Self::link_customer_in_project`].
    ///
    /// # Errors
    /// As [`Self::link_customer_in_project`].
    pub async fn unlink_customer_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
        customer_id: &str,
    ) -> Result<LinkResult, RevenueError> {
        self.admin_people_only(cx)?;
        let scope = self.key_scope(cx, project).await?;
        self.authorize_source_key_in(cx, Action::Write, source, &scope)
            .await?;
        let source = self.source_for(cx, source, &scope).await?;
        self.edit_link(
            cx,
            &source,
            customer_id,
            Edit {
                clear_manual: true,
                created_by: Self::actor(cx),
                via: Some("manual"),
                ..Edit::default()
            },
        )
        .await
    }

    /// Applies an open suggestion as a manual link; `project` as for
    /// [`Self::link_customer_in_project`].
    ///
    /// # Errors
    /// As [`Self::link_customer_in_project`], and `NotFound` for a suggestion that is not open.
    pub async fn accept_suggestion_in_project(
        &self,
        cx: &Ctx,
        source: &str,
        project: Option<&str>,
        customer_id: &str,
        input: AcceptSuggestion,
    ) -> Result<LinkResult, RevenueError> {
        self.admin_people_only(cx)?;
        let scope = self.key_scope(cx, project).await?;
        self.authorize_source_key_in(cx, Action::Write, source, &scope)
            .await?;
        let source = self.source_for(cx, source, &scope).await?;
        let mut tx = self.begin_w(cx).await?;
        let row: Option<SuggestionRow> = sqlx::query_as(
            "SELECT account_ref, company_id, company_key, company_name FROM revenue.link_suggestion
                 WHERE id = $1 AND source_id = $2 AND stripe_customer_id = $3 AND status = 'open'",
        )
        .bind(input.suggestion_id)
        .bind(source.link.id)
        .bind(customer_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        let (account, company_id, company_key, company_name) = row.ok_or(RevenueError::NotFound)?;
        let company = match (company_id, company_key) {
            (Some(id), Some(key)) => Some(crate::CompanyInfo {
                id,
                name: company_name.unwrap_or_else(|| key.clone()),
                key,
            }),
            _ => None,
        };
        self.edit_link(
            cx,
            &source,
            customer_id,
            Edit {
                account,
                company,
                created_by: Self::actor(cx),
                via: Some("suggestion"),
                suggestion: Some(input.suggestion_id),
                ..Edit::default()
            },
        )
        .await
    }
}

#[async_trait]
impl RevenueMapping for Service {
    async fn unmapped(&self, cx: &Ctx, limit: Option<u32>) -> Result<UnmappedList, RevenueError> {
        // Agents may read the queue (to propose links); they may not change it.
        self.check(cx, Need::Write)?;
        let limit = i64::from(limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT));
        // ADR-0112: only the sources of the projects the caller reaches. Isolation off (or every
        // source visible): the legacy statement.
        let sources = if Self::scoped(cx) {
            let visible = self.visible_sources(cx, None, false).await?;
            visible
                .restricted
                .then(|| visible.list.iter().map(|s| s.id).collect::<Vec<Uuid>>())
        } else {
            None
        };
        let mut tx = self.begin_w(cx).await?;
        let rows = match &sources {
            None => sqlx::query(unmapped_sql!("")).bind(limit),
            Some(ids) => sqlx::query(unmapped_sql!("AND s.id = ANY($2)"))
                .bind(limit)
                .bind(ids),
        }
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut items = Vec::with_capacity(rows.len());
        let mut warehouse_ids = Vec::with_capacity(rows.len());
        for row in rows {
            let source_id: Uuid = row.try_get("source_id").map_err(unavailable)?;
            warehouse_ids.push(
                row.try_get::<String, _>("warehouse_id")
                    .map_err(unavailable)?,
            );
            let source: String = row.try_get("key").map_err(unavailable)?;
            let customer: String = row.try_get("stripe_customer_id").map_err(unavailable)?;
            let suggestions = sqlx::query(
                "SELECT id, account_ref, company_key, company_name, reason, score::float8 AS score
                 FROM revenue.link_suggestion
                 WHERE source_id = $1 AND stripe_customer_id = $2 AND status = 'open'
                 ORDER BY score DESC NULLS LAST, created_at, id",
            )
            .bind(source_id)
            .bind(&customer)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|r| {
                let key: Option<String> = r.try_get("company_key")?;
                let name: Option<String> = r.try_get("company_name")?;
                Ok(LinkSuggestion {
                    id: r.try_get("id")?,
                    account_ref: r.try_get("account_ref")?,
                    company: key.map(|key| CompanyChip {
                        name: name.unwrap_or_else(|| key.clone()),
                        key,
                    }),
                    reason: r.try_get("reason")?,
                    score: r.try_get("score")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(unavailable)?;
            let company_key: Option<String> = row.try_get("company_key").map_err(unavailable)?;
            let account_ref: Option<String> = row.try_get("account_ref").map_err(unavailable)?;
            let link = if account_ref.is_some() || company_key.is_some() {
                Some(CustomerLink {
                    source: source.clone(),
                    customer_id: customer.clone(),
                    account_ref,
                    account_method: row.try_get("account_method").map_err(unavailable)?,
                    company: company_key.map(|key| CompanyChip {
                        name: key.clone(),
                        key,
                    }),
                    company_method: row.try_get("company_method").map_err(unavailable)?,
                    valid_from: row.try_get("valid_from").map_err(unavailable)?,
                })
            } else {
                None
            };
            items.push(UnmappedCustomer {
                name: None,
                source,
                customer_id: customer,
                mrr_cents: row.try_get("mrr_cents").map_err(unavailable)?,
                currency: row.try_get("currency").map_err(unavailable)?,
                link,
                suggestions,
            });
        }
        let _ = tx.rollback().await;
        for (item, warehouse_id) in items.iter_mut().zip(&warehouse_ids) {
            item.name = self.display_name(warehouse_id, &item.customer_id).await;
            if let Some(company) = item.link.as_mut().and_then(|l| l.company.as_mut()) {
                *company = self.chip(cx, &company.key).await;
            }
        }
        Ok(UnmappedList { items })
    }

    async fn link_customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        input: LinkCustomer,
    ) -> Result<LinkResult, RevenueError> {
        self.link_customer_in_project(cx, source, None, customer_id, input)
            .await
    }

    async fn unlink_customer(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
    ) -> Result<LinkResult, RevenueError> {
        self.unlink_customer_in_project(cx, source, None, customer_id)
            .await
    }

    async fn accept_suggestion(
        &self,
        cx: &Ctx,
        source: &str,
        customer_id: &str,
        input: AcceptSuggestion,
    ) -> Result<LinkResult, RevenueError> {
        self.accept_suggestion_in_project(cx, source, None, customer_id, input)
            .await
    }
}
