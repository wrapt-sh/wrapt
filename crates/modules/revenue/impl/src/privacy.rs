//! Revenue's C15 privacy handler and registry entry (ADR-0019, PRD-09 section 11, plan DT7c D9).
//!
//! **Erasure is pseudonymisation** ([`EraseMode::Pseudonymize`]; `Delete` does the same, because
//! monetary facts are financial records and stay). For every Stripe customer of the subject:
//!
//! 1. the tombstone first (`revenue.privacy_tombstone`, with the salt of the keyed hashes), under
//!    the lock that every writer of the customer's rows shares, so after the commit no ingestion
//!    path (webhook fetch, backfill, gap-fill, drift, replay) writes a personal value or creates a
//!    key for the customer (the `ArchiveHooks` check);
//!    (a customer named by a raw batch claim still in flight gets no mutation in this run: the
//!    erasure first reconciles expired claims, reports the rest as `revenue.raw_batch` pending,
//!    and a later run issues the mutations after the writer's release repair);
//! 2. the data key is deleted, which makes the archive unreadable for the customer;
//! 3. the personal fields in `revenue_raw` are replaced by pseudonyms, one mutation per table;
//! 4. so are the personal columns of every existing build database ([`PII_MART_COLUMNS`]), and
//!    the publish step applies the erasures that happened since a build started
//!    ([`apply_pending_erasures`]);
//! 5. the customer's mapping rows are removed.
//!
//! The erasure is reported `pending` until every mutation has finished.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Timestamp};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::RevenueDeps;
use crate::archive::{
    Access, ArchiveLine, line_aad, lock_name, open_fields, parse_object_key, read_object,
    source_prefix,
};
use crate::pii::{self, PII_MART_COLUMNS, hex, literal};
use crate::raw::{SourceRef, Table};
use crate::service::Service;

/// The module name of the entry.
pub const MODULE: &str = wrapt_revenue_api::MODULE;
/// The retention rule of the archive.
pub const RULE_ARCHIVE: &str = "revenue.raw_archive";

/// The raw tables that hold personal fields and the column that names the customer.
const RAW_PII_TABLES: [(Table, &str); 4] = [
    (Table::Customers, "id"),
    (Table::Invoices, "customer_id"),
    (Table::Charges, "customer_id"),
    (Table::CheckoutSessions, "customer_id"),
];

/// The raw tables with a customer column, for `find`.
const RAW_TABLE_COLUMNS: [(&str, &str); 7] = [
    ("stripe_customers", "id"),
    ("stripe_subscriptions", "customer_id"),
    ("stripe_invoices", "customer_id"),
    ("stripe_invoice_lines", "customer_id"),
    ("stripe_charges", "customer_id"),
    ("stripe_credit_notes", "customer_id"),
    ("stripe_checkout_sessions", "customer_id"),
];

/// The registry entry of the `revenue` module: every table of the schema, the stores in
/// ClickHouse and the object store, the archive's retention rule and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<RevenuePrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Revenue,
            "Compute MRR, movements and cohorts from Stripe: the customer's state, mapping to \
             product accounts and CRM companies, the movement ledger, suggestions, and the \
             archive queue and keys that seal customer PII (ADR-0074, ADR-0075)",
            LegalBasis::LegalObligation,
            &[
                "revenue.customer_link",
                "revenue.customer_state",
                "revenue.movement_ledger",
                "revenue.link_suggestion",
                // Which customer's link or candidate a merge re-pointed or dropped, with ids,
                // keys and statuses (no names): deleted with the customer, kept 90 days.
                "revenue.merge_move",
                "revenue.archive_outbox",
                // Names Stripe customers while a raw batch is in flight (the claim lives seconds
                // to minutes; the erasure waits for it).
                "revenue.raw_batch",
                // Names the customers whose dictionary rows an in-flight push sends (the claim
                // lives seconds to minutes; its manifest ends in `revenue.dict_pushed`).
                "revenue.dict_push_claim",
                "revenue.pii_key",
                "revenue.privacy_tombstone",
                "revenue.dict_pushed",
                "clickhouse:revenue_raw.stripe_customers",
                "clickhouse:revenue_raw.stripe_products",
                "clickhouse:revenue_raw.stripe_prices",
                "clickhouse:revenue_raw.stripe_subscriptions",
                "clickhouse:revenue_raw.stripe_subscription_items",
                "clickhouse:revenue_raw.stripe_invoices",
                "clickhouse:revenue_raw.stripe_invoice_lines",
                "clickhouse:revenue_raw.stripe_charges",
                "clickhouse:revenue_raw.stripe_refunds",
                "clickhouse:revenue_raw.stripe_balance_transactions",
                "clickhouse:revenue_raw.stripe_credit_notes",
                "clickhouse:revenue_raw.stripe_checkout_sessions",
                "clickhouse:revenue_b*.customer_snapshot",
                "clickhouse:revenue_b*.enriched_customer_snapshot",
                "clickhouse:revenue_b*.customer_feature_vectors",
                "clickhouse:revenue_dict.customer_links",
                "s3:revenue-raw",
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record who configured sources, overrides, exclusions, segments and methodology",
            LegalBasis::LegitimateInterest,
            &[
                "revenue.source",
                "revenue.seat_setting",
                "revenue.price_override",
                "revenue.mrr_override",
                "revenue.exclusion",
                "revenue.segment",
                "revenue.methodology_change",
            ],
        ))
        .not_personal(&[
            "revenue.ingestion_job",
            "revenue.stripe_event",
            "revenue.fetch_request",
            // Ids and times only: the lease of an archive flush claim.
            "revenue.archive_flush",
            "revenue.build",
            "revenue.build_state",
            "revenue.account_trait",
            "revenue.account_company",
            "revenue.processed_event",
            "revenue.price_notified",
            // The watermark of the directory merge reconciler: a cursor and a timestamp.
            "revenue.directory_merged_state",
            // One row and a timestamp: the plugin purge's quiesce fence (PL7 Revenue).
            "revenue.purge_fence",
        ])
        .rule(RetentionRule::new(
            RULE_ARCHIVE,
            Category::Revenue,
            "the raw Stripe archive and its per-customer keys",
            Retention::Years(10),
            Enforcement::StorageLifecycle(
                "the lifecycle rule of the revenue-raw bucket; the period is \
                 revenue.archive_retention_years",
            ),
        ))
        .rule(RetentionRule::new(
            crate::MERGE_MOVE_RULE,
            Category::Revenue,
            "the rows a merge of two companies re-pointed or dropped, with their before-images",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        // The retention job runs while the plugin is disabled or in maintenance (ADR-0115 A2).
        .maintenance_jobs(&[crate::retention_logs::KIND])
        .handler(handler)
}

/// Revenue's side of the C15 operations.
#[derive(Clone)]
pub struct RevenuePrivacy {
    service: Service,
}

impl std::fmt::Debug for RevenuePrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevenuePrivacy").finish_non_exhaustive()
    }
}

impl RevenuePrivacy {
    /// A handler over the module's handles.
    #[must_use]
    pub fn new(deps: RevenueDeps) -> Self {
        Self {
            service: crate::service(deps),
        }
    }
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name identifiers, so it is not repeated to the caller.
    tracing::error!(error = %error, "revenue privacy store error");
    PrivacyError::Unavailable("the revenue store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

/// A customer of one source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    source_id: Uuid,
    source_key: String,
    customer: String,
}

// ---- ClickHouse helpers -----------------------------------------------------------------------

fn database(ch: &ClickHouse, name: &str) -> String {
    ch.databases().get(name).unwrap_or(name).to_owned()
}

async fn ch_exec(ch: &ClickHouse, sql: &str, sync: bool) -> Result<(), PrivacyError> {
    let mut client = ch.client();
    if sync {
        client = client.with_setting("mutations_sync", "2");
    }
    client
        .query_raw(sql)
        .execute()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

async fn ch_count(ch: &ClickHouse, sql: &str) -> Result<u64, PrivacyError> {
    ch.client()
        .query_raw(sql)
        .fetch_one::<u64>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

async fn ch_strings(ch: &ClickHouse, sql: &str) -> Result<Vec<String>, PrivacyError> {
    ch.client()
        .query_raw(sql)
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

fn list(values: &BTreeSet<String>) -> String {
    values
        .iter()
        .map(|v| literal(v))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The stem of the build database names: the `revenue_raw` name without `_raw` (plan D3).
fn build_stem(ch: &ClickHouse) -> String {
    let raw = database(ch, "revenue_raw");
    raw.strip_suffix("_raw").unwrap_or(&raw).to_owned()
}

/// The build databases: `<stem>_b<number>`.
async fn build_databases(ch: &ClickHouse) -> Result<Vec<String>, PrivacyError> {
    ch_strings(
        ch,
        &format!(
            "SELECT name FROM system.databases WHERE match(name, {}) ORDER BY name",
            literal(&format!("^{}_b[0-9]+$", build_stem(ch)))
        ),
    )
    .await
}

/// The mutation that pseudonymises the personal fields of the customers in one raw table.
fn raw_mutation(
    db: &str,
    table: Table,
    column: &str,
    source: &str,
    customers: &BTreeSet<String>,
    salt_hex: &str,
) -> Option<String> {
    let payload = pii::sql_payload(table, salt_hex)?;
    let mut assigns = Vec::new();
    if table == Table::Customers {
        assigns.push(format!(
            "email = {}",
            pii::sql_pseudonym(salt_hex, "email", "email")
        ));
        assigns.push(format!(
            "name = {}",
            pii::sql_pseudonym(salt_hex, "name", "name")
        ));
    }
    assigns.push(format!("payload = {payload}"));
    Some(format!(
        "ALTER TABLE `{db}`.{} UPDATE {} WHERE source_id = {} AND {column} IN ({})",
        table.name(),
        assigns.join(", "),
        literal(source),
        list(customers)
    ))
}

/// Pseudonymises the personal columns of the marts that exist in one build database. Returns the
/// number of mutations issued.
async fn mutate_build(
    ch: &ClickHouse,
    build_db: &str,
    source: &str,
    customers: &BTreeSet<String>,
    salt_hex: &str,
    sync: bool,
) -> Result<usize, PrivacyError> {
    let present = ch_strings(
        ch,
        &format!(
            "SELECT concat(table, '.', name) FROM system.columns WHERE database = {}",
            literal(build_db)
        ),
    )
    .await?;
    let present: BTreeSet<String> = present.into_iter().collect();
    let mut by_table: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (table, column, field) in PII_MART_COLUMNS {
        if present.contains(&format!("{table}.{column}")) {
            by_table.entry(table).or_default().push(format!(
                "`{column}` = {}",
                pii::sql_pseudonym(salt_hex, field, &format!("`{column}`"))
            ));
        }
    }
    let mut issued = 0;
    for (table, assigns) in by_table {
        ch_exec(
            ch,
            &format!(
                "ALTER TABLE `{build_db}`.{table} UPDATE {} WHERE source_id = {} AND customer_id IN ({})",
                assigns.join(", "),
                literal(source),
                list(customers)
            ),
            sync,
        )
        .await?;
        issued += 1;
    }
    Ok(issued)
}

/// Applies the erasures that happened since a build started to its database, waiting for the
/// mutations (plan D9, D13 step 1): the publish step calls it before the pointer flips, so a build
/// that read raw rows before an erasure never publishes plaintext. Covers every tombstone with
/// `erased_at >= build_started_at - 5 minutes`. Returns the number of customers covered.
///
/// # Errors
/// [`PrivacyError::Unavailable`] when Postgres or ClickHouse fails.
pub async fn apply_pending_erasures(
    deps: &RevenueDeps,
    build_db: &str,
    build_started_at: Timestamp,
) -> Result<usize, PrivacyError> {
    let Some(ch) = &deps.clickhouse else {
        return Ok(0);
    };
    let service = crate::service(deps.clone());
    let cx = Ctx::system("revenue.privacy", deps.clock.clone());
    let since =
        Timestamp::from_jiff(build_started_at.as_jiff() - jiff::SignedDuration::from_secs(5 * 60));
    let mut tx = service.begin(&cx).await.map_err(unavailable)?;
    crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
    let rows: Vec<(String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT s.warehouse_id, t.stripe_customer_id, t.salt
         FROM revenue.privacy_tombstone t JOIN revenue.source s ON s.id = t.source_id
         WHERE t.erased_at >= $1",
    )
    .bind(since)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    let mut groups: BTreeMap<(String, Vec<u8>), BTreeSet<String>> = BTreeMap::new();
    for (source, customer, salt) in &rows {
        groups
            .entry((source.clone(), salt.clone()))
            .or_default()
            .insert(customer.clone());
    }
    for ((source, salt), customers) in groups {
        mutate_build(ch, build_db, &source, &customers, &hex(&salt), true).await?;
    }
    Ok(rows.len())
}

// ---- the handler ------------------------------------------------------------------------------

/// What [`pseudonymise`] did: the raw rows that matched, per table that had any, and the number
/// of mutations issued in each build database.
pub(crate) struct Pseudonymised {
    pub(crate) raw: Vec<(Table, u64)>,
    pub(crate) builds: Vec<usize>,
}

/// Pseudonymises the personal fields of `customers` of one source in every raw table and every
/// build copy, with one salt. The statements are idempotent (values that already carry the erased
/// prefix are left unchanged), so the erasure and the raw writer's release repair may both run it.
pub(crate) async fn pseudonymise(
    ch: &ClickHouse,
    source_key: &str,
    salt: &[u8],
    customers: &BTreeSet<String>,
) -> Result<Pseudonymised, PrivacyError> {
    let raw = database(ch, "revenue_raw");
    let builds = build_databases(ch).await?;
    let salt_hex = hex(salt);
    let mut done = Pseudonymised {
        raw: Vec::new(),
        builds: Vec::new(),
    };
    for (table, column) in RAW_PII_TABLES {
        let rows = ch_count(
            ch,
            &format!(
                "SELECT count() FROM `{raw}`.{} WHERE source_id = {} AND {column} IN ({})",
                table.name(),
                literal(source_key),
                list(customers)
            ),
        )
        .await?;
        if rows == 0 {
            continue;
        }
        if let Some(sql) = raw_mutation(&raw, table, column, source_key, customers, &salt_hex) {
            ch_exec(ch, &sql, false).await?;
        }
        done.raw.push((table, rows));
    }
    for build in &builds {
        done.builds
            .push(mutate_build(ch, build, source_key, customers, &salt_hex, false).await?);
    }
    Ok(done)
}

/// What the erasure of one source's customers did in Postgres.
#[derive(Default)]
struct Erased {
    keys: u64,
    moves: u64,
    links: u64,
    suggestions: u64,
    /// The customers whose ClickHouse mutations are still to be issued, by salt.
    to_mutate: BTreeMap<Vec<u8>, BTreeSet<String>>,
    /// The raw batch claims that name an erased customer and still stand: the customer's
    /// mutations wait until reconciliation or the writer has released them.
    blocked: BTreeSet<Uuid>,
}

impl RevenuePrivacy {
    fn ch(&self) -> Option<&ClickHouse> {
        self.service.deps.clickhouse.as_ref()
    }

    /// The customers the subject names: the Stripe customer ids (in every source) and the
    /// customers whose email is one of the subject's. With `resume` (erasure only) it also
    /// returns the customers of every unfinished tombstone, so that a retry of an email-only
    /// request still reaches customers whose raw email the first attempt already replaced; `find`
    /// and `export` never pass it, since those customers belong to other subjects.
    async fn targets(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        resume: bool,
    ) -> Result<Vec<Target>, PrivacyError> {
        let s = s.normalized();
        if s.stripe_customer_ids.is_empty() && s.emails.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        let sources: Vec<(Uuid, String)> =
            sqlx::query_as("SELECT id, warehouse_id FROM revenue.source ORDER BY warehouse_id")
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
        // Customers whose erasure began but whose mutations are not recorded as issued. An
        // email-only request finds its customers by the raw email, which the first attempt's
        // customer mutation has already replaced, so a retry resumes from the durable tombstones
        // instead of losing the invoices, charges and build copies (A3-1).
        let unfinished: Vec<(Uuid, String)> = if !resume || s.emails.is_empty() {
            Vec::new()
        } else {
            sqlx::query_as(
                "SELECT source_id, stripe_customer_id FROM revenue.privacy_tombstone
                 WHERE mutations_issued_at IS NULL",
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?
        };
        tx.rollback().await.map_err(unavailable)?;
        let mut out = BTreeSet::new();
        for (source_id, customer) in unfinished {
            if let Some((_, source_key)) = sources.iter().find(|(id, _)| *id == source_id) {
                out.insert(Target {
                    source_id,
                    source_key: source_key.clone(),
                    customer,
                });
            }
        }
        for (source_id, source_key) in &sources {
            for customer in &s.stripe_customer_ids {
                out.insert(Target {
                    source_id: *source_id,
                    source_key: source_key.clone(),
                    customer: customer.clone(),
                });
            }
        }
        if !s.emails.is_empty()
            && let Some(ch) = self.ch()
        {
            let emails: BTreeSet<String> = s.emails.iter().cloned().collect();
            let db = database(ch, "revenue_raw");
            let found = ch_strings(
                ch,
                &format!(
                    "SELECT DISTINCT concat(source_id, char(9), id) FROM `{db}`.stripe_customers WHERE lower(email) IN ({})",
                    list(&emails)
                ),
            )
            .await?;
            for pair in found {
                let Some((source, customer)) = pair.split_once('\t') else {
                    continue;
                };
                if let Some((source_id, source_key)) = sources.iter().find(|(_, k)| k == source) {
                    out.insert(Target {
                        source_id: *source_id,
                        source_key: source_key.clone(),
                        customer: customer.to_owned(),
                    });
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Unfinished mutations on the tables an erasure changes, raw and build copies.
    async fn pending_mutations(&self, ch: &ClickHouse) -> Result<u64, PrivacyError> {
        let raw = database(ch, "revenue_raw");
        let raw_tables = RAW_PII_TABLES
            .iter()
            .map(|(t, _)| literal(t.name()))
            .collect::<Vec<_>>()
            .join(", ");
        let mart_tables = PII_MART_COLUMNS
            .iter()
            .map(|(t, _, _)| literal(t))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(", ");
        ch_count(
            ch,
            &format!(
                "SELECT count() FROM system.mutations WHERE is_done = 0 AND (
                   (database = {} AND table IN ({raw_tables}))
                   OR (match(database, {}) AND table IN ({mart_tables})))",
                literal(&raw),
                literal(&format!("^{}_b[0-9]+$", build_stem(ch)))
            ),
        )
        .await
    }

    fn group(targets: &[Target]) -> BTreeMap<(Uuid, String), BTreeSet<String>> {
        let mut by_source: BTreeMap<(Uuid, String), BTreeSet<String>> = BTreeMap::new();
        for t in targets {
            by_source
                .entry((t.source_id, t.source_key.clone()))
                .or_default()
                .insert(t.customer.clone());
        }
        by_source
    }

    async fn erase_postgres(
        &self,
        cx: &PrivacyCtx,
        source_id: Uuid,
        source_key: &str,
        customers: &BTreeSet<String>,
    ) -> Result<Erased, PrivacyError> {
        let service = &self.service;
        let now = service.deps.clock.now();
        let mut tx = service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        let mut out = Erased::default();
        for customer in customers {
            // Waits for the writers of this customer's rows, and keeps new ones out until commit.
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
                .bind(lock_name(source_id, customer))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            let mut candidate = [0u8; 16];
            aws_lc_rs::rand::fill(&mut candidate).map_err(|_| unavailable("random source"))?;
            sqlx::query(
                "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, erased_at, salt)
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(source_id)
            .bind(customer)
            .bind(now)
            .bind(candidate.as_slice())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            let (salt, issued): (Vec<u8>, Option<Timestamp>) = sqlx::query_as(
                "SELECT salt, mutations_issued_at FROM revenue.privacy_tombstone
                 WHERE source_id = $1 AND stripe_customer_id = $2",
            )
            .bind(source_id)
            .bind(customer)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            if issued.is_none() {
                let claims: Vec<(Uuid,)> = sqlx::query_as(
                    "SELECT id FROM revenue.raw_batch
                     WHERE source_id = $1 AND clear_customers @> ARRAY[$2]::text[]",
                )
                .bind(source_id)
                .bind(customer)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
                if claims.is_empty() {
                    out.to_mutate
                        .entry(salt)
                        .or_default()
                        .insert(customer.clone());
                } else {
                    out.blocked.extend(claims.into_iter().map(|(id,)| id));
                }
            }
            out.moves += sqlx::query(
                "DELETE FROM revenue.merge_move WHERE source_id = $1 AND stripe_customer_id = $2",
            )
            .bind(source_id)
            .bind(customer)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            out.keys += sqlx::query(
                "DELETE FROM revenue.pii_key WHERE source_id = $1 AND stripe_customer_id = $2",
            )
            .bind(source_id)
            .bind(customer)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            // The mapping goes through the mapping service's store: the open link is announced as
            // removed (`revenue.customer.mapped` with nulls, a newer revision), the history is
            // deleted and the dictionary push is enqueued (D9, D16).
            let erased = crate::links::erase_customer(
                &service.deps,
                &mut tx,
                &crate::links::LinkSource {
                    id: source_id,
                    // Only the event subject reads it; both are the warehouse identity here.
                    key: source_key.to_owned(),
                    warehouse_id: source_key.to_owned(),
                },
                customer,
            )
            .await
            .map_err(unavailable)?;
            out.links += erased.links;
            out.suggestions += erased.suggestions;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(out)
    }

    /// Issues the ClickHouse mutations of an erasure and records that it did.
    async fn erase_clickhouse(
        &self,
        ch: &ClickHouse,
        cx: &PrivacyCtx,
        source_id: Uuid,
        source_key: &str,
        erased: &Erased,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        for (salt, customers) in &erased.to_mutate {
            let done = pseudonymise(ch, source_key, salt, customers).await?;
            for (table, rows) in done.raw {
                report.add(
                    format!("clickhouse:revenue_raw.{}", table.name()),
                    EraseAction::Pseudonymized,
                    rows,
                );
            }
            for issued in done.builds {
                report.add(
                    "clickhouse:revenue_b*",
                    EraseAction::Pseudonymized,
                    issued as u64,
                );
            }
        }
        // Only now is the work for these customers done once; a re-run only checks the mutations.
        let all: Vec<String> = erased
            .to_mutate
            .values()
            .flat_map(|c| c.iter().cloned())
            .collect();
        if !all.is_empty() {
            let now = self.service.deps.clock.now();
            let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            sqlx::query(
                "UPDATE revenue.privacy_tombstone SET mutations_issued_at = $3
                 WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
            )
            .bind(source_id)
            .bind(&all)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(())
    }

    /// Counts what monetary facts an erasure keeps, for the report.
    async fn retained(
        &self,
        cx: &PrivacyCtx,
        source_id: Uuid,
        source_key: &str,
        customers: &BTreeSet<String>,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        let ids: Vec<String> = customers.iter().cloned().collect();
        let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        for (store, sql) in [
            (
                "revenue.movement_ledger",
                "SELECT count(*) FROM revenue.movement_ledger WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
            ),
            (
                "revenue.customer_state",
                "SELECT count(*) FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
            ),
        ] {
            let n: i64 = sqlx::query_scalar(sql)
                .bind(source_id)
                .bind(&ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
            report.add(
                store,
                EraseAction::Retained {
                    reason: "financial records".to_owned(),
                },
                u64::try_from(n).unwrap_or(0),
            );
        }
        tx.rollback().await.map_err(unavailable)?;
        if let Some(ch) = self.ch() {
            let raw = database(ch, "revenue_raw");
            for table in [
                Table::Subscriptions,
                Table::InvoiceLines,
                Table::CreditNotes,
            ] {
                let n = ch_count(
                    ch,
                    &format!(
                        "SELECT count() FROM `{raw}`.{} WHERE source_id = {} AND customer_id IN ({})",
                        table.name(),
                        literal(source_key),
                        list(customers)
                    ),
                )
                .await?;
                report.add(
                    format!("clickhouse:revenue_raw.{}", table.name()),
                    EraseAction::Retained {
                        reason: "financial records".to_owned(),
                    },
                    n,
                );
            }
        }
        Ok(())
    }
}

fn finding(store: impl Into<String>, count: u64) -> Finding {
    Finding {
        store: store.into(),
        relation: "subject".to_owned(),
        count,
    }
}

fn acl(classes: &[DataClass]) -> RowAcl {
    RowAcl {
        visibility: RowVisibility::Org,
        principals: Vec::new(),
        data_classes: classes.to_vec(),
        entity_id: None,
    }
}

fn add_rows(bundle: &mut ExportBundle, store: &str, rows: Vec<ExportRow>) {
    if rows.is_empty() {
        return;
    }
    match bundle.sections.iter_mut().find(|s| s.store == store) {
        Some(section) => section.rows.extend(rows),
        None => bundle.sections.push(ExportSection {
            store: store.to_owned(),
            rows,
        }),
    }
}

#[async_trait]
impl PrivacyHandler for RevenuePrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        authorize(cx)?;
        let targets = self.targets(cx, s, false).await?;
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        for ((source_id, source_key), customers) in Self::group(&targets) {
            let ids: Vec<String> = customers.iter().cloned().collect();
            for (store, sql) in [
                (
                    "revenue.customer_link",
                    "SELECT count(*) FROM revenue.customer_link WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
                (
                    "revenue.link_suggestion",
                    "SELECT count(*) FROM revenue.link_suggestion WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
                (
                    "revenue.merge_move",
                    "SELECT count(*) FROM revenue.merge_move WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
                (
                    "revenue.pii_key",
                    "SELECT count(*) FROM revenue.pii_key WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
                (
                    "revenue.archive_outbox",
                    "SELECT count(*) FROM revenue.archive_outbox WHERE source_id = $1 AND line->>'customer_id' = ANY($2)",
                ),
                (
                    "revenue.movement_ledger",
                    "SELECT count(*) FROM revenue.movement_ledger WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
                (
                    "revenue.customer_state",
                    "SELECT count(*) FROM revenue.customer_state WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
                ),
            ] {
                let n: i64 = sqlx::query_scalar(sql)
                    .bind(source_id)
                    .bind(&ids)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                *counts.entry(store.to_owned()).or_default() += u64::try_from(n).unwrap_or(0);
            }
            if let Some(ch) = self.ch() {
                let raw = database(ch, "revenue_raw");
                for (table, column) in RAW_TABLE_COLUMNS {
                    let n = ch_count(
                        ch,
                        &format!(
                            "SELECT count() FROM `{raw}`.{table} WHERE source_id = {} AND {column} IN ({})",
                            literal(&source_key),
                            list(&customers)
                        ),
                    )
                    .await?;
                    *counts
                        .entry(format!("clickhouse:revenue_raw.{table}"))
                        .or_default() += n;
                }
            }
        }
        tx.rollback().await.map_err(unavailable)?;
        // The archive is not searched by customer; what makes it readable is the key.
        let keys = counts.get("revenue.pii_key").copied().unwrap_or(0);
        counts.insert("s3:revenue-raw".to_owned(), keys);
        Ok(counts.into_iter().map(|(s, n)| finding(s, n)).collect())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        let targets = self.targets(cx, s, false).await?;
        let mut bundle = ExportBundle::new(MODULE);
        for ((source_id, source_key), customers) in Self::group(&targets) {
            let source = SourceRef {
                id: source_id,
                key: source_key,
            };
            if let Some(ch) = self.ch() {
                self.export_raw(ch, &source, &customers, &mut bundle)
                    .await?;
            }
            self.export_postgres(cx, &source, &customers, &mut bundle)
                .await?;
            let sealed = self.export_archive(cx, &source, &customers).await?;
            add_rows(
                &mut bundle,
                "s3:revenue-raw",
                sealed
                    .into_iter()
                    .map(|data| ExportRow {
                        acl: Some(acl(&[DataClass::Revenue, DataClass::CrmPii])),
                        data,
                    })
                    .collect(),
            );
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let targets = self.targets(cx, s, true).await?;
        let mut report = EraseReport::new();
        let mut blocked = 0u64;
        for ((source_id, source_key), customers) in Self::group(&targets) {
            // Claims whose lease ran out are settled first (no transaction open), so only a
            // live batch can block the erasure below.
            if let Some(ch) = self.ch() {
                let list: Vec<String> = customers.iter().cloned().collect();
                crate::raw::claim::reconcile_expired(
                    &self.service.deps.db,
                    ch,
                    &self.service.deps.clock,
                    crate::raw::claim::Filter::Source {
                        id: source_id,
                        customers: &list,
                    },
                )
                .await;
            }
            let erased = self
                .erase_postgres(cx, source_id, &source_key, &customers)
                .await?;
            blocked += erased.blocked.len() as u64;
            report.add("revenue.pii_key", EraseAction::Deleted, erased.keys);
            report.add("revenue.merge_move", EraseAction::Deleted, erased.moves);
            report.add("revenue.customer_link", EraseAction::Deleted, erased.links);
            report.add(
                "revenue.link_suggestion",
                EraseAction::Deleted,
                erased.suggestions,
            );
            if let Some(ch) = self.ch() {
                self.erase_clickhouse(ch, cx, source_id, &source_key, &erased, &mut report)
                    .await?;
            }
            self.retained(cx, source_id, &source_key, &customers, &mut report)
                .await?;
        }
        report.add_pending("revenue.raw_batch", blocked, None);
        if let Some(ch) = self.ch() {
            let pending = self.pending_mutations(ch).await?;
            report.add_pending("clickhouse:revenue_raw", pending, None);
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        // The archive's period (`revenue.archive_retention_years`) is the bucket's lifecycle;
        // only the moved-row log of merges expires by age in Postgres, skipping what a legal hold
        // on either merged company covers.
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(crate::MERGE_MOVE_RULE) {
            let held: Vec<Uuid> = cutoffs.holds.ids().collect();
            let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
            crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
            let deleted = sqlx::query(
                "DELETE FROM revenue.merge_move WHERE at < $1 AND NOT (entity_ids && $2)",
            )
            .bind(before)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(crate::MERGE_MOVE_RULE, "revenue.merge_move", deleted);
        }
        Ok(report)
    }
}

impl RevenuePrivacy {
    /// The latest version of each of the customers' objects in the raw tables.
    async fn export_raw(
        &self,
        ch: &ClickHouse,
        source: &SourceRef,
        customers: &BTreeSet<String>,
        bundle: &mut ExportBundle,
    ) -> Result<(), PrivacyError> {
        let raw = database(ch, "revenue_raw");
        let src = literal(&source.key);
        let ids = list(customers);
        let subs = format!(
            "SELECT id FROM `{raw}`.stripe_subscriptions WHERE source_id = {src} AND customer_id IN ({ids})"
        );
        let charges = format!(
            "SELECT id FROM `{raw}`.stripe_charges WHERE source_id = {src} AND customer_id IN ({ids})"
        );
        let tables: [(Table, String, bool); 7] = [
            (Table::Customers, format!("id IN ({ids})"), true),
            (
                Table::Subscriptions,
                format!("customer_id IN ({ids})"),
                false,
            ),
            (
                Table::SubscriptionItems,
                format!("subscription_id IN ({subs})"),
                false,
            ),
            (Table::Invoices, format!("customer_id IN ({ids})"), true),
            (Table::Charges, format!("customer_id IN ({ids})"), true),
            (Table::Refunds, format!("charge_id IN ({charges})"), false),
            (Table::CreditNotes, format!("customer_id IN ({ids})"), false),
        ];
        for (table, filter, with_pii) in tables {
            let rows = ch_strings(
                ch,
                &format!(
                    "SELECT formatRowNoNewline('JSONEachRow', id, deleted, payload, toString(_fetched_at) AS fetched_at)
                     FROM `{raw}`.{} WHERE source_id = {src} AND {filter}
                     ORDER BY id, _fetched_at DESC LIMIT 1 BY id",
                    table.name()
                ),
            )
            .await?;
            let classes: &[DataClass] = if with_pii {
                &[DataClass::Revenue, DataClass::CrmPii]
            } else {
                &[DataClass::Revenue]
            };
            let mut out = Vec::new();
            for row in rows {
                let mut row: Value = serde_json::from_str(&row).map_err(unavailable)?;
                if let Some(text) = row["payload"].as_str()
                    && let Ok(parsed) = serde_json::from_str::<Value>(text)
                {
                    row["payload"] = parsed;
                }
                row["source"] = json!(source.key);
                out.push(ExportRow {
                    acl: Some(acl(classes)),
                    data: row,
                });
            }
            add_rows(
                bundle,
                &format!("clickhouse:revenue_raw.{}", table.name()),
                out,
            );
        }
        Ok(())
    }

    async fn export_postgres(
        &self,
        cx: &PrivacyCtx,
        source: &SourceRef,
        customers: &BTreeSet<String>,
        bundle: &mut ExportBundle,
    ) -> Result<(), PrivacyError> {
        let ids: Vec<String> = customers.iter().cloned().collect();
        let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        for (store, sql) in [
            (
                "revenue.customer_link",
                "SELECT to_jsonb(l) FROM revenue.customer_link l WHERE source_id = $1 AND stripe_customer_id = ANY($2) ORDER BY valid_from, id",
            ),
            (
                "revenue.movement_ledger",
                "SELECT to_jsonb(m) FROM revenue.movement_ledger m WHERE source_id = $1 AND stripe_customer_id = ANY($2) ORDER BY effective_at, movement_id",
            ),
            (
                "revenue.customer_state",
                "SELECT to_jsonb(c) FROM revenue.customer_state c WHERE source_id = $1 AND stripe_customer_id = ANY($2)",
            ),
        ] {
            let rows: Vec<Value> = sqlx::query_scalar(sql)
                .bind(source.id)
                .bind(&ids)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            add_rows(
                bundle,
                store,
                rows.into_iter()
                    .map(|data| ExportRow {
                        acl: Some(acl(&[DataClass::Revenue])),
                        data,
                    })
                    .collect(),
            );
        }
        tx.rollback().await.map_err(unavailable)?;
        Ok(())
    }

    /// The sealed personal fields of the customers' archive lines, opened where the key exists.
    async fn export_archive(
        &self,
        cx: &PrivacyCtx,
        source: &SourceRef,
        customers: &BTreeSet<String>,
    ) -> Result<Vec<Value>, PrivacyError> {
        let mut lines: Vec<ArchiveLine> = Vec::new();
        let mut tx = self.service.begin(&cx.ctx).await.map_err(unavailable)?;
        crate::fence::exempt(&mut tx).await.map_err(unavailable)?;
        let queued: Vec<Value> = sqlx::query_scalar(
            "SELECT line FROM revenue.archive_outbox WHERE source_id = $1 AND line->>'customer_id' = ANY($2)",
        )
        .bind(source.id)
        .bind(customers.iter().cloned().collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        lines.extend(
            queued
                .into_iter()
                .filter_map(|v| serde_json::from_value(v).ok()),
        );
        let keys = self
            .service
            .deps
            .archive
            .list(&source_prefix(&source.key))
            .await
            .map_err(unavailable)?;
        for key in keys {
            let Some((_, kind)) = parse_object_key(&key) else {
                continue;
            };
            if !matches!(kind.as_str(), "customers" | "invoices" | "charges") {
                continue;
            }
            let object = read_object(self.service.deps.archive.as_ref(), &key)
                .await
                .map_err(unavailable)?;
            lines.extend(
                object
                    .into_iter()
                    .filter(|l| customers.contains(&l.customer_id)),
            );
        }
        let mut access: HashMap<String, Access> = HashMap::new();
        let mut out = Vec::new();
        for line in lines {
            let Some(sealed) = &line.pii else {
                continue;
            };
            if !access.contains_key(&line.customer_id) {
                let found = self
                    .service
                    .access(&cx.ctx, source, &line.customer_id)
                    .await
                    .map_err(unavailable)?;
                access.insert(line.customer_id.clone(), found);
            }
            let Access::Key(dek) = &access[&line.customer_id] else {
                continue;
            };
            let Ok(fields) = open_fields(dek, &line_aad(&source.key, &line), sealed) else {
                continue;
            };
            out.push(json!({
                "source": source.key,
                "object_type": line.object_type,
                "id": line.id,
                "customer_id": line.customer_id,
                "fetched_at": line.fetched_at,
                "fields": fields,
            }));
        }
        Ok(out)
    }
}
