//! The mapping job `revenue.map_customers` (plan DT7c D16, ADR-0075 sections 1 to 3, task H2).
//!
//! For one Stripe customer of one source the job collects the signals, decides the account and the
//! company link by precedence and writes it through [`replace_link`].
//!
//! **Account** methods, strongest first: `manual` > `product_trait` > `stripe_metadata` >
//! `checkout_reference` (`user_email` is a follow-up). **Company** methods: `manual` >
//! `account_company` > `crm_resolver_domain` (hints in order: a metadata domain, a website, the
//! billing email's domain; only business-domain and exact-email answers apply; nothing creates a
//! CRM company).
//!
//! **Creation source.** While an administrator has "Paying Stripe customers" on (ADR-0126
//! section 6), a customer who started to pay after the switch and whose business domain no company
//! holds becomes an organization, and the customer is linked to it as to any other. The link of
//! an organization made that way stays when the source is switched off.
//!
//! **Precedence.** The highest method present wins; a lower method never overwrites it. The
//! automatic part of a link is derived again on every run from the signals that exist now (a
//! trait that went away lets the next method take over); the manual part changes only when a
//! person says so. When a lower automatic method disagrees with the winner, the winner stays and
//! the disagreement opens an item in the Unmapped queue (`link_suggestion`) instead.
//!
//! The job is idempotent: a run that finds nothing new writes nothing.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use clickhouse::Row;
use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::MatchRule;
use wrapt_db::Tx;
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::directory::{AccountCompany, CompanyInfo, PayingCustomer, applies_automatically};
use crate::links::{
    AccountMethod, AccountSide, CompanyMethod, CompanySide, LinkSides, LinkSource, Provenance,
    current_link, lock_customer, replace_link,
};
use crate::service::{Service, unavailable};

/// The job kind.
pub const MAP_CUSTOMERS: &str = "revenue.map_customers";

/// The arguments of `revenue.map_customers`: absent fields mean "all".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MapArgs {
    /// One source, else every source.
    #[serde(default)]
    pub source_id: Option<Uuid>,
    /// One Stripe customer, else every customer of the source.
    #[serde(default)]
    pub customer: Option<String>,
}

/// The nightly run: every customer of every source.
#[must_use]
pub fn map_customers_schedule() -> StaticSchedule {
    StaticSchedule {
        name: MAP_CUSTOMERS,
        cron: "47 2 * * *",
        timezone: "UTC",
        kind: MAP_CUSTOMERS,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// How long a mapping run waits while the CRM is not enabled.
const CRM_RECHECK: Duration = Duration::from_secs(300);

/// The job spec and handler of `revenue.map_customers`.
#[must_use]
pub fn map_customers_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: MAP_CUSTOMERS,
            queue: "sync",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(MapJob {
            service: crate::service(deps),
        }),
    )
}

struct MapJob {
    service: Service,
}

impl JobHandler for MapJob {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: MapArgs = job.args()?;
            let cx = Ctx::system("revenue.map_customers", self.service.deps.clock.clone());
            if !self.service.enabled(&cx) {
                return Ok(());
            }
            // Mapping needs the CRM (the manifest says `optional`): without it the run waits, it
            // does not mark customers unmapped or fail (PL7 Revenue).
            if !self.service.deps.crm.available_for(&cx).await {
                tracing::info!("revenue.map_customers waits: the CRM is not enabled");
                return Err(JobError::Snooze(CRM_RECHECK));
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_map(&cx, &args) => result
                    .map_err(|e| JobError::retryable(format!("mapping failed ({})", e.reason()))),
            }
        })
    }
}

/// Enqueues a mapping run in the caller's transaction. Runs with the same scope coalesce.
///
/// # Errors
/// [`RevenueError::Unavailable`] when the jobs registry is not bound or the database fails.
pub async fn enqueue_map(
    deps: &RevenueDeps,
    tx: &mut Tx,
    args: &MapArgs,
) -> Result<(), RevenueError> {
    let jobs = deps.jobs.get().ok_or_else(|| {
        tracing::error!("revenue mapping: the jobs registry is not bound yet");
        RevenueError::Unavailable
    })?;
    let key = format!(
        "map:{}:{}",
        args.source_id
            .map_or_else(|| "*".to_owned(), |s| s.to_string()),
        args.customer.as_deref().unwrap_or("*")
    );
    jobs.enqueue(tx, JobDraft::new(MAP_CUSTOMERS, args).unique_key(&key))
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// A source as the mapping needs it.
#[derive(Debug, Clone)]
pub(crate) struct MapSource {
    pub(crate) link: LinkSource,
    workspace_key: Option<String>,
    project: Option<Uuid>,
}

/// `(id, key, warehouse id, workspace metadata key, project)` of a source.
type SourceRow = (Uuid, String, String, Option<String>, Option<Uuid>);

/// What a customer without a company offers to the creation source: a business domain no company
/// holds and the name Stripe has.
#[derive(Debug, Clone)]
struct Newcomer {
    domain: String,
    name: Option<String>,
}

/// What a person (or the merge) imposes on a run: a manual account and/or company, or the removal
/// of the manual parts.
#[derive(Debug, Clone, Default)]
pub(crate) struct Edit {
    pub(crate) account: Option<String>,
    pub(crate) company: Option<CompanyInfo>,
    pub(crate) clear_manual: bool,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) via: Option<&'static str>,
    pub(crate) suggestion: Option<Uuid>,
    /// The key of the approved proposal this edit carries out (`PC-n`), kept in the evidence.
    pub(crate) proposal: Option<String>,
}

/// What a run did for a customer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Mapped {
    /// Left alone: the customer is tombstoned, deleted or unknown.
    Skipped(&'static str),
    /// Mapped; `changed` tells whether a new link row was written.
    Done { changed: bool, link: LinkSides },
}

/// What Stripe's data says about a customer.
#[derive(Debug, Clone, Default)]
pub(crate) struct StripeSignals {
    exists: bool,
    deleted: bool,
    pub(crate) name: Option<String>,
    metadata_account: Option<String>,
    checkout_account: Option<String>,
    domains: Vec<String>,
}

#[derive(Row, Deserialize)]
struct PayloadRow {
    payload: String,
    deleted: u8,
}

#[derive(Row, Deserialize)]
struct CustomerPayload {
    id: String,
    payload: String,
    deleted: u8,
}

#[derive(Row, Deserialize)]
struct RefRow {
    client_reference_id: String,
    created: u32,
}

#[derive(Row, Deserialize)]
struct IdRow {
    id: String,
}

pub(crate) fn raw_client(deps: &RevenueDeps) -> Option<clickhouse::Client> {
    let ch = deps.clickhouse.as_ref()?;
    let database = ch
        .databases()
        .get("revenue_raw")
        .unwrap_or("revenue_raw")
        .to_owned();
    Some(ch.client().with_database(&database))
}

/// `namespace:account_id` from a metadata or checkout value: a value with a colon is taken as it
/// is, a bare id gets the source's key as its namespace (ADR-0062: `quince:ws_42`).
pub(crate) fn normalise_account(source_key: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 240
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    match value.split_once(':') {
        Some((ns, id)) if !ns.is_empty() && !id.is_empty() => Some(value.to_owned()),
        Some(_) => None,
        None => Some(format!("{source_key}:{value}")),
    }
}

/// The registrable-looking host of a domain, URL or email: lowercase, without scheme, path,
/// credentials and a leading `www.`.
pub(crate) fn host_of(value: &str) -> Option<String> {
    let mut v = value.trim().to_ascii_lowercase();
    if let Some((_, rest)) = v.split_once("://") {
        v = rest.to_owned();
    }
    if let Some((_, domain)) = v.rsplit_once('@') {
        v = domain.to_owned();
    }
    let v = v.split(['/', '?', '#']).next().unwrap_or_default();
    let v = v.split(':').next().unwrap_or_default();
    let v = v.strip_prefix("www.").unwrap_or(v).trim_matches('.');
    (v.contains('.') && !v.chars().any(char::is_whitespace)).then(|| v.to_owned())
}

/// The name of a customer and its domain hints, in order: a metadata domain, a website, the
/// billing email's domain.
fn billing_details(payload: &Value) -> (Option<String>, Vec<String>) {
    let text = |field: &str| payload.get(field).and_then(Value::as_str);
    let name = text("name")
        .filter(|n| !n.trim().is_empty())
        .map(str::to_owned);
    let mut domains: Vec<String> = ["domain", "company_domain", "website"]
        .into_iter()
        .filter_map(|hint| metadata_str(payload, hint))
        .chain(text("email"))
        .filter_map(host_of)
        .collect();
    let mut seen = BTreeSet::new();
    domains.retain(|d| seen.insert(d.clone()));
    (name, domains)
}

fn metadata_str<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get("metadata")?.get(key)?.as_str()
}

impl Service {
    /// The signals of a customer from the raw tables; `None` without ClickHouse.
    async fn stripe_signals(
        &self,
        source: &MapSource,
        customer: &str,
    ) -> Result<Option<StripeSignals>, RevenueError> {
        let Some(client) = raw_client(&self.deps) else {
            return Ok(None);
        };
        // The account namespace is the source's public key (the Analytics namespace, ADR-0075, not
        // storage identity); the raw rows are the warehouse identity's.
        let key = &source.link.key;
        let wh = &source.link.warehouse_id;
        let latest: Option<PayloadRow> = client
            .query(
                "SELECT payload, deleted FROM stripe_customers
                 WHERE source_id = ? AND id = ? ORDER BY _fetched_at DESC LIMIT 1",
            )
            .bind(wh)
            .bind(customer)
            .fetch_optional()
            .await
            .map_err(unavailable)?;
        let Some(latest) = latest else {
            return Ok(Some(StripeSignals::default()));
        };
        let payload: Value = serde_json::from_str(&latest.payload).unwrap_or(Value::Null);
        let (name, domains) = billing_details(&payload);
        let mut signals = StripeSignals {
            exists: true,
            deleted: latest.deleted == 1,
            name,
            domains,
            ..StripeSignals::default()
        };
        if let Some(workspace_key) = &source.workspace_key {
            signals.metadata_account =
                metadata_str(&payload, workspace_key).and_then(|v| normalise_account(key, v));
            if signals.metadata_account.is_none() {
                let subscriptions: Vec<String> = client
                    .query(
                        "SELECT payload FROM stripe_subscriptions
                         WHERE source_id = ? AND customer_id = ? AND deleted = 0
                         ORDER BY _fetched_at DESC LIMIT 1 BY id LIMIT 50",
                    )
                    .bind(wh)
                    .bind(customer)
                    .fetch_all()
                    .await
                    .map_err(unavailable)?;
                signals.metadata_account = subscriptions.iter().find_map(|p| {
                    let p: Value = serde_json::from_str(p).ok()?;
                    metadata_str(&p, workspace_key).and_then(|v| normalise_account(key, v))
                });
            }
        }
        let mut refs: Vec<RefRow> = client
            .query(
                "SELECT client_reference_id, toUInt32(created_ts) AS created FROM stripe_checkout_sessions
                 WHERE source_id = ? AND customer_id = ? AND status = 'complete' AND client_reference_id != '' AND deleted = 0
                 ORDER BY _fetched_at DESC LIMIT 1 BY id LIMIT 50",
            )
            .bind(wh)
            .bind(customer)
            .fetch_all()
            .await
            .map_err(unavailable)?;
        refs.sort_by_key(|r| std::cmp::Reverse(r.created));
        signals.checkout_account = refs
            .iter()
            .find_map(|r| normalise_account(key, &r.client_reference_id));
        Ok(Some(signals))
    }

    /// Whether Stripe has a (not deleted) customer; `None` without ClickHouse.
    pub(crate) async fn stripe_customer_exists(
        &self,
        source: &MapSource,
        customer: &str,
    ) -> Result<Option<bool>, RevenueError> {
        let Some(client) = raw_client(&self.deps) else {
            return Ok(None);
        };
        let latest: Option<PayloadRow> = client
            .query(
                "SELECT payload, deleted FROM stripe_customers
                 WHERE source_id = ? AND id = ? ORDER BY _fetched_at DESC LIMIT 1",
            )
            .bind(&source.link.warehouse_id)
            .bind(customer)
            .fetch_optional()
            .await
            .map_err(unavailable)?;
        Ok(Some(latest.is_some_and(|l| l.deleted == 0)))
    }

    /// The customers a full run covers: those Stripe knows (when ClickHouse is configured), those
    /// with a current link and those a product account names.
    async fn customers_of(&self, source: &MapSource) -> Result<Vec<String>, RevenueError> {
        let mut all = BTreeSet::new();
        if let Some(client) = raw_client(&self.deps) {
            let rows: Vec<IdRow> = client
                .query(
                    "SELECT DISTINCT id FROM stripe_customers WHERE source_id = ? AND deleted = 0",
                )
                .bind(&source.link.warehouse_id)
                .fetch_all()
                .await
                .map_err(unavailable)?;
            all.extend(rows.into_iter().map(|r| r.id));
        }
        let cx = Ctx::system("revenue.map_customers", self.deps.clock.clone());
        let mut tx = self.begin_w(&cx).await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT stripe_customer_id FROM revenue.customer_link WHERE source_id = $1 AND valid_to IS NULL
             UNION
             SELECT stripe_customer_id FROM revenue.account_trait
               WHERE stripe_customer_id IS NOT NULL AND (billing_source IS NULL OR billing_source = $2)",
        )
        .bind(source.link.id)
        .bind(&source.link.key)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        all.extend(rows);
        Ok(all.into_iter().collect())
    }

    pub(crate) async fn map_sources(
        &self,
        only: Option<Uuid>,
    ) -> Result<Vec<MapSource>, RevenueError> {
        let cx = Ctx::system("revenue.map_customers", self.deps.clock.clone());
        let mut tx = self.begin_w(&cx).await?;
        let rows: Vec<SourceRow> = sqlx::query_as(
            "SELECT id, key, warehouse_id, workspace_metadata_key, project_id FROM revenue.source
             WHERE ($1::uuid IS NULL OR id = $1) ORDER BY key",
        )
        .bind(only)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        Ok(rows
            .into_iter()
            .map(
                |(id, key, warehouse_id, workspace_key, project)| MapSource {
                    link: LinkSource {
                        id,
                        key,
                        warehouse_id,
                    },
                    workspace_key,
                    project,
                },
            )
            .collect())
    }

    /// One run of the job.
    pub(crate) async fn run_map(&self, cx: &Ctx, args: &MapArgs) -> Result<(), RevenueError> {
        for source in self.map_sources(args.source_id).await? {
            let customers = match &args.customer {
                Some(c) => vec![c.clone()],
                None => self.customers_of(&source).await?,
            };
            for customer in customers {
                self.map_customer(cx, &source, &customer, &Edit::default())
                    .await?;
            }
        }
        Ok(())
    }

    /// Maps one customer (see the module docs); `edit` carries what a person imposes.
    pub(crate) async fn map_customer(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
        edit: &Edit,
    ) -> Result<Mapped, RevenueError> {
        let (mapped, newcomer) = self.map_once(cx, source, customer, edit).await?;
        // Only the platform's own runs create: a person who changes a link gets the link.
        let Some(newcomer) = newcomer.filter(|_| cx.principal().is_system()) else {
            return Ok(mapped);
        };
        if !self.create_paying(cx, source, customer, &newcomer).await? {
            return Ok(mapped);
        }
        let (again, _) = self
            .map_once(cx, source, customer, &Edit::default())
            .await?;
        Ok(match (mapped, again) {
            (
                Mapped::Done {
                    changed: before, ..
                },
                Mapped::Done { changed, link },
            ) => Mapped::Done {
                changed: before || changed,
                link,
            },
            (_, again) => again,
        })
    }

    /// Asks for the organization of a customer that pays; answers whether it is there now. The
    /// erasure of the customer waits for it, and an erased customer creates nothing.
    async fn create_paying(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
        newcomer: &Newcomer,
    ) -> Result<bool, RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let made = match paying_since(&mut tx, source.link.id, customer).await? {
            Some(since) => {
                let customer = PayingCustomer {
                    project: source.project,
                    domain: newcomer.domain.clone(),
                    name: newcomer.name.clone(),
                };
                self.deps.crm.create_paying(cx, &customer, since).await?
            }
            None => false,
        };
        let _ = tx.rollback().await;
        Ok(made)
    }

    /// The customers that pay, have no company and a business domain no company holds: `limit`
    /// of them looked at per page, after `after`.
    async fn earlier_page(
        &self,
        cx: &Ctx,
        after: Option<(Uuid, String)>,
        limit: u32,
    ) -> Result<EarlierPaying, RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT s.source_id, s.stripe_customer_id FROM revenue.customer_state s \
             WHERE {PAYS} \
               AND ($1::uuid IS NULL OR (s.source_id, s.stripe_customer_id) > ($1, $2)) \
               AND NOT EXISTS (SELECT 1 FROM revenue.customer_link l \
                   WHERE l.source_id = s.source_id AND l.stripe_customer_id = s.stripe_customer_id \
                     AND l.valid_to IS NULL AND l.company_id IS NOT NULL) \
             ORDER BY s.source_id, s.stripe_customer_id LIMIT $3"
        )))
        .bind(after.as_ref().map(|a| a.0))
        .bind(after.as_ref().map(|a| a.1.as_str()))
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let _ = tx.rollback().await;
        let mut page = EarlierPaying {
            next: rows
                .last()
                .filter(|_| u32::try_from(rows.len()).is_ok_and(|n| n == limit))
                .map(|(source, customer)| format!("{source}:{customer}")),
            ..EarlierPaying::default()
        };
        for of_source in rows.chunk_by(|a, b| a.0 == b.0) {
            let id = of_source[0].0;
            for source in self.map_sources(Some(id)).await? {
                let customers: Vec<&str> = of_source.iter().map(|r| r.1.as_str()).collect();
                let mut stripe = self.stripe_payloads(&source, &customers).await?;
                for customer in customers {
                    let Some(payload) = stripe.remove(customer) else {
                        continue;
                    };
                    let (name, domains) = billing_details(&payload);
                    if let (None, Some(domain)) = self.company_of(cx, &domains).await? {
                        page.customers.push((
                            format!("{id}:{customer}"),
                            PayingCustomer {
                                project: source.project,
                                domain,
                                name,
                            },
                        ));
                    }
                }
            }
        }
        Ok(page)
    }

    /// What Stripe has of `customers`, without those it deleted.
    async fn stripe_payloads(
        &self,
        source: &MapSource,
        customers: &[&str],
    ) -> Result<HashMap<String, Value>, RevenueError> {
        let client = raw_client(&self.deps).ok_or(RevenueError::Unavailable)?;
        let rows: Vec<CustomerPayload> = client
            .query(
                "SELECT id, payload, deleted FROM stripe_customers
                 WHERE source_id = ? AND id IN ? ORDER BY _fetched_at DESC LIMIT 1 BY id",
            )
            .bind(&source.link.warehouse_id)
            .bind(customers)
            .fetch_all()
            .await
            .map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .filter(|r| r.deleted == 0)
            .map(|r| {
                (
                    r.id,
                    serde_json::from_str(&r.payload).unwrap_or(Value::Null),
                )
            })
            .collect())
    }

    /// The company the domains name, in order, or else the first business domain no company
    /// holds: none when one of them is the workspace's own or a service's.
    async fn company_of(
        &self,
        cx: &Ctx,
        domains: &[String],
    ) -> Result<(Option<CompanyInfo>, Option<String>), RevenueError> {
        let (mut unknown, mut ours) = (None, false);
        for hint in domains {
            let answer = self.deps.crm.resolve(cx, hint).await?;
            match answer.rule {
                MatchRule::UnknownBusinessDomain => {
                    unknown.get_or_insert_with(|| hint.clone());
                }
                MatchRule::Internal | MatchRule::Ignored => ours = true,
                _ => {}
            }
            if !applies_automatically(answer.rule) {
                continue;
            }
            if let Some(found) = answer.company
                && let Some(info) = self.deps.crm.by_key(cx, &found.key).await?
            {
                return Ok((Some(info), None));
            }
        }
        Ok((None, unknown.filter(|_| !ours)))
    }

    async fn map_once(
        &self,
        cx: &Ctx,
        source: &MapSource,
        customer: &str,
        edit: &Edit,
    ) -> Result<(Mapped, Option<Newcomer>), RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        let tombstoned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.privacy_tombstone WHERE source_id = $1 AND stripe_customer_id = $2)",
        )
        .bind(source.link.id)
        .bind(customer)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let traits: Vec<(String, String)> = sqlx::query_as(
            "SELECT namespace, account_id FROM revenue.account_trait
             WHERE stripe_customer_id = $1 AND (billing_source IS NULL OR billing_source = $2)
             ORDER BY namespace, account_id",
        )
        .bind(customer)
        .bind(&source.link.key)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let has_link = current_link(&mut tx, source.link.id, customer, false)
            .await?
            .is_some();
        let _ = tx.rollback().await;
        if tombstoned {
            return Ok((Mapped::Skipped("tombstoned"), None));
        }
        let signals = self.stripe_signals(source, customer).await?;
        if let Some(s) = &signals {
            if s.deleted {
                return Ok((Mapped::Skipped("deleted"), None));
            }
            if !s.exists && !has_link && traits.is_empty() {
                return Ok((Mapped::Skipped("unknown"), None));
            }
        }
        let signals_known = signals.is_some();
        let signals = signals.unwrap_or_default();

        let mut candidates: Vec<(AccountMethod, String)> = traits
            .into_iter()
            .map(|(ns, id)| (AccountMethod::ProductTrait, format!("{ns}:{id}")))
            .collect();
        if let Some(a) = &signals.metadata_account {
            candidates.push((AccountMethod::StripeMetadata, a.clone()));
        }
        if let Some(a) = &signals.checkout_account {
            candidates.push((AccountMethod::CheckoutReference, a.clone()));
        }

        // The CRM is asked outside the transaction.
        let (resolved, unknown) = if edit.company.is_none() {
            self.company_of(cx, &signals.domains).await?
        } else {
            (None, None)
        };
        // An organization only the creation source made is unknown to every rule but this one.
        let made = match &unknown {
            Some(domain) => {
                self.deps
                    .crm
                    .made_from_paying(cx, source.project, domain)
                    .await?
            }
            None => None,
        };
        let name_matches = match (&resolved, &signals.name) {
            (None, Some(name)) => self.deps.crm.search(cx, name).await?,
            _ => Vec::new(),
        };

        let mut tx = self.begin_w(cx).await?;
        lock_customer(&mut tx, source.link.id, customer).await?;
        // Erasure holds this lock exclusively until it commits; once it is ours, a committed
        // tombstone is visible. Nothing is written for an erased customer.
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
            .bind(crate::archive::lock_name(source.link.id, customer))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let erased: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.privacy_tombstone WHERE source_id = $1 AND stripe_customer_id = $2)",
        )
        .bind(source.link.id)
        .bind(customer)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if erased {
            let _ = tx.rollback().await;
            return Ok((Mapped::Skipped("tombstoned"), None));
        }
        let cur = current_link(&mut tx, source.link.id, customer, true)
            .await?
            .map(|c| c.sides())
            .unwrap_or_default();
        // Without Stripe data (no ClickHouse) the Stripe-derived account stays as it is.
        if !signals_known
            && let Some(a) = &cur.account
            && matches!(
                a.method,
                AccountMethod::StripeMetadata | AccountMethod::CheckoutReference
            )
        {
            candidates.push((a.method, a.account_ref.clone()));
        }
        let (account, account_conflicts) = decide_account(&cur.account, edit, &candidates);
        let account_company: Option<CompanyInfo> = match &account {
            Some(a) => match self.deps.crm.account_company(cx, &a.account_ref).await? {
                AccountCompany::Linked(found) => found.map(|c| CompanyInfo {
                    name: c.key.clone(),
                    ..c
                }),
                AccountCompany::Projection => sqlx::query_as::<_, (Uuid, String)>(
                    "SELECT company_id, company_key FROM revenue.account_company WHERE account_ref = $1",
                )
                .bind(&a.account_ref)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?
                .map(|(id, key)| CompanyInfo {
                    id,
                    name: key.clone(),
                    key,
                }),
            },
            None => None,
        };
        let (company, company_conflict) =
            decide_company(&cur.company, edit, account_company, resolved);
        let company = company.or_else(|| {
            made.map(|c| CompanySide {
                id: c.id,
                key: c.key,
                method: CompanyMethod::CrmResolverDomain,
                confidence: 1.0,
            })
        });
        let sides = LinkSides { account, company };

        let provenance = Provenance {
            created_by: edit.created_by,
            via: edit.via.unwrap_or("system"),
            evidence: evidence(&sides, edit),
        };
        let changed = replace_link(
            &self.deps,
            &mut tx,
            &source.link,
            customer,
            &sides,
            &provenance,
        )
        .await?
        .is_some();

        for (method, account_ref) in account_conflicts {
            insert_suggestion(
                &mut tx,
                source.link.id,
                customer,
                Target::Account(&account_ref),
                &format!("conflict: {} says {account_ref}", method.as_str()),
                Some(1.0),
            )
            .await?;
        }
        if let Some(other) = company_conflict {
            insert_suggestion(
                &mut tx,
                source.link.id,
                customer,
                Target::Company(&other),
                "conflict: the domain resolver names another company",
                Some(1.0),
            )
            .await?;
        }
        if sides.company.is_none() {
            for found in &name_matches {
                insert_suggestion(
                    &mut tx,
                    source.link.id,
                    customer,
                    Target::Company(found),
                    "name_match",
                    Some(0.5),
                )
                .await?;
            }
        }
        // What the link now says is no longer a question.
        sqlx::query(
            "UPDATE revenue.link_suggestion SET status = 'accepted', resolved_at = $3
             WHERE source_id = $1 AND stripe_customer_id = $2 AND status = 'open'
               AND ((company_id IS NOT NULL AND company_id IS NOT DISTINCT FROM $4)
                 OR (account_ref IS NOT NULL AND account_ref IS NOT DISTINCT FROM $5))",
        )
        .bind(source.link.id)
        .bind(customer)
        .bind(self.deps.clock.now())
        .bind(sides.company.as_ref().map(|c| c.id))
        .bind(sides.account.as_ref().map(|a| a.account_ref.clone()))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(id) = edit.suggestion {
            sqlx::query(
                "UPDATE revenue.link_suggestion SET status = 'accepted', resolved_at = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(self.deps.clock.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        let newcomer = unknown
            .filter(|_| sides.company.is_none())
            .map(|domain| Newcomer {
                domain,
                name: signals.name,
            });
        Ok((
            Mapped::Done {
                changed,
                link: sides,
            },
            newcomer,
        ))
    }
}

/// The condition of a paid subscription on `revenue.customer_state s`: one that is behind with
/// its payments, was never paid or has ended creates nothing, and neither does an erased customer,
/// nor one with an open question whether a company of the same name is the customer's.
const PAYS: &str = "s.status = 'paying' AND s.mrr_cents > 0 AND s.paying_since IS NOT NULL \
     AND NOT EXISTS (SELECT 1 FROM revenue.link_suggestion q \
         WHERE q.source_id = s.source_id AND q.stripe_customer_id = s.stripe_customer_id \
           AND q.status = 'open' AND q.company_id IS NOT NULL) \
     AND NOT EXISTS (SELECT 1 FROM revenue.privacy_tombstone t \
         WHERE t.source_id = s.source_id AND t.stripe_customer_id = s.stripe_customer_id)";

/// A page of [`earlier_paying_customers`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EarlierPaying {
    /// The customers and their places in the list, which hold ids only.
    pub customers: Vec<(String, PayingCustomer)>,
    /// Where the next page starts; `None` at the end. A page can be empty and not the last.
    pub next: Option<String>,
}

/// The customers that pay now, have no company and have a business domain no company holds, after
/// the place `after`: `limit` of them looked at per page.
///
/// # Errors
/// [`RevenueError::Unavailable`] while Revenue is off, without the warehouse, or on a store
/// failure.
pub async fn earlier_paying_customers(
    deps: &RevenueDeps,
    cx: &Ctx,
    after: Option<&str>,
    limit: u32,
) -> Result<EarlierPaying, RevenueError> {
    let service = crate::service(deps.clone());
    if !service.enabled(cx) {
        return Err(RevenueError::Unavailable);
    }
    let after = after.map(customer_at).transpose()?;
    service.earlier_page(cx, after, limit).await
}

/// Whether the customer at `place` of [`earlier_paying_customers`] still pays and is not erased.
/// `tx` is a transaction in Revenue's schema; an erasure of the customer waits until it ends.
///
/// # Errors
/// [`RevenueError::Unavailable`] for a place of another list or on a store failure.
pub async fn is_earlier_paying_customer(tx: &mut Tx, place: &str) -> Result<bool, RevenueError> {
    let (source, customer) = customer_at(place)?;
    Ok(paying_since(tx, source, &customer).await?.is_some())
}

/// The source and the customer of a place in the list.
fn customer_at(place: &str) -> Result<(Uuid, String), RevenueError> {
    place
        .split_once(':')
        .and_then(|(source, customer)| Some((source.parse().ok()?, customer.to_owned())))
        .ok_or(RevenueError::Unavailable)
}

/// Since when `customer` has paid, if it does and is not erased. Takes the customer's lock shared,
/// so an erasure waits until `tx` ends.
async fn paying_since(
    tx: &mut Tx,
    source: Uuid,
    customer: &str,
) -> Result<Option<Timestamp>, RevenueError> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(crate::archive::lock_name(source, customer))
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT s.paying_since FROM revenue.customer_state s \
         WHERE s.source_id = $1 AND s.stripe_customer_id = $2 AND {PAYS}"
    )))
    .bind(source)
    .bind(customer)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)
}

fn evidence(sides: &LinkSides, edit: &Edit) -> Value {
    json!({
        "account": sides.account.as_ref().map(|a| json!({"ref": a.account_ref, "method": a.method.as_str()})),
        "company": sides.company.as_ref().map(|c| json!({"key": c.key, "method": c.method.as_str()})),
        "manual_edit": edit.account.is_some() || edit.company.is_some(),
        "proposal": edit.proposal,
    })
}

enum Target<'a> {
    Account(&'a str),
    Company(&'a CompanyInfo),
}

async fn insert_suggestion(
    tx: &mut Tx,
    source_id: Uuid,
    customer: &str,
    target: Target<'_>,
    reason: &str,
    score: Option<f64>,
) -> Result<(), RevenueError> {
    match target {
        Target::Account(account) => {
            sqlx::query(
                "INSERT INTO revenue.link_suggestion (id, source_id, stripe_customer_id, account_ref, reason, score)
                 VALUES ($1, $2, $3, $4, $5, $6::float8::numeric)
                 ON CONFLICT (source_id, stripe_customer_id, account_ref) WHERE account_ref IS NOT NULL DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(source_id)
            .bind(customer)
            .bind(account)
            .bind(reason)
            .bind(score)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        Target::Company(company) => {
            sqlx::query(
                "INSERT INTO revenue.link_suggestion (id, source_id, stripe_customer_id, company_id, company_key, company_name, reason, score)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8::float8::numeric)
                 ON CONFLICT (source_id, stripe_customer_id, company_id) WHERE company_id IS NOT NULL DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(source_id)
            .bind(customer)
            .bind(company.id)
            .bind(&company.key)
            .bind(&company.name)
            .bind(reason)
            .bind(score)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
    }
    Ok(())
}

/// The account side. Returns the winner and the automatic candidates that disagree with it.
fn decide_account(
    cur: &Option<AccountSide>,
    edit: &Edit,
    candidates: &[(AccountMethod, String)],
) -> (Option<AccountSide>, Vec<(AccountMethod, String)>) {
    let manual = match (&edit.account, cur) {
        (Some(a), _) => Some(a.clone()),
        (None, Some(c)) if c.method == AccountMethod::Manual && !edit.clear_manual => {
            Some(c.account_ref.clone())
        }
        _ => None,
    };
    if let Some(account_ref) = manual {
        return (
            Some(AccountSide {
                account_ref,
                method: AccountMethod::Manual,
                confidence: 1.0,
            }),
            Vec::new(),
        );
    }
    let mut sorted: Vec<&(AccountMethod, String)> = candidates.iter().collect();
    sorted.sort();
    let Some((method, account_ref)) = sorted.first().map(|c| (c.0, c.1.clone())) else {
        return (None, Vec::new());
    };
    let conflicts = sorted
        .iter()
        .filter(|c| c.1 != account_ref)
        .map(|c| (*c).clone())
        .collect();
    (
        Some(AccountSide {
            account_ref,
            method,
            confidence: method.confidence(),
        }),
        conflicts,
    )
}

/// The company side. Returns the winner and a disagreeing automatic candidate.
fn decide_company(
    cur: &Option<CompanySide>,
    edit: &Edit,
    account_company: Option<CompanyInfo>,
    resolved: Option<CompanyInfo>,
) -> (Option<CompanySide>, Option<CompanyInfo>) {
    let manual = match (&edit.company, cur) {
        (Some(c), _) => Some(c.clone()),
        (None, Some(c)) if c.method == CompanyMethod::Manual && !edit.clear_manual => {
            Some(CompanyInfo {
                id: c.id,
                key: c.key.clone(),
                name: String::new(),
            })
        }
        _ => None,
    };
    let side = |c: CompanyInfo, method| CompanySide {
        id: c.id,
        key: c.key,
        method,
        confidence: 1.0,
    };
    if let Some(c) = manual {
        return (Some(side(c, CompanyMethod::Manual)), None);
    }
    match (account_company, resolved) {
        (Some(a), Some(r)) if a.id != r.id => {
            (Some(side(a, CompanyMethod::AccountCompany)), Some(r))
        }
        (Some(a), _) => (Some(side(a, CompanyMethod::AccountCompany)), None),
        (None, Some(r)) => (Some(side(r, CompanyMethod::CrmResolverDomain)), None),
        (None, None) => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_take_a_colon_or_the_source_namespace() {
        assert_eq!(
            normalise_account("quince", "ws_42").as_deref(),
            Some("quince:ws_42")
        );
        assert_eq!(
            normalise_account("quince", "toucan:ws_1").as_deref(),
            Some("toucan:ws_1")
        );
        assert_eq!(normalise_account("quince", " "), None);
        assert_eq!(normalise_account("quince", "a b"), None);
        assert_eq!(normalise_account("quince", ":x"), None);
    }

    #[test]
    fn hosts_come_out_of_urls_and_emails() {
        assert_eq!(
            host_of("https://www.Acme.example/pricing?x=1").as_deref(),
            Some("acme.example")
        );
        assert_eq!(host_of("ana@acme.example").as_deref(), Some("acme.example"));
        assert_eq!(
            host_of("acme.example:8080").as_deref(),
            Some("acme.example")
        );
        assert_eq!(host_of("localhost"), None);
        assert_eq!(host_of(""), None);
    }
}
