//! The A/B tests C15 privacy handler and registry entry (ADR-0019, ADR-0071 section 6, PRD-08
//! section 11, plan D26).
//!
//! **What the module holds about a person.** Postgres: the registry (`experiments.*`) holds user
//! references only (owners, approvers, deciders), which are staff accounts handled by the
//! identity module, and text about the work; snapshots are aggregates and stay. ClickHouse:
//! `experiments.exposures_first` holds one aggregated row per experiment, phase, unit type,
//! namespace and unit (a visitor id, a product user id or an account id) with the first
//! exposure time and variant. Only that table is personal data of a visitor or user.
//!
//! **Subject mapping.** The module holds no ClickHouse client and no identity graph; it uses two
//! ports:
//!
//! * `visitor_ids` of the subject are erased directly: unit type `visitor`, in every namespace;
//! * `emails`, `person_refs` and `user_ids` go through [`SubjectExpander`] (DT3b's
//!   `IdentityService::expand_subject` in the composition root), which returns the product user
//!   ids (unit type `user`) and the anonymous ids linked to the person (unit type `visitor`),
//!   per namespace;
//! * account ids are company identifiers, not the person's: they are not erased.
//!
//! **Never complete for what cannot be expanded (B3).** A subject with emails, person refs or
//! user ids needs the expander. If it fails, `find`, `export` and `erase` return
//! [`PrivacyError::Unavailable`] (the privacy job retries; the request stays pending) unless no
//! exposure can exist: the table is empty or ClickHouse is not configured
//! ([`ExposureSubjects::namespaces`] is empty).
//!
//! **Replays.** `exposures_first` is fed only by the raw exposure view, which drops erased
//! subjects; nothing else writes to the table, and this handler only deletes from it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_ab_api::AbError;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::SCHEMA;

/// The module name of the entry.
pub const MODULE: &str = "ab";
/// The ClickHouse table, as a store name of the registry, findings and reports.
const STORE: &str = "clickhouse:experiments.exposures_first";
/// The retention rule of the table.
const RULE_EXPOSURES: &str = "ab.exposures_first";
/// The retention rule of the result snapshots of finished experiments.
pub const RULE_SNAPSHOT: &str = "ab.result_snapshot";
/// The retention rule of the superseded compiled payload versions.
pub const RULE_PAYLOAD: &str = "ab.payload";
/// Rows deleted per statement (one short transaction) by the history rules.
const EXPIRE_BATCH: i64 = 5_000;
/// The most statements one rule runs per sweep; the rest waits for the next one.
const EXPIRE_ROUNDS: usize = 20;
/// Rows per export section, so one subject cannot exhaust memory.
const EXPORT_MAX: usize = 100_000;

/// Which units of `exposures_first` to touch: the ids of one unit type, in one namespace or (for
/// `None`) in every namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitSelector {
    /// `visitor`, `user` or `account`.
    pub unit_type: String,
    /// The identity namespace, or `None` for all.
    pub namespace: Option<String>,
    /// The unit ids.
    pub unit_ids: BTreeSet<String>,
}

/// One aggregated row of `exposures_first`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExposureRow {
    /// The experiment, `AB-n`.
    pub experiment_key: String,
    /// The phase.
    pub phase: u16,
    /// `visitor`, `user` or `account`.
    pub unit_type: String,
    /// The identity namespace.
    pub namespace: String,
    /// The unit id.
    pub unit_id: String,
    /// The first exposure.
    pub first_exposure_at: Timestamp,
    /// The variant of the first exposure.
    pub variant: String,
}

/// The exposure store as the privacy handler uses it (implemented over ClickHouse in the
/// composition root; the module holds no client).
#[async_trait]
pub trait ExposureSubjects: Send + Sync {
    /// The identity namespaces that have rows. Empty when the table is empty or ClickHouse is
    /// not configured: no exposure can exist.
    ///
    /// # Errors
    /// `Unavailable` when the store cannot be read.
    async fn namespaces(&self) -> Result<BTreeSet<String>, AbError>;

    /// The rows of these units, one per experiment, phase and unit.
    ///
    /// # Errors
    /// `Unavailable` when the store cannot be read.
    async fn find(&self, units: &[UnitSelector]) -> Result<Vec<ExposureRow>, AbError>;

    /// Deletes the rows of these units and returns how many (as `find` counts them).
    ///
    /// # Errors
    /// `Unavailable` when the store cannot be written.
    async fn erase(&self, units: &[UnitSelector]) -> Result<u64, AbError>;
}

struct NoSubjects;

#[async_trait]
impl ExposureSubjects for NoSubjects {
    async fn namespaces(&self) -> Result<BTreeSet<String>, AbError> {
        Ok(BTreeSet::new())
    }
    async fn find(&self, _: &[UnitSelector]) -> Result<Vec<ExposureRow>, AbError> {
        Ok(Vec::new())
    }
    async fn erase(&self, _: &[UnitSelector]) -> Result<u64, AbError> {
        Ok(0)
    }
}

impl dyn ExposureSubjects {
    /// The store when ClickHouse is not configured: no exposure can exist.
    #[must_use]
    pub fn unavailable() -> Arc<dyn ExposureSubjects> {
        Arc::new(NoSubjects)
    }
}

/// The identifiers handed to the expander.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubjectKeys {
    /// Email addresses.
    pub emails: Vec<String>,
    /// CRM person references (`P-n`).
    pub person_refs: Vec<String>,
    /// Wrapt user ids, hyphenated lower case.
    pub user_ids: Vec<String>,
    /// The identity namespaces in which exposures exist: the user ids are tried in each.
    pub namespaces: BTreeSet<String>,
}

/// What the expander found, per identity namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpandedKeys {
    /// Product user ids.
    pub user_ids: BTreeMap<String, BTreeSet<String>>,
    /// Anonymous (visitor) ids.
    pub anonymous_ids: BTreeMap<String, BTreeSet<String>>,
}

/// Expands a person to every id the experiments could know them by (DT3b's identity graph).
#[async_trait]
pub trait SubjectExpander: Send + Sync {
    /// Everything the identity graph holds for the subject. The context is the privacy system
    /// context.
    ///
    /// # Errors
    /// `Unavailable` when the identity graph cannot be walked.
    async fn expand(&self, cx: &Ctx, subject: &SubjectKeys) -> Result<ExpandedKeys, AbError>;
}

struct NoExpander;

#[async_trait]
impl SubjectExpander for NoExpander {
    async fn expand(&self, _: &Ctx, _: &SubjectKeys) -> Result<ExpandedKeys, AbError> {
        Err(AbError::Unavailable)
    }
}

impl dyn SubjectExpander {
    /// The expander before it is wired: every expansion fails, so an erasure of a person stays
    /// pending while exposures exist.
    #[must_use]
    pub fn unavailable() -> Arc<dyn SubjectExpander> {
        Arc::new(NoExpander)
    }
}

/// The registry entry of the `ab` module: every table of the `experiments` schema, the exposure
/// table in ClickHouse, the retention rule and the handler.
#[must_use]
///
/// `snapshot_days` and `payload_days` are the platform's retention settings for the two history
/// rules (0 keeps).
pub fn privacy_entry(
    handler: Arc<AbPrivacy>,
    snapshot_days: u32,
    payload_days: u32,
) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Work,
            "Run A/B tests and feature flags: experiments with their hypothesis, variants, metrics, phases, decisions and alerts, flags with their rules per environment and change history, saved audiences, and the owner, approver and decider as user references",
            LegalBasis::LegitimateInterest,
            &[
                "experiments.experiment",
                "experiments.variant",
                "experiments.experiment_metric",
                "experiments.phase",
                "experiments.replan",
                "experiments.dependency",
                "experiments.decision",
                "experiments.alert",
                "experiments.audience",
                "experiments.flag",
                "experiments.flag_environment",
                "experiments.flag_rule",
                "experiments.flag_change",
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Replay an agent's write tool call and remember which proposals were applied",
            LegalBasis::LegitimateInterest,
            &["experiments.tool_request", "experiments.apply_ledger"],
        ))
        .category(CategoryUse::new(
            Category::AnalyticsPseudonymous,
            "Count the units each experiment exposed to each variant: the first exposure per visitor, user or account, keyed by their pseudonymous ids (consent, or legitimate interest where a property's policy is exempt, ADR-0068)",
            LegalBasis::Consent,
            &[STORE],
        ))
        .not_personal(&[
            // Aggregates: counts and statistics per arm, never a unit.
            "experiments.result_snapshot",
            // Configuration and compiled artefacts.
            "experiments.layer",
            "experiments.layer_allocation",
            "experiments.attribute",
            "experiments.sdk_client",
            "experiments.payload",
            // The lease of a payload publication: a client key, a holder id and times.
            "experiments.publish_claim",
            "experiments.property_aa",
            "experiments.processed_event",
            "experiments.purge_fence",
        ])
        .rule(RetentionRule::new(
            RULE_EXPOSURES,
            Category::AnalyticsPseudonymous,
            "first exposures per unit, after the first exposure (the analytics retention)",
            Retention::Months(25),
            Enforcement::StorageLifecycle("ClickHouse TTL clause of experiments.exposures_first"),
        ))
        .rule(
            RetentionRule::new(
                "ab.tool_request",
                Category::Staff,
                "stored results of agent write tool calls",
                Retention::Days(30),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("a replay ledger, not evidence about any experiment"),
        )
        .rule(RetentionRule::new(
            RULE_SNAPSHOT,
            Category::Work,
            "result snapshots of finished experiments, after they were computed; decision-grade, final and decision-referenced snapshots and the newest per phase and kind stay, and so does every snapshot of a held experiment",
            // `0` days keeps them: a `Days(0)` default would cut at `now`.
            Retention::days_or_keep(snapshot_days),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                RULE_PAYLOAD,
                Category::Work,
                "compiled payload versions that are not the latest of their SDK client, after they were compiled",
                Retention::days_or_keep(payload_days),
                Enforcement::Sweeper,
            )
            .hold_exempt(
                "a compiled configuration of an SDK client (a property and an environment), which is not an entity: no hold can name it, and the experiments and flags it was compiled from keep their own history",
            ),
        )
        .handler(handler)
}

/// The A/B tests side of the C15 operations.
#[derive(Clone)]
pub struct AbPrivacy {
    db: Db,
    subjects: Arc<dyn ExposureSubjects>,
    expander: Arc<dyn SubjectExpander>,
}

impl std::fmt::Debug for AbPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name identifiers, so it is not repeated to the caller.
    tracing::error!(error = %error, "ab privacy store error");
    PrivacyError::Unavailable("the experiment exposure store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn selectors(visitors: &BTreeSet<String>, expanded: Option<ExpandedKeys>) -> Vec<UnitSelector> {
    let mut out = Vec::new();
    if !visitors.is_empty() {
        out.push(UnitSelector {
            unit_type: "visitor".to_owned(),
            namespace: None,
            unit_ids: visitors.clone(),
        });
    }
    if let Some(expanded) = expanded {
        for (unit_type, by_namespace) in [
            ("visitor", expanded.anonymous_ids),
            ("user", expanded.user_ids),
        ] {
            for (namespace, unit_ids) in by_namespace {
                if !unit_ids.is_empty() {
                    out.push(UnitSelector {
                        unit_type: unit_type.to_owned(),
                        namespace: Some(namespace),
                        unit_ids,
                    });
                }
            }
        }
    }
    out
}

impl AbPrivacy {
    /// A handler over the registry database and the two ports.
    #[must_use]
    pub fn new(
        db: Db,
        subjects: Arc<dyn ExposureSubjects>,
        expander: Arc<dyn SubjectExpander>,
    ) -> Self {
        Self {
            db,
            subjects,
            expander,
        }
    }

    /// The units to look at for this subject. Empty when none can exist.
    async fn units(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<UnitSelector>, PrivacyError> {
        authorize(cx)?;
        let visitors: BTreeSet<String> = s
            .visitor_ids
            .iter()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .collect();
        let mut keys = SubjectKeys {
            emails: s.emails.clone(),
            person_refs: s.person_refs.clone(),
            user_ids: s
                .user_ids
                .iter()
                .map(|u| u.hyphenated().to_string())
                .collect(),
            namespaces: BTreeSet::new(),
        };
        if keys.emails.is_empty() && keys.person_refs.is_empty() && keys.user_ids.is_empty() {
            return Ok(selectors(&visitors, None));
        }
        // No exposure can exist: nothing to expand for (ClickHouse unset, or an empty table).
        keys.namespaces = self.subjects.namespaces().await.map_err(unavailable)?;
        if keys.namespaces.is_empty() {
            return Ok(selectors(&visitors, None));
        }
        let expanded = self
            .expander
            .expand(&cx.ctx, &keys)
            .await
            .map_err(unavailable)?;
        Ok(selectors(&visitors, Some(expanded)))
    }

    async fn rows(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<ExposureRow>, PrivacyError> {
        let units = self.units(cx, s).await?;
        if units.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows = self.subjects.find(&units).await.map_err(unavailable)?;
        rows.sort_by(|a, b| {
            (
                &a.experiment_key,
                a.phase,
                &a.unit_type,
                &a.namespace,
                &a.unit_id,
            )
                .cmp(&(
                    &b.experiment_key,
                    b.phase,
                    &b.unit_type,
                    &b.namespace,
                    &b.unit_id,
                ))
        });
        Ok(rows)
    }

    /// Titles of the experiments by key, from the module's own table; unknown keys are absent.
    async fn titles(
        &self,
        cx: &PrivacyCtx,
        keys: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, String>, PrivacyError> {
        let numbers: Vec<i64> = keys
            .iter()
            .filter_map(|k| k.strip_prefix("AB-")?.parse().ok())
            .collect();
        if numbers.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT number, title FROM experiments.experiment WHERE number = ANY($1)",
        )
        .bind(&numbers)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(|(n, title)| (format!("AB-{n}"), title))
            .collect())
    }
}

fn acl() -> RowAcl {
    RowAcl {
        visibility: RowVisibility::Org,
        principals: Vec::new(),
        data_classes: vec![DataClass::AnalyticsPii],
        entity_id: None,
    }
}

#[async_trait]
impl PrivacyHandler for AbPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for row in self.rows(cx, s).await? {
            *counts.entry(row.unit_type).or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .map(|(relation, count)| Finding {
                store: STORE.to_owned(),
                relation,
                count,
            })
            .collect())
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut rows = self.rows(cx, s).await?;
        let mut bundle = ExportBundle::new(MODULE);
        rows.truncate(EXPORT_MAX);
        if rows.is_empty() {
            return Ok(bundle);
        }
        let keys: BTreeSet<&str> = rows.iter().map(|r| r.experiment_key.as_str()).collect();
        let titles = self.titles(cx, &keys).await?;
        let rows = rows
            .iter()
            .map(|r| ExportRow {
                acl: Some(acl()),
                data: json!({
                    "unit_type": r.unit_type,
                    "namespace": r.namespace,
                    "unit_id": r.unit_id,
                    "experiment_key": r.experiment_key,
                    "experiment_title": titles.get(&r.experiment_key),
                    "phase": r.phase,
                    "first_exposure_at": r.first_exposure_at.to_string(),
                    "variant": r.variant,
                }),
            })
            .collect();
        bundle.sections.push(ExportSection {
            store: STORE.to_owned(),
            rows,
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        // Both modes delete: the rows are keyed by the subject's own pseudonymous ids.
        let units = self.units(cx, s).await?;
        let mut report = EraseReport::new();
        if units.is_empty() {
            return Ok(report);
        }
        let deleted = self.subjects.erase(&units).await.map_err(unavailable)?;
        report.add(STORE, EraseAction::Deleted, deleted);
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        // The exposure table's TTL enforces its own retention; the sweeper rules are the two
        // Postgres histories.
        authorize(cx)?;
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(RULE_SNAPSHOT) {
            let held: Vec<Uuid> = cutoffs.holds.iter().collect();
            let deleted = self.expire_snapshots(cx, before, &held).await?;
            report.add(RULE_SNAPSHOT, "experiments.result_snapshot", deleted);
        }
        if let Some(before) = cutoffs.cutoff(RULE_PAYLOAD) {
            let deleted = self.expire_payloads(cx, before).await?;
            report.add(RULE_PAYLOAD, "experiments.payload", deleted);
        }
        Ok(report)
    }
}

impl AbPrivacy {
    /// Runs `sql` (`$1` cutoff, `$2` batch size and, when `held` is given, `$3` held entity ids)
    /// in short transactions until a batch deletes fewer rows than the batch size or
    /// [`EXPIRE_ROUNDS`] ran; returns the total.
    async fn delete_in_batches(
        &self,
        cx: &PrivacyCtx,
        sql: &'static str,
        before: Timestamp,
        held: Option<&[Uuid]>,
    ) -> Result<u64, PrivacyError> {
        let mut total = 0_u64;
        for _ in 0..EXPIRE_ROUNDS {
            // Retention is not fenced: it keeps running while the plugin is off (`fence-ok`).
            let mut tx = Tx::begin(&self.db, SCHEMA, &cx.ctx)
                .await
                .map_err(unavailable)?;
            let query = sqlx::query(sql).bind(before).bind(EXPIRE_BATCH);
            let done = match held {
                Some(held) => query.bind(held),
                None => query,
            }
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += done;
            if done < u64::try_from(EXPIRE_BATCH).unwrap_or(u64::MAX) {
                break;
            }
        }
        Ok(total)
    }

    /// `ab.result_snapshot`: snapshots computed before `before` of experiments that stopped
    /// before it, except the ones that are kept.
    ///
    /// Finished means `stopped_at` is set and the experiment is stopped, decided or archived: no
    /// path clears `stopped_at` or runs a stopped experiment again (`do_start` sets `running`
    /// only from an approved draft), and an imported experiment is stopped or decided with its
    /// `stopped_at`. Kept: decision-grade snapshots (the flag and the kinds `decision_grade` and
    /// `final`), the ones a decision names (foreign keys without a cascade), the newest of each
    /// phase and kind (so the results page, the "latest" look and the final run still have
    /// their snapshot) and every snapshot of a held experiment (a hold stores the experiment's
    /// entity id, which is `experiment.id`).
    async fn expire_snapshots(
        &self,
        cx: &PrivacyCtx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, PrivacyError> {
        self.delete_in_batches(
            cx,
            "DELETE FROM experiments.result_snapshot WHERE id IN ( \
                 SELECT s.id FROM experiments.result_snapshot s \
                 WHERE s.computed_at < $1 \
                   AND NOT s.decision_grade AND s.kind NOT IN ('decision_grade', 'final') \
                   AND s.experiment_id <> ALL($3) \
                   AND EXISTS (SELECT 1 FROM experiments.experiment e \
                               WHERE e.id = s.experiment_id AND e.stopped_at IS NOT NULL \
                                 AND e.stopped_at < $1 \
                                 AND e.status IN ('stopped', 'decided', 'archived')) \
                   AND NOT EXISTS (SELECT 1 FROM experiments.decision d \
                                   WHERE d.decision_grade_snapshot_id = s.id \
                                      OR d.latest_snapshot_id = s.id) \
                   AND EXISTS (SELECT 1 FROM experiments.result_snapshot n \
                               WHERE n.experiment_id = s.experiment_id \
                                 AND n.phase = s.phase AND n.kind = s.kind \
                                 AND (n.computed_at, n.id) > (s.computed_at, s.id)) \
                 ORDER BY s.computed_at, s.id LIMIT $2 FOR UPDATE OF s SKIP LOCKED)",
            before,
            Some(held),
        )
        .await
    }

    /// `ab.payload`: versions compiled before `before` that are not the latest of their client.
    /// Nothing else names a version: the publish job and the compiler read the newest row, and
    /// `publish_claim.version` is a number without a key. A request for a deleted version
    /// through `{client_key}/{version}.json` answers like an unknown version. A payload belongs
    /// to an SDK client (a property and an environment), not to an entity, so no hold names it.
    async fn expire_payloads(
        &self,
        cx: &PrivacyCtx,
        before: Timestamp,
    ) -> Result<u64, PrivacyError> {
        self.delete_in_batches(
            cx,
            "DELETE FROM experiments.payload p USING ( \
                 SELECT o.client_id, o.version FROM experiments.payload o \
                 WHERE o.created_at < $1 \
                   AND EXISTS (SELECT 1 FROM experiments.payload n \
                               WHERE n.client_id = o.client_id AND n.version > o.version) \
                 ORDER BY o.created_at, o.client_id, o.version LIMIT $2 \
                 FOR UPDATE OF o SKIP LOCKED) d \
             WHERE p.client_id = d.client_id AND p.version = d.version",
            before,
            None,
        )
        .await
    }
}
