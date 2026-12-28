//! Analytics' C15 privacy handler and registry entry (ADR-0019, ADR-0061 "Erasure", ADR-0068, plan
//! DT3 D23).
//!
//! **Subject mapping.** The C15 [`SubjectIdentifiers`] become the analytics identifiers of
//! [`IdentityService::expand_subject`](wrapt_analytics_api::IdentityService):
//!
//! * `emails` are emails (matched in every namespace);
//! * `visitor_ids` are anonymous ids in every namespace (every namespace of a property, a person
//!   or an identity link);
//! * `user_ids` (UUIDs) are user ids, as hyphenated lower-case strings, in every namespace;
//! * `person_refs` are `crm_person_refs`, which resolve to nothing until CC5 links CRM persons to
//!   analytics persons (the privacy service's CRM resolver adds the emails);
//! * names, handles and Stripe customer ids are not analytics person identifiers: events carry
//!   neither, and Stripe ids live in account traits, which are company data.
//!
//! Both erase modes delete: analytics rows are keyed by pseudonymous ids that are the subject's
//! identifiers, so keeping them is not an option. Consent records are kept (`Retained`, the
//! legal-obligation exception of ADR-0068). Erasure itself is in [`crate::erasure`], expiry in
//! [`crate::expire`].

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_analytics_api::{ExpandedSubject, IdentityService};
use wrapt_clickhouse::ClickHouse;
use wrapt_core::principal::DataClass;
use wrapt_db::Tx;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers as C15Subject,
};

use crate::dedupe::database;
use crate::erasure::{
    ERASURE_DELETE_KIND, ERASURE_PURGE_KIND, ch_store, consent_records, literal, person_email_rows,
    uuid_list,
};
use crate::service::{AnalyticsDeps, Service};
use crate::{SALTS_KIND, SCHEMA};

/// The module name of the entry.
pub const MODULE: &str = "analytics";
/// The sweeper rule for persons, identity links, memberships and empty accounts.
pub const RULE_IDENTITIES: &str = "analytics.identities";
/// How long the persons of [`RULE_IDENTITIES`] are kept after their last activity.
pub(crate) const IDENTITIES_KEPT: Retention = Retention::Months(25);
/// The sweeper rule for the hand-off records of form and sign-up identifications.
pub const RULE_IDENTIFICATIONS: &str = "analytics.identifications";
/// The sweeper rule for the erasure tombstones and finished erasure requests.
pub const RULE_TOMBSTONES: &str = "analytics.erasure_tombstones";
/// Rows per export section from the event history, so one subject cannot exhaust memory.
const EXPORT_EVENTS_MAX: usize = 100_000;

pub(crate) fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name identifiers, so it is not repeated to the caller.
    tracing::error!(error = %error, "analytics privacy store error");
    PrivacyError::Unavailable("the analytics store is unavailable".to_owned())
}

pub(crate) fn store_error(error: sqlx::Error) -> PrivacyError {
    unavailable(error)
}

pub(crate) fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

/// The registry entry of the `analytics` module: every table of the schema, the stores in
/// ClickHouse and the object store, the retention rules and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<AnalyticsPrivacy>) -> PrivacyEntry {
    let rule = |key, category, data, retention, enforcement| {
        RetentionRule::new(key, category, data, retention, enforcement)
    };
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Record who configured an analytics property or consent policy",
            LegalBasis::LegitimateInterest,
            &["analytics.property", "analytics.consent_policy"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record who owns, versions and certifies metric definitions (ADR-0065)",
            LegalBasis::LegitimateInterest,
            &[
                "analytics.metric",
                "analytics.metric_version",
                "analytics.metric_certification",
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record who created a manual change annotation (a user id; the label and the task \
             link are company data, ADR-0069)",
            LegalBasis::LegitimateInterest,
            &["analytics.annotation"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Keep an agent's annotation call for one day so a retry returns the first result (the \
             agent reference, the accountable user's id and the annotation, ADR-0012 request \
             ledgers; the daily salt job deletes rows older than 24 hours) and remember which \
             event-definition proposals were applied (ids and event definitions, no people)",
            LegalBasis::LegitimateInterest,
            &["analytics.tool_request", "analytics.apply_ledger"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record who owns and who changed an event definition and a tracking plan version \
             (user ids; the definitions themselves are company data, PRD-07 PA-FR-08)",
            LegalBasis::LegitimateInterest,
            &[
                "analytics.event_definition",
                "analytics.tracking_plan_version",
            ],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsIdentified,
            "Resolve visitors to product users and accounts for product analytics: the identity \
             graph with emails and names, account memberships and merge audit (ADR-0062), and \
             the queue that carries identify traits to it",
            LegalBasis::LegitimateInterest,
            &[
                "analytics.person",
                "analytics.account_member",
                "analytics.identity_push_claim",
                "analytics.expiry_obligation",
                "analytics.person_merge",
                "analytics.identification",
                "clickhouse:analytics.persons",
                "clickhouse:analytics.account_members",
                "clickhouse:analytics.identify_pii_queue",
            ],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsPseudonymous,
            "Link anonymous visitor ids to the person they signed in as (ADR-0062), and keep the \
             ledger of erasure requests (person ids only)",
            LegalBasis::LegitimateInterest,
            &[
                "analytics.identity_link",
                "analytics.erasure_request",
                "clickhouse:analytics.identity_links",
                "clickhouse:dim.person_email",
                "clickhouse:analytics.person_overrides",
            ],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsPseudonymous,
            "Measure the audience of websites and products: events, sessions and experiment \
             exposures keyed by visitor and person ids, and the user agent kept for consented \
             conversions (consent, or legitimate interest where a property's policy is exempt, \
             ADR-0068)",
            LegalBasis::Consent,
            &[
                "clickhouse:analytics.events",
                "clickhouse:analytics.sessions",
                "clickhouse:analytics.experiment_exposures",
                "clickhouse:analytics.forward_context",
                "s3:analytics-raw",
                "s3:analytics-pii",
            ],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsPseudonymous,
            "Prove a visitor's consent decision (GDPR Art. 7(1)); kept through erasure",
            LegalBasis::LegalObligation,
            &["clickhouse:analytics.consent_records"],
        ))
        .not_personal(&[
            "analytics.account",
            "analytics.identity_state",
            "analytics.erasure_tombstone",
            "analytics.property_host",
            "analytics.browser_key",
            "analytics.write_key",
            "analytics.internal_network",
            "analytics.daily_salt",
            "analytics.peak_rate",
            "analytics.dedupe_rate",
            "analytics.archive_ledger",
            "analytics.archive_missing",
            "analytics.archive_pod",
            "analytics.reconcile_state",
            "analytics.job_cursor",
            "analytics.impact_readout",
            "analytics.processed_event",
            "analytics.usage_summary_day",
            "analytics.tracking_alert",
            "analytics.event_property",
            "analytics.purge_fence",
            "analytics.collector_seen",
            "analytics.session_writer",
            "analytics.crm_sync_claim",
            "analytics.reconcile_claim",
        ])
        .rule(rule(
            RULE_IDENTITIES,
            Category::AnalyticsIdentified,
            "persons, identity links, account memberships and accounts without members, after \
             their last activity (Postgres, with deleted versions in ClickHouse)",
            IDENTITIES_KEPT,
            Enforcement::Sweeper,
        ))
        .rule(rule(
            RULE_IDENTIFICATIONS,
            Category::AnalyticsIdentified,
            "hand-off records of visitors who identified by a form or a sign-up (person id and \
             event id only), until Web has handed them to the CRM",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .rule(
            rule(
                RULE_TOMBSTONES,
                Category::AnalyticsPseudonymous,
                "erasure tombstones (hashes) and finished erasure requests",
                Retention::Days(60),
                Enforcement::Sweeper,
            )
            .hold_exempt(
                "hashes that stop re-creation; deleting them ends the guard period, not evidence",
            ),
        )
        .rule(rule(
            "analytics.events",
            Category::AnalyticsPseudonymous,
            "events, sessions and experiment exposures in ClickHouse",
            Retention::Months(25),
            Enforcement::StorageLifecycle("ClickHouse TTL clauses (ADR-0061)"),
        ))
        .rule(rule(
            "analytics.raw_archive",
            Category::AnalyticsPseudonymous,
            "the raw event archive and its manifests",
            Retention::Days(30),
            Enforcement::StorageLifecycle("S3 lifecycle rule of the analytics-raw bucket"),
        ))
        .rule(rule(
            "analytics.pii_queue",
            Category::AnalyticsIdentified,
            "identify traits waiting for the identity job",
            Retention::Days(7),
            Enforcement::StorageLifecycle(
                "ClickHouse TTL and the S3 lifecycle rule of the analytics-pii bucket",
            ),
        ))
        .rule(rule(
            "analytics.forward_context",
            Category::AnalyticsPseudonymous,
            "the user agent of consented conversions",
            Retention::Days(8),
            Enforcement::StorageLifecycle("ClickHouse TTL (ADR-0068)"),
        ))
        .rule(rule(
            "analytics.consent_records",
            Category::AnalyticsPseudonymous,
            "consent decisions with the anonymous id, kept as proof",
            Retention::Years(3),
            Enforcement::StorageLifecycle("ClickHouse TTL (ADR-0068)"),
        ))
        .rule(rule(
            "analytics.salts",
            Category::AnalyticsPseudonymous,
            "daily visitor-hash salts, deleted two days after their day",
            Retention::Hours(48),
            Enforcement::ModuleJob(SALTS_KIND),
        ))
        // The erasure jobs finish the ClickHouse deletions of a C15 request: they run while the
        // plugin is disabled (ADR-0115 A1).
        .maintenance_jobs(&[
            ERASURE_DELETE_KIND,
            ERASURE_PURGE_KIND,
            SALTS_KIND,
            crate::retention_logs::KIND,
        ])
        .handler(handler)
}

/// Analytics' side of the C15 operations.
#[derive(Clone)]
pub struct AnalyticsPrivacy {
    pub(crate) service: Service,
    /// `[analytics] email_pepper`: the key of the email HMACs in `dim.person_email` (D20).
    pub(crate) email_pepper: Option<Vec<u8>>,
    /// Analytics' write handle of the Directory.
    pub(crate) directory: Option<Arc<dyn wrapt_directory_api::DirectoryWrites>>,
}

impl std::fmt::Debug for AnalyticsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnalyticsPrivacy").finish_non_exhaustive()
    }
}

impl AnalyticsPrivacy {
    /// A handler over the analytics handles.
    #[must_use]
    pub fn new(deps: AnalyticsDeps) -> Self {
        Self {
            service: crate::service::service(deps),
            email_pepper: None,
            directory: None,
        }
    }

    /// The Directory, which forgets the users and accounts this handler deletes in the same
    /// transaction (ADR-0126 section 10).
    #[must_use]
    pub fn with_directory(
        mut self,
        directory: Arc<dyn wrapt_directory_api::DirectoryWrites>,
    ) -> Self {
        self.directory = Some(directory);
        self
    }

    /// Deletes the values of `kind` from the Directory. A refusal fails the caller, which runs
    /// again: personal data must not stay behind.
    pub(crate) async fn forget_identifiers(
        &self,
        tx: &mut wrapt_db::Tx,
        kind: &str,
        values: &[String],
    ) -> Result<(), PrivacyError> {
        match &self.directory {
            Some(directory) if !values.is_empty() => directory
                .forget_identifiers(tx, kind, values)
                .await
                .map_err(unavailable),
            _ => Ok(()),
        }
    }

    /// The pepper of the email keys, so `erase` can find and remove the subject's rows in
    /// `dim.person_email` (CC6 D20). Without it only the `P-n` references identify them.
    #[must_use]
    pub fn with_email_pepper(mut self, pepper: Option<Vec<u8>>) -> Self {
        self.email_pepper = pepper;
        self
    }

    /// The configured ClickHouse and the analytics database name, or `None` when there is none
    /// (then there is no ClickHouse data). A ClickHouse that is down is an error.
    async fn clickhouse(&self) -> Result<Option<(ClickHouse, String)>, PrivacyError> {
        let Some(ch) = &self.service.deps.clickhouse else {
            return Ok(None);
        };
        ch.ping()
            .await
            .map_err(|_| unavailable("the analytics ClickHouse is not reachable"))?;
        Ok(database(ch, "privacy").map(|db| (ch.clone(), db)))
    }

    /// The subject's footprint in the identity graph.
    async fn expand(
        &self,
        cx: &PrivacyCtx,
        s: &C15Subject,
    ) -> Result<Option<ExpandedSubject>, PrivacyError> {
        let subject = self.subject_of(cx, s).await?;
        if subject.emails.is_empty()
            && subject.user_ids.is_empty()
            && subject.anonymous_ids.is_empty()
        {
            return Ok(None);
        }
        let expanded = self
            .service
            .expand_subject(&cx.ctx, &subject)
            .await
            .map_err(|_| unavailable("the identity walk failed"))?;
        Ok(Some(expanded))
    }
}

fn anonymous_pairs(expanded: &ExpandedSubject) -> (Vec<String>, Vec<String>) {
    let mut namespaces = Vec::new();
    let mut ids = Vec::new();
    for (ns, anons) in &expanded.anonymous_ids {
        for anon in anons {
            namespaces.push(ns.clone());
            ids.push(anon.clone());
        }
    }
    (namespaces, ids)
}

fn anonymous_ids(expanded: &ExpandedSubject) -> BTreeSet<String> {
    expanded
        .anonymous_ids
        .values()
        .flat_map(|a| a.iter().cloned())
        .collect()
}

fn finding(store: impl Into<String>, count: u64) -> Finding {
    Finding {
        store: store.into(),
        relation: "subject".to_owned(),
        count,
    }
}

fn identity_acl() -> RowAcl {
    RowAcl {
        visibility: RowVisibility::Org,
        principals: Vec::new(),
        data_classes: vec![DataClass::AnalyticsPii],
        entity_id: None,
    }
}

fn section(store: &str, rows: Vec<ExportRow>) -> Option<ExportSection> {
    (!rows.is_empty()).then(|| ExportSection {
        store: store.to_owned(),
        rows,
    })
}

async fn ch_count(ch: &ClickHouse, sql: &str) -> Result<u64, PrivacyError> {
    ch.client()
        .query_raw(sql)
        .fetch_one::<u64>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))
}

/// Rows of a query that produces one JSON object per row (`formatRowNoNewline`).
async fn ch_json(ch: &ClickHouse, sql: &str) -> Result<Vec<Value>, PrivacyError> {
    let rows: Vec<String> = ch
        .client()
        .query_raw(sql)
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    rows.iter()
        .map(|r| serde_json::from_str(r).map_err(unavailable))
        .collect()
}

#[async_trait]
impl PrivacyHandler for AnalyticsPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(&self, cx: &PrivacyCtx, s: &C15Subject) -> Result<Vec<Finding>, PrivacyError> {
        authorize(cx)?;
        let Some(expanded) = self.expand(cx, s).await? else {
            return Ok(Vec::new());
        };
        let ids: Vec<Uuid> = expanded.person_ids.iter().copied().collect();
        let (link_ns, link_ids) = anonymous_pairs(&expanded);
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        let mut out = Vec::new();
        for (store, sql) in [
            (
                "analytics.person",
                "SELECT count(*) FROM analytics.person WHERE person_id = ANY($1)",
            ),
            (
                "analytics.account_member",
                "SELECT count(*) FROM analytics.account_member WHERE person_id = ANY($1)",
            ),
            (
                "analytics.person_merge",
                "SELECT count(*) FROM analytics.person_merge WHERE from_person = ANY($1) OR to_person = ANY($1)",
            ),
        ] {
            let n: i64 = sqlx::query_scalar(sql)
                .bind(&ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(store_error)?;
            out.push(finding(store, u64::try_from(n).unwrap_or(0)));
        }
        let links: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM analytics.identity_link WHERE person_id = ANY($1)
                OR (namespace, anonymous_id) IN (SELECT * FROM unnest($2::text[], $3::text[]))",
        )
        .bind(&ids)
        .bind(&link_ns)
        .bind(&link_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(store_error)?;
        out.push(finding(
            "analytics.identity_link",
            u64::try_from(links).unwrap_or(0),
        ));
        drop(tx);
        if let Some((ch, db)) = self.clickhouse().await? {
            let list = uuid_list(&expanded.person_ids);
            for table in ["events", "sessions", "experiment_exposures"] {
                let n = ch_count(
                    &ch,
                    &format!("SELECT count() FROM `{db}`.{table} WHERE person_id IN ({list})"),
                )
                .await?;
                out.push(finding(ch_store(table), n));
            }
            let consent = consent_records(&ch, &db, &anonymous_ids(&expanded)).await?;
            out.push(finding(ch_store("consent_records"), consent));
            if let Some(dim) = ch.databases().get("dim") {
                let (hmacs, keys) = self.crm_keys(
                    expanded
                        .emails
                        .iter()
                        .map(String::as_str)
                        .chain(s.emails.iter().map(String::as_str)),
                    &s.person_refs,
                );
                let rows = person_email_rows(&ch, dim, &hmacs, &keys, true).await?;
                out.push(finding("clickhouse:dim.person_email", rows));
            }
        }
        Ok(out)
    }

    async fn export(&self, cx: &PrivacyCtx, s: &C15Subject) -> Result<ExportBundle, PrivacyError> {
        authorize(cx)?;
        let mut bundle = ExportBundle::new(MODULE);
        let Some(expanded) = self.expand(cx, s).await? else {
            return Ok(bundle);
        };
        let ids: Vec<Uuid> = expanded.person_ids.iter().copied().collect();
        let (link_ns, link_ids) = anonymous_pairs(&expanded);
        let mut tx = Tx::begin(&self.service.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        let identity = |value: Value| ExportRow {
            acl: Some(identity_acl()),
            data: value,
        };
        for (store, sql, with_links) in [
            (
                "analytics.person",
                "SELECT to_jsonb(p) FROM analytics.person p WHERE person_id = ANY($1) ORDER BY person_id",
                false,
            ),
            (
                "analytics.identity_link",
                "SELECT to_jsonb(l) FROM analytics.identity_link l WHERE person_id = ANY($1)
                    OR (namespace, anonymous_id) IN (SELECT * FROM unnest($2::text[], $3::text[]))
                  ORDER BY namespace, anonymous_id",
                true,
            ),
            (
                "analytics.account_member",
                "SELECT to_jsonb(m) FROM analytics.account_member m WHERE person_id = ANY($1)
                  ORDER BY namespace, account_id",
                false,
            ),
            (
                "analytics.person_merge",
                "SELECT to_jsonb(m) FROM analytics.person_merge m
                  WHERE from_person = ANY($1) OR to_person = ANY($1) ORDER BY id",
                false,
            ),
        ] {
            let mut query = sqlx::query_scalar::<_, Value>(sql).bind(&ids);
            if with_links {
                query = query.bind(&link_ns).bind(&link_ids);
            }
            let rows = query.fetch_all(&mut *tx).await.map_err(store_error)?;
            bundle
                .sections
                .extend(section(store, rows.into_iter().map(identity).collect()));
        }
        drop(tx);
        let Some((ch, db)) = self.clickhouse().await? else {
            return Ok(bundle);
        };
        // Event, session, exposure and consent histories carry user, person and anonymous ids:
        // the same data class as the identity rows (ADR-0009, PA-FR-51).
        let plain = |value: Value| ExportRow {
            acl: Some(identity_acl()),
            data: value,
        };
        let list = uuid_list(&expanded.person_ids);
        let anon_list = anonymous_ids(&expanded)
            .iter()
            .map(|a| literal(a))
            .collect::<Vec<_>>()
            .join(",");
        let events = format!(
            "SELECT formatRowNoNewline('JSONEachRow', *) FROM (
               SELECT uuid, property_id, namespace, event, timestamp, received_at, source, environment,
                      anonymous_id, user_id, person_id, account_id, session_id, id_mode,
                      consent_analytics, host, path, url_query, referrer, utm_source, utm_medium,
                      utm_campaign, utm_term, utm_content, country, region, city, browser, os,
                      device_type, locale, app_version, toJSONString(properties) AS properties
                 FROM `{db}`.events WHERE person_id IN ({list})
                ORDER BY timestamp, uuid LIMIT 1 BY uuid LIMIT {})",
            EXPORT_EVENTS_MAX + 1
        );
        let mut event_rows = ch_json(&ch, &events).await?;
        let truncated = event_rows.len() > EXPORT_EVENTS_MAX;
        event_rows.truncate(EXPORT_EVENTS_MAX);
        if truncated {
            event_rows.push(serde_json::json!({
                "truncated": true,
                "limit": EXPORT_EVENTS_MAX,
                "note": "older or later events exist; ask for a narrower export",
            }));
        }
        bundle.sections.extend(section(
            &ch_store("events"),
            event_rows.into_iter().map(plain).collect(),
        ));
        let sessions = format!(
            "SELECT formatRowNoNewline('JSONEachRow', *) FROM (
               SELECT property_id, namespace, session_key, key_date, person_id, anonymous_id,
                      user_id, account_id, start, `end`, engaged_ms, pageviews, events, is_bounce,
                      is_engaged, entry_path, exit_path, entry_host, referrer_domain, utm_source,
                      utm_medium, utm_campaign, channel, country, device_type, browser, os,
                      consent_analytics
                 FROM `{db}`.sessions FINAL WHERE person_id IN ({list}) AND is_deleted = 0
                ORDER BY start, session_key)"
        );
        bundle.sections.extend(section(
            &ch_store("sessions"),
            ch_json(&ch, &sessions)
                .await?
                .into_iter()
                .map(plain)
                .collect(),
        ));
        let exposures = format!(
            "SELECT formatRowNoNewline('JSONEachRow', *) FROM (
               SELECT * FROM `{db}`.experiment_exposures WHERE person_id IN ({list})
                ORDER BY timestamp, uuid LIMIT 1 BY uuid)"
        );
        bundle.sections.extend(section(
            &ch_store("experiment_exposures"),
            ch_json(&ch, &exposures)
                .await?
                .into_iter()
                .map(plain)
                .collect(),
        ));
        if !anon_list.is_empty() {
            let consent = format!(
                "SELECT formatRowNoNewline('JSONEachRow', *) FROM (
                   SELECT * FROM `{db}`.consent_records WHERE anonymous_id IN ({anon_list})
                    ORDER BY timestamp)"
            );
            bundle.sections.extend(section(
                &ch_store("consent_records"),
                ch_json(&ch, &consent)
                    .await?
                    .into_iter()
                    .map(plain)
                    .collect(),
            ));
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &C15Subject,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        self.erase_subject(cx, s).await
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        self.expire_all(cx, cutoffs, &crate::ExpireProbe::default())
            .await
    }
}
