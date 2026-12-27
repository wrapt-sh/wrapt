//! Reading and acting on signals (CC5 D8, D9, D11): the Signals list and its count, the
//! per-viewer lines on cards and rows, acknowledging, following up, and the Revenue panel.
//!
//! One scope decides what a viewer reads of a signal, the same as the company timeline: the
//! company is readable, the item's visibility entity is readable, and an item of the `revenue`
//! class needs `dc:revenue`. Counts and lines are computed at read time per viewer, never stored
//! (ADR-0081 Decision 6).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Date, Timestamp};
use wrapt_crm_api::{
    Attribution, BillingStatus, COMPANY, CompanyRevenue, CrmError, DEAL, FollowUpSignal,
    RevenueCustomerRow, RevenueLine, RevenueTotal, SetNextAction, Signal, SignalCompany,
    SignalCounts, SignalLine, SignalModule, SignalPage, SignalQuery, SignalRuleKey, SignalSeverity,
    SignalState,
};
use wrapt_db::Tx;
use wrapt_graph::sql::push_readable;
use wrapt_jobs::JobDraft;

use super::{evidence_of, holds_revenue, render_text};
use crate::jobs::SIGNAL_RESOLVE;
use crate::repo::{self, Which};
use crate::service::project::Scope as ProjectScope;
use crate::service::timeline::{cursor_of, page_size, parse_cursor};
use crate::service::{
    Failure, Service, acl_snapshot, agent_create, in_tx, invalid, is_agent, require_row,
    unavailable,
};

/// The columns of a signal row, with its company.
const SELECT: &str = "SELECT ti.id, ti.kind, ti.payload, ti.occurred_at, ti.source_module, \
    ti.signal_rule_key, ti.severity, ti.acknowledged_at, ti.acknowledged_by, \
    c.number AS company_number, c.name AS company_name, \
    (SELECT s.key FROM crm.deal od JOIN crm.stage s ON s.id = od.stage_id \
       WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL \
       ORDER BY od.created_at, od.id LIMIT 1) AS stage \
    FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id";

/// The signals of readable companies.
struct Scope<'a> {
    principal: &'a Principal,
    state: SignalState,
    company: Option<i64>,
    source: Option<SignalModule>,
    owner: Option<Uuid>,
    /// The projects asked for (ADR-0112), applied next to the access predicate.
    projects: ProjectScope,
}

impl Scope<'_> {
    /// `WHERE ...` for the signals the viewer may read (`readable`), or may not (`!readable`).
    fn push(&self, q: &mut QueryBuilder<sqlx::Postgres>, readable: bool) -> Result<(), Failure> {
        q.push(" WHERE ti.signal_rule_key IS NOT NULL AND c.deleted_at IS NULL AND ");
        repo::visible(q, self.principal, "c")?;
        self.projects.push(q, "c.project_id");
        if self.state == SignalState::New {
            q.push(" AND ti.acknowledged_at IS NULL");
        }
        if let Some(number) = self.company {
            q.push(" AND c.number = ").push_bind(number);
        }
        if let Some(owner) = self.owner {
            q.push(" AND c.owner_id = ").push_bind(owner);
        }
        if let Some(source) = self.source {
            q.push(" AND ti.source_module = ")
                .push_bind(source.as_str());
        }
        let revenue = holds_revenue(self.principal);
        if readable {
            q.push(" AND ");
            push_readable(q, self.principal, "ti.visibility_entity_id")?;
            if !revenue {
                q.push(" AND ti.data_class IS NULL");
            }
        } else {
            q.push(" AND (NOT ");
            push_readable(q, self.principal, "ti.visibility_entity_id")?;
            if !revenue {
                q.push(" OR ti.data_class IS NOT NULL");
            }
            q.push(")");
        }
        Ok(())
    }
}

fn signal_of(row: &PgRow) -> Result<Signal, Failure> {
    let kind: String = row.try_get("kind")?;
    let payload: Value = row.try_get("payload")?;
    let rule: String = row.try_get("signal_rule_key")?;
    let severity: String = row.try_get("severity")?;
    let source: String = row.try_get("source_module")?;
    let acknowledged_by: Option<Value> = row.try_get("acknowledged_by")?;
    Ok(Signal {
        id: row.try_get("id")?,
        company: SignalCompany {
            key: format!("{COMPANY}-{}", row.try_get::<i64, _>("company_number")?),
            name: row.try_get("company_name")?,
            stage: row.try_get("stage")?,
        },
        rule: SignalRuleKey::parse(&rule).ok_or_else(|| unavailable("signal rule"))?,
        source: SignalModule::parse(&source).ok_or_else(|| unavailable("signal source"))?,
        severity: SignalSeverity::parse(&severity).ok_or_else(|| unavailable("severity"))?,
        text: render_text(&kind, &payload).unwrap_or_else(|| "New signal".to_owned()),
        occurred_at: row.try_get("occurred_at")?,
        acknowledged_at: row.try_get("acknowledged_at")?,
        acknowledged_by: acknowledged_by
            .map(serde_json::from_value::<Attribution>)
            .transpose()
            .map_err(unavailable)?,
        evidence: evidence_of(&payload),
    })
}

fn company_number(key: &str) -> Result<i64, CrmError> {
    match repo::parse_key(COMPANY, key) {
        Some(Which::Number(n)) => Ok(n),
        _ => Err(invalid(
            "/company",
            "The company must be a key such as C-12.",
        )),
    }
}

/// The owner filter: a user id, or `@me` for the caller.
fn owner_of(cx: &Ctx, owner: Option<&str>) -> Result<Option<Uuid>, CrmError> {
    match owner {
        None => Ok(None),
        Some("@me") => Ok(Some(cx.principal().user_id.as_uuid())),
        Some(id) => Uuid::parse_str(id)
            .map(Some)
            .map_err(|_| invalid("/owner", "The owner must be a user id or @me.")),
    }
}

/// How an article and a noun name a source in a neutral follow-up line.
fn source_phrase(source: &str) -> &'static str {
    match source {
        "web" => "a web",
        "product" => "a product",
        "revenue" => "a revenue",
        _ => "an A/B test",
    }
}

fn source_noun(source: &str) -> &'static str {
    match source {
        "web" => "web",
        "product" => "product",
        "revenue" => "revenue",
        _ => "A/B test",
    }
}

impl Service {
    // ------------------------------------------------------------------------------- the list

    /// Signals across the companies the viewer may read, newest first.
    pub(crate) async fn list_signals(
        &self,
        cx: &Ctx,
        query: SignalQuery,
    ) -> Result<SignalPage, Failure> {
        self.enabled(cx)?;
        let size = page_size(query.limit)?;
        let after = query.cursor.as_deref().map(parse_cursor).transpose()?;
        let scope = Scope {
            principal: cx.principal(),
            state: query.state.unwrap_or(SignalState::New),
            company: query.company.as_deref().map(company_number).transpose()?,
            source: query.source,
            owner: owner_of(cx, query.owner.as_deref())?,
            projects: self.collection(cx).await?,
        };
        let mut tx = self.begin(cx).await?;
        let mut q = QueryBuilder::new(SELECT);
        scope.push(&mut q, true)?;
        if let Some((at, id)) = after {
            q.push(" AND (ti.occurred_at, ti.id) < (")
                .push_bind(at)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
        q.push(" ORDER BY ti.occurred_at DESC, ti.id DESC LIMIT ")
            .push_bind(size + 1);
        let rows = q.build().fetch_all(&mut *tx).await?;
        let more = i64::try_from(rows.len()).map_err(unavailable)? > size;
        let mut items = Vec::new();
        for row in rows
            .iter()
            .take(usize::try_from(size).map_err(unavailable)?)
        {
            items.push(signal_of(row)?);
        }
        let hidden = self.count_signals(&mut tx, &scope, false).await?;
        tx.rollback().await?;
        let next_cursor = if more {
            items.last().map(|s| cursor_of(s.occurred_at, s.id))
        } else {
            None
        };
        Ok(SignalPage {
            items,
            hidden_count: hidden,
            next_cursor,
        })
    }

    async fn count_signals(
        &self,
        tx: &mut Tx,
        scope: &Scope<'_>,
        readable: bool,
    ) -> Result<u64, Failure> {
        let mut q = QueryBuilder::new(
            "SELECT count(*) FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id",
        );
        scope.push(&mut q, readable)?;
        let n: i64 = q.build_query_scalar().fetch_one(&mut **tx).await?;
        u64::try_from(n).map_err(|e| Failure::Error(unavailable(e)))
    }

    /// The badge count of the Signals tab.
    pub(crate) async fn count_signals_in(
        &self,
        cx: &Ctx,
        state: SignalState,
        owner: Option<String>,
    ) -> Result<u64, Failure> {
        self.enabled(cx)?;
        let scope = Scope {
            principal: cx.principal(),
            state,
            company: None,
            source: None,
            owner: owner_of(cx, owner.as_deref())?,
            projects: self.collection(cx).await?,
        };
        let mut tx = self.begin(cx).await?;
        let n = self.count_signals(&mut tx, &scope, true).await?;
        tx.rollback().await?;
        Ok(n)
    }

    // ------------------------------------------------------------- per-viewer lines and counts

    /// The newest unacknowledged signal each of `companies` has for this viewer.
    pub(crate) async fn signal_lines(
        tx: &mut Tx,
        p: &Principal,
        companies: &[Uuid],
    ) -> Result<HashMap<Uuid, SignalLine>, Failure> {
        let mut out = HashMap::new();
        if companies.is_empty() {
            return Ok(out);
        }
        let mut q = QueryBuilder::new(
            "SELECT DISTINCT ON (ti.company_id) ti.company_id, ti.id, ti.kind, ti.payload, \
             ti.source_module FROM crm.timeline_item ti \
             WHERE ti.signal_rule_key IS NOT NULL AND ti.acknowledged_at IS NULL \
             AND ti.company_id = ANY(",
        );
        q.push_bind(companies.to_vec()).push(") AND ");
        push_readable(&mut q, p, "ti.visibility_entity_id")?;
        if !holds_revenue(p) {
            q.push(" AND ti.data_class IS NULL");
        }
        q.push(" ORDER BY ti.company_id, ti.occurred_at DESC, ti.id DESC");
        for row in q.build().fetch_all(&mut **tx).await? {
            let kind: String = row.try_get("kind")?;
            let source: String = row.try_get("source_module")?;
            out.insert(
                row.try_get("company_id")?,
                SignalLine {
                    id: row.try_get("id")?,
                    source: SignalModule::parse(&source)
                        .ok_or_else(|| unavailable("signal source"))?,
                    text: render_text(&kind, &row.try_get("payload")?)
                        .unwrap_or_else(|| "New signal".to_owned()),
                },
            );
        }
        Ok(out)
    }

    /// New and total signals each of `companies` has for this viewer.
    pub(crate) async fn signal_counts(
        tx: &mut Tx,
        p: &Principal,
        companies: &[Uuid],
    ) -> Result<HashMap<Uuid, SignalCounts>, Failure> {
        let mut out = HashMap::new();
        if companies.is_empty() {
            return Ok(out);
        }
        let mut q = QueryBuilder::new(
            "SELECT ti.company_id, count(*) FILTER (WHERE ti.acknowledged_at IS NULL) AS new, \
             count(*) AS total FROM crm.timeline_item ti \
             WHERE ti.signal_rule_key IS NOT NULL AND ti.company_id = ANY(",
        );
        q.push_bind(companies.to_vec()).push(") AND ");
        push_readable(&mut q, p, "ti.visibility_entity_id")?;
        if !holds_revenue(p) {
            q.push(" AND ti.data_class IS NULL");
        }
        q.push(" GROUP BY ti.company_id");
        for row in q.build().fetch_all(&mut **tx).await? {
            let count = |col: &str| -> Result<u32, Failure> {
                Ok(u32::try_from(row.try_get::<i64, _>(col)?).unwrap_or(u32::MAX))
            };
            out.insert(
                row.try_get("company_id")?,
                SignalCounts {
                    new: count("new")?,
                    total: count("total")?,
                },
            );
        }
        Ok(out)
    }

    /// MRR lines of paying companies, for holders of `dc:revenue` only.
    pub(crate) async fn revenue_lines(
        tx: &mut Tx,
        p: &Principal,
        companies: &[Uuid],
    ) -> Result<HashMap<Uuid, RevenueLine>, Failure> {
        let mut out = HashMap::new();
        if companies.is_empty() || !holds_revenue(p) {
            return Ok(out);
        }
        let rows = sqlx::query(
            "SELECT company_id, mrr_cents, mrr_currency, seats FROM crm.company_summary \
             WHERE company_id = ANY($1) AND billing_status = 'paying' \
             AND mrr_cents IS NOT NULL AND mrr_currency IS NOT NULL",
        )
        .bind(companies)
        .fetch_all(&mut **tx)
        .await?;
        for row in &rows {
            out.insert(
                row.try_get("company_id")?,
                RevenueLine {
                    mrr_cents: row.try_get("mrr_cents")?,
                    currency: row.try_get("mrr_currency")?,
                    seats: row
                        .try_get::<Option<i64>, _>("seats")?
                        .and_then(|s| u32::try_from(s).ok()),
                },
            );
        }
        Ok(out)
    }

    // ------------------------------------------------------------------------- acknowledging

    /// Who may act on signals: people with `crm:write`; an agent only with a direct grant, and a
    /// loop run never (this tool has no proposal kind, CC4 D18).
    pub(super) fn signal_writer(&self, cx: &Ctx) -> Result<(), CrmError> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            agent_create(cx)?;
        }
        Ok(())
    }

    /// Reads one signal the viewer may read; `NotFound` otherwise.
    async fn read_signal(
        tx: &mut Tx,
        p: &Principal,
        id: Uuid,
        lock: bool,
    ) -> Result<PgRow, Failure> {
        let mut q = QueryBuilder::new(
            "SELECT ti.id, ti.kind, ti.payload, ti.occurred_at, ti.source_module, \
             ti.signal_rule_key, ti.severity, ti.acknowledged_at, ti.acknowledged_by, \
             ti.data_class, ti.visibility_entity_id, ti.company_id, \
             c.number AS company_number, c.name AS company_name, \
             (SELECT s.key FROM crm.deal od JOIN crm.stage s ON s.id = od.stage_id \
                WHERE od.company_id = c.id AND od.status = 'open' AND od.deleted_at IS NULL \
                ORDER BY od.created_at, od.id LIMIT 1) AS stage \
             FROM crm.timeline_item ti JOIN crm.company c ON c.id = ti.company_id \
             WHERE ti.id = ",
        );
        q.push_bind(id)
            .push(" AND ti.signal_rule_key IS NOT NULL AND c.deleted_at IS NULL AND ");
        repo::visible(&mut q, p, "c")?;
        q.push(" AND ");
        push_readable(&mut q, p, "ti.visibility_entity_id")?;
        if !holds_revenue(p) {
            q.push(" AND ti.data_class IS NULL");
        }
        if lock {
            q.push(" FOR NO KEY UPDATE OF ti");
        }
        q.build()
            .fetch_optional(&mut **tx)
            .await?
            .ok_or_else(|| CrmError::NotFound.into())
    }

    /// Acknowledges a signal once; later calls return the stored acknowledgement.
    pub(crate) async fn acknowledge_signal_in(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Signal, Failure> {
        self.signal_writer(cx)?;
        let (s, caller) = (self.clone(), cx.clone());
        let signal = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move { s.acknowledge_in_tx(tx, &cx, id).await })
        })
        .await?;
        // The cleanup is bookkeeping of a committed acknowledgement, so it is queued as the
        // system: a job stored with an agent's actor is discarded once that grant is revoked and
        // would leave the notice open. Every call queues it (one at a time per signal), so a
        // repeated acknowledgement also repairs a lost enqueue.
        self.enqueue_resolve(id).await?;
        Ok(signal)
    }

    async fn enqueue_resolve(&self, id: Uuid) -> Result<(), Failure> {
        let cx = Ctx::system(SIGNAL_RESOLVE, self.deps.clock.clone());
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| Failure::Error(unavailable("jobs")))?;
        let mut tx = self.begin_write(&cx).await?;
        jobs.enqueue(
            &mut tx,
            JobDraft::new(SIGNAL_RESOLVE, &json!({"signal_id": id}))
                .unique_key(&format!("resolve:{id}")),
        )
        .await
        .map_err(|e| Failure::Error(unavailable(e)))?;
        tx.commit().await?;
        Ok(())
    }

    async fn acknowledge_in_tx(&self, tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<Signal, Failure> {
        let row = Self::read_signal(tx, cx.principal(), id, true).await?;
        if row
            .try_get::<Option<Timestamp>, _>("acknowledged_at")?
            .is_some()
        {
            return signal_of(&row);
        }
        let by = serde_json::to_value(Attribution {
            user_id: cx.actor().user_id(),
            via: cx.actor().clone(),
        })
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE crm.timeline_item SET acknowledged_at = $2, acknowledged_by = $3, \
             updated_at = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .bind(by)
        .execute(&mut **tx)
        .await?;
        let company = repo::read_company(
            tx,
            cx.principal(),
            Which::Id(row.try_get("company_id")?),
            false,
            false,
        )
        .await?;
        self.emit(
            tx,
            "crm.signal.acknowledged",
            &company.key(),
            company.id,
            company.version,
            &wrapt_crm_api::SignalAcknowledgedV1 {
                signal_id: id,
                company: company.key(),
            },
            acl_snapshot(&company.guard())?,
            serde_json::Map::new(),
        )
        .await?;
        let fresh = Self::read_signal(tx, cx.principal(), id, false).await?;
        signal_of(&fresh)
    }

    // -------------------------------------------------------------------------- following up

    /// Sets the next action of the company's open deal, then acknowledges the signal. The task
    /// has CRM visibility, so its description quotes the signal only when the signal is
    /// unclassified and governed by the company itself.
    pub(crate) async fn follow_up_signal_in(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: FollowUpSignal,
    ) -> Result<Signal, Failure> {
        self.signal_writer(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = Self::read_signal(&mut tx, cx.principal(), id, false).await?;
        let company: Uuid = row.try_get("company_id")?;
        let number: i64 = row.try_get("company_number")?;
        let deal: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM crm.deal WHERE company_id = $1 AND status = 'open' \
             AND deleted_at IS NULL ORDER BY created_at, id LIMIT 1",
        )
        .bind(company)
        .fetch_optional(&mut *tx)
        .await?;
        let source: String = row.try_get("source_module")?;
        let class: Option<String> = row.try_get("data_class")?;
        let governed_by_company = row.try_get::<Uuid, _>("visibility_entity_id")? == company;
        let description = if class.is_none() && governed_by_company {
            let kind: String = row.try_get("kind")?;
            let text = render_text(&kind, &row.try_get("payload")?)
                .unwrap_or_else(|| "New signal".to_owned());
            format!(
                "{text}\n\nSource: {}. Company: /r/{COMPANY}-{number}",
                source_noun(&source)
            )
        } else {
            format!(
                "Follow-up on {} signal: /r/{COMPANY}-{number}",
                source_phrase(&source)
            )
        };
        tx.rollback().await?;
        let deal = deal.ok_or(CrmError::NoOpenDeal)?;
        self.set_next_action_in(
            cx,
            &format!("{DEAL}-{deal}"),
            SetNextAction {
                kind: input.kind,
                due: input.due,
                title: None,
                request_id: input.request_id,
                description: Some(description),
            },
        )
        .await?;
        self.acknowledge_signal_in(cx, id).await
    }

    // ----------------------------------------------------------------------- Revenue panel

    /// The Revenue panel of a company (D11).
    pub(crate) async fn company_revenue_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<CompanyRevenue, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let company = repo::read_company(&mut tx, cx.principal(), which, false, false).await?;
        require_row(cx, Action::Read, &company.guard())?;
        let rows = sqlx::query(
            "SELECT source_label, customer_ref, currency, mrr_cents, plan, billing_interval, \
             seats, status, paying_since, as_of FROM crm.revenue_customer WHERE company_id = $1 \
             ORDER BY currency, mrr_cents DESC, customer_ref",
        )
        .bind(company.id)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            tx.rollback().await?;
            return Ok(CompanyRevenue::None);
        }
        if !holds_revenue(cx.principal()) {
            tx.rollback().await?;
            return Ok(CompanyRevenue::Hidden);
        }
        let mut customers = Vec::new();
        let mut newest: Option<Timestamp> = None;
        for row in &rows {
            newest = newest.max(Some(row.try_get::<Timestamp, _>("as_of")?));
            let status: String = row.try_get("status")?;
            customers.push(RevenueCustomerRow {
                source_label: row.try_get("source_label")?,
                customer_ref: row.try_get("customer_ref")?,
                currency: row.try_get("currency")?,
                mrr_cents: row.try_get("mrr_cents")?,
                plan: row.try_get("plan")?,
                billing_interval: row.try_get("billing_interval")?,
                seats: row
                    .try_get::<Option<i64>, _>("seats")?
                    .and_then(|s| u32::try_from(s).ok()),
                status: BillingStatus::parse(&status)
                    .ok_or_else(|| unavailable("billing status"))?,
                paying_since: row.try_get::<Option<Date>, _>("paying_since")?,
            });
        }
        // The figures stop moving while the Revenue plugin is off: say how old they are.
        let stale_since = if self.deps.availability.enabled(wrapt_revenue_api::MODULE) {
            None
        } else {
            newest
        };
        let movements = self
            .read_items(
                &mut tx,
                cx,
                Some(company.id),
                None,
                &crate::service::timeline::KindFilter::of(&["revenue.%"]),
                None,
                5,
            )
            .await?
            .items;
        tx.rollback().await?;
        Ok(CompanyRevenue::Shown {
            totals: totals_of(&customers),
            customers,
            movements,
            stale_since,
        })
    }
}

/// The best billing status first: paying, past due, churned, never paid.
fn rank(status: BillingStatus) -> u8 {
    match status {
        BillingStatus::Paying => 0,
        BillingStatus::PastDue => 1,
        BillingStatus::Churned => 2,
        BillingStatus::NeverPaid => 3,
    }
}

fn is_active(c: &RevenueCustomerRow) -> bool {
    matches!(c.status, BillingStatus::Paying | BillingStatus::PastDue)
}

/// Totals per currency over the paying and past-due customers, in currency order.
fn totals_of(customers: &[RevenueCustomerRow]) -> Vec<RevenueTotal> {
    let mut by_currency: BTreeMap<&str, Vec<&RevenueCustomerRow>> = BTreeMap::new();
    for c in customers {
        by_currency.entry(c.currency.as_str()).or_default().push(c);
    }
    by_currency
        .into_iter()
        .filter_map(|(currency, rows)| {
            let mrr: i64 = rows
                .iter()
                .filter(|c| is_active(c))
                .map(|c| c.mrr_cents)
                .sum();
            let seats: u32 = rows
                .iter()
                .filter(|c| is_active(c))
                .filter_map(|c| c.seats)
                .sum();
            let plans: BTreeSet<String> = rows.iter().filter_map(|c| c.plan.clone()).collect();
            let intervals: BTreeSet<String> = rows
                .iter()
                .filter_map(|c| c.billing_interval.clone())
                .collect();
            Some(RevenueTotal {
                currency: currency.to_owned(),
                mrr_cents: mrr,
                arr_cents: mrr.saturating_mul(12),
                seats,
                plans: plans.into_iter().collect(),
                intervals: intervals.into_iter().collect(),
                status: rows.iter().map(|c| c.status).min_by_key(|s| rank(*s))?,
                paying_since: rows.iter().filter_map(|c| c.paying_since).min(),
            })
        })
        .collect()
}
