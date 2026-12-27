//! The privacy service's own C15 handler and registry entry (plan D11 "privacy").
//!
//! The service holds personal data itself: the identifiers an admin verified for each request,
//! the requests' notes and outcomes, consent records, and the free-text reasons of legal holds
//! and retention overrides. An erasure request therefore erases from the service too:
//!
//! * the `notes` and `outcome` of every request, and the reasons of holds and overrides, are
//!   redacted with the [`Redactor`];
//! * the identifiers of **earlier closed, completed or rejected** requests about the subject are
//!   scrubbed to keyed hashes (the same scrub as a completing erasure);
//! * open requests still need their identifiers and consent records are proof of consent
//!   (ADR-0019 section 2), so both are reported as `Retained`.
//!
//! The request being served (`cx.request`) is never touched: its subject is scrubbed when it
//! completes (plan D7). `expire` has nothing to do: the export and replay objects expire by
//! their buckets' lifecycle rules.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::error::PrivacyAdminError;
use crate::service::Privacy;

/// The module name of the entry.
pub const MODULE: &str = wrapt_privacy_api::MODULE;

/// Statuses in which a request still needs its subject's identifiers.
const OPEN: [&str; 4] = ["received", "verified", "in_progress", "failed"];

/// The privacy service's registry entry: every table of the `privacy` schema, the retention rules
/// of the objects it keeps, and its handler.
///
/// The free-text reasons of legal holds and retention overrides are written by admins and can
/// name people, so those tables are listed as staff data (and redacted by the handler); the
/// tombstones hold keyed hashes only and the sweep rows hold ids, rule keys and counts.
#[must_use]
pub fn privacy_entry(privacy: Privacy) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Staff,
            "Log, verify and answer data-subject requests, and show how each was answered",
            LegalBasis::LegalObligation,
            &["privacy.subject", "privacy.request", "privacy.request_task"],
        ))
        .category(CategoryUse::new(
            Category::Contact,
            "Keep the evidence of consent and notice (ADR-0019 section 4)",
            LegalBasis::LegalObligation,
            &["privacy.consent"],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record legal holds and retention overrides, with the admin's reason and who set them",
            LegalBasis::LegalObligation,
            &["privacy.legal_hold", "privacy.retention_override"],
        ))
        .not_personal(&["privacy.tombstone", "privacy.sweep"])
        .rule(
            RetentionRule::new(
                "privacy.sweep",
                Category::Work,
                "the history of the daily retention sweep, one row per module per run",
                Retention::Days(365),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("not an entity"),
        )
        .rule(
            RetentionRule::new(
                "privacy.export",
                Category::Contact,
                "assembled access-export documents (object storage)",
                Retention::Days(7),
                Enforcement::StorageLifecycle("exports bucket lifecycle and export_expires_at"),
            )
            .hold_exempt("the export holds a copy for the subject and belongs to no entity"),
        )
        .rule(
            RetentionRule::new(
                "privacy.replay",
                Category::Contact,
                "sealed erasure selectors for restore (object storage)",
                Retention::Days(40),
                Enforcement::StorageLifecycle(
                    "replay bucket lifecycle, longer than any backup (35 days)",
                ),
            )
            .hold_exempt("the record belongs to no entity"),
        )
        .rule(RetentionRule::new(
            "privacy.consent",
            Category::Contact,
            "consent and notice records",
            Retention::Described("life of processing + 3 years"),
            Enforcement::Pending("no consent writer yet"),
        ))
        .handler(Arc::new(OwnHandler { privacy }))
}

/// The handler behind [`privacy_entry`].
struct OwnHandler {
    privacy: Privacy,
}

fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn unavailable(error: impl Into<PrivacyAdminError>) -> PrivacyError {
    PrivacyError::from(error.into())
}

/// The identifiers a stored subject can be matched by: kind and normalized value.
fn keys(s: &SubjectIdentifiers) -> HashSet<(&'static str, String)> {
    s.hashable()
        .into_iter()
        .map(|(kind, value)| (kind.as_str(), value))
        .collect()
}

/// The references a consent record can carry: an email, a person reference or a visitor id.
fn consent_refs(s: &SubjectIdentifiers) -> Vec<String> {
    let n = s.normalized();
    let mut refs: Vec<String> = n
        .emails
        .into_iter()
        .chain(n.person_refs)
        .chain(n.visitor_ids)
        .map(|r| r.to_lowercase())
        .collect();
    refs.sort();
    refs.dedup();
    refs
}

/// An earlier request of a stored subject.
struct Earlier {
    id: Uuid,
    request_type: String,
    status: String,
    received_at: Timestamp,
    due_at: Timestamp,
    completed_at: Option<Timestamp>,
    subject_id: Uuid,
    stored: SubjectIdentifiers,
}

impl Earlier {
    fn is_open(&self) -> bool {
        OPEN.contains(&self.status.as_str())
    }
}

type EarlierRow = (
    Uuid,
    String,
    String,
    Timestamp,
    Timestamp,
    Option<Timestamp>,
    Uuid,
    Value,
);

impl OwnHandler {
    fn check(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
        if cx.ctx.principal().is_system() {
            Ok(())
        } else {
            Err(PrivacyError::Forbidden)
        }
    }

    /// Requests other than the current one whose (unscrubbed) subject shares an identifier with
    /// `s`.
    async fn earlier(
        tx: &mut wrapt_db::Tx,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Earlier>, PrivacyError> {
        let wanted = keys(s);
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let rows: Vec<EarlierRow> = sqlx::query_as(
            "SELECT r.id, r.type, r.status, r.received_at, r.due_at, r.completed_at, \
                    r.subject_id, s.identifiers \
             FROM privacy.request r JOIN privacy.subject s ON s.id = r.subject_id \
             WHERE s.scrubbed_at IS NULL AND ($1::uuid IS NULL OR r.id <> $1) \
             ORDER BY r.id",
        )
        .bind(cx.request)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut out = Vec::new();
        for (id, request_type, status, received_at, due_at, completed_at, subject_id, value) in rows
        {
            let Ok(stored) = serde_json::from_value::<SubjectIdentifiers>(value) else {
                continue;
            };
            if keys(&stored).is_disjoint(&wanted) {
                continue;
            }
            out.push(Earlier {
                id,
                request_type,
                status,
                received_at,
                due_at,
                completed_at,
                subject_id,
                stored,
            });
        }
        Ok(out)
    }

    /// Requests (other than the current one) whose notes or outcome hold an identifier.
    async fn text_rows(
        tx: &mut wrapt_db::Tx,
        cx: &PrivacyCtx,
        redactor: &Redactor,
        lock: bool,
    ) -> Result<Vec<(Uuid, Option<String>, Option<String>)>, PrivacyError> {
        let patterns = redactor.like_patterns();
        if patterns.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT id, notes, outcome FROM privacy.request \
             WHERE (notes ILIKE ANY($1) OR outcome ILIKE ANY($1)) \
             AND ($2::uuid IS NULL OR id <> $2) ORDER BY id{}",
            if lock { " FOR UPDATE" } else { "" }
        );
        let rows: Vec<(Uuid, Option<String>, Option<String>)> = sqlx::query_as(AssertSqlSafe(sql))
            .bind(&patterns)
            .bind(cx.request)
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .filter(|(_, notes, outcome)| {
                notes.as_deref().is_some_and(|t| redactor.matches(t))
                    || outcome.as_deref().is_some_and(|t| redactor.matches(t))
            })
            .collect())
    }

    async fn consent_count(
        tx: &mut wrapt_db::Tx,
        s: &SubjectIdentifiers,
    ) -> Result<u64, PrivacyError> {
        let refs = consent_refs(s);
        if refs.is_empty() {
            return Ok(0);
        }
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM privacy.consent WHERE lower(subject_ref) = ANY($1)",
        )
        .bind(&refs)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// Hold and override reasons that hold an identifier: `(table, id column value, text)`.
    async fn reason_rows(
        tx: &mut wrapt_db::Tx,
        redactor: &Redactor,
        lock: bool,
    ) -> Result<ReasonRows, PrivacyError> {
        let patterns = redactor.like_patterns();
        if patterns.is_empty() {
            return Ok(ReasonRows::default());
        }
        let suffix = if lock { " FOR UPDATE" } else { "" };
        let holds: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT id, reason, release_reason FROM privacy.legal_hold \
             WHERE reason ILIKE ANY($1) OR release_reason ILIKE ANY($1) ORDER BY id{suffix}"
        )))
        .bind(&patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let overrides: Vec<(String, String)> = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT rule, reason FROM privacy.retention_override \
             WHERE reason ILIKE ANY($1) ORDER BY rule{suffix}"
        )))
        .bind(&patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(ReasonRows {
            holds: holds
                .into_iter()
                .filter(|(_, reason, release)| {
                    redactor.matches(reason)
                        || release.as_deref().is_some_and(|t| redactor.matches(t))
                })
                .collect(),
            overrides: overrides
                .into_iter()
                .filter(|(_, reason)| redactor.matches(reason))
                .collect(),
        })
    }
}

#[derive(Default)]
struct ReasonRows {
    holds: Vec<(Uuid, String, Option<String>)>,
    overrides: Vec<(String, String)>,
}

#[async_trait]
impl PrivacyHandler for OwnHandler {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        Self::check(cx)?;
        let redactor = Redactor::new(&s.normalized())?;
        let mut tx = self
            .privacy
            .begin(&cx.ctx)
            .await
            .map_err(PrivacyError::from)?;
        let earlier = Self::earlier(&mut tx, cx, s).await?;
        let text = Self::text_rows(&mut tx, cx, &redactor, false).await?;
        let reasons = Self::reason_rows(&mut tx, &redactor, false).await?;
        let consents = Self::consent_count(&mut tx, s).await?;
        let mut out = Vec::new();
        let mut push = |store: &str, relation: &str, count: u64| {
            if count > 0 {
                out.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count,
                });
            }
        };
        push("privacy.subject", "subject", len(earlier.len()));
        push("privacy.request", "subject", len(earlier.len()));
        push("privacy.request", "text", len(text.len()));
        push("privacy.legal_hold", "text", len(reasons.holds.len()));
        push(
            "privacy.retention_override",
            "text",
            len(reasons.overrides.len()),
        );
        push("privacy.consent", "subject_ref", consents);
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        Self::check(cx)?;
        let mut tx = self
            .privacy
            .begin(&cx.ctx)
            .await
            .map_err(PrivacyError::from)?;
        let earlier = Self::earlier(&mut tx, cx, s).await?;
        let mut bundle = ExportBundle::new(MODULE);
        if !earlier.is_empty() {
            bundle.sections.push(ExportSection {
                store: "privacy.request".to_owned(),
                rows: earlier
                    .iter()
                    .map(|r| ExportRow {
                        acl: None,
                        data: json!({
                            "request_id": r.id.to_string(),
                            "type": r.request_type,
                            "status": r.status,
                            "received_at": r.received_at,
                            "due_at": r.due_at,
                            "completed_at": r.completed_at,
                        }),
                    })
                    .collect(),
            });
        }
        let refs = consent_refs(s);
        if !refs.is_empty() {
            #[allow(clippy::type_complexity)]
            let rows: Vec<(Uuid, String, String, String, Value, Timestamp)> = sqlx::query_as(
                "SELECT id, purpose, state, source, evidence, recorded_at \
                 FROM privacy.consent WHERE lower(subject_ref) = ANY($1) \
                 ORDER BY recorded_at, id",
            )
            .bind(&refs)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            if !rows.is_empty() {
                bundle.sections.push(ExportSection {
                    store: "privacy.consent".to_owned(),
                    rows: rows
                        .into_iter()
                        .map(
                            |(id, purpose, state, source, evidence, recorded_at)| ExportRow {
                                acl: None,
                                data: json!({
                                    "consent_id": id.to_string(),
                                    "purpose": purpose,
                                    "state": state,
                                    "source": source,
                                    "evidence": evidence,
                                    "recorded_at": recorded_at,
                                }),
                            },
                        )
                        .collect(),
                });
            }
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        Self::check(cx)?;
        let redactor = Redactor::new(&s.normalized())?;
        let mut report = EraseReport::new();
        let mut tx = self
            .privacy
            .begin(&cx.ctx)
            .await
            .map_err(PrivacyError::from)?;
        let now = cx.ctx.now();

        // Free text: request notes and outcomes, hold and override reasons.
        let mut redacted_requests = 0;
        for (id, notes, outcome) in Self::text_rows(&mut tx, cx, &redactor, true).await? {
            let notes = notes.map(|t| redactor.redact(&t).unwrap_or(t));
            let outcome = outcome.map(|t| redactor.redact(&t).unwrap_or(t));
            sqlx::query(
                "UPDATE privacy.request SET notes = $2, outcome = $3, updated_at = $4 \
                 WHERE id = $1",
            )
            .bind(id)
            .bind(notes)
            .bind(outcome)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            redacted_requests += 1;
        }
        report.add("privacy.request", EraseAction::Redacted, redacted_requests);
        let reasons = Self::reason_rows(&mut tx, &redactor, true).await?;
        let holds = len(reasons.holds.len());
        for (id, reason, release) in reasons.holds {
            let reason = redactor.redact(&reason).unwrap_or(reason);
            let release = release.map(|t| redactor.redact(&t).unwrap_or(t));
            sqlx::query(
                "UPDATE privacy.legal_hold SET reason = $2, release_reason = $3 WHERE id = $1",
            )
            .bind(id)
            .bind(reason)
            .bind(release)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        report.add("privacy.legal_hold", EraseAction::Redacted, holds);
        let overrides = len(reasons.overrides.len());
        for (rule, reason) in reasons.overrides {
            let reason = redactor.redact(&reason).unwrap_or(reason);
            sqlx::query("UPDATE privacy.retention_override SET reason = $2 WHERE rule = $1")
                .bind(rule)
                .bind(reason)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
        report.add(
            "privacy.retention_override",
            EraseAction::Redacted,
            overrides,
        );

        // Earlier requests about the subject: finished ones lose their identifiers, open ones
        // still need them.
        let mut scrubbed = 0;
        let mut open = 0;
        for request in Self::earlier(&mut tx, cx, s).await? {
            if request.is_open() {
                open += 1;
                continue;
            }
            sqlx::query(
                "UPDATE privacy.subject SET identifiers = $2, scrubbed_at = $3, updated_at = $3 \
                 WHERE id = $1 AND scrubbed_at IS NULL",
            )
            .bind(request.subject_id)
            .bind(self.privacy.scrubbed_identifiers(&request.stored))
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            scrubbed += 1;
        }
        report.add("privacy.subject", EraseAction::Pseudonymized, scrubbed);
        if open > 0 {
            report.add(
                "privacy.request",
                EraseAction::Retained {
                    reason: "an open request still needs its identifiers".to_owned(),
                },
                open,
            );
        }
        let consents = Self::consent_count(&mut tx, s).await?;
        if consents > 0 {
            report.add(
                "privacy.consent",
                EraseAction::Retained {
                    reason: "proof of consent (ADR-0019 section 2)".to_owned(),
                },
                consents,
            );
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        _cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        Self::check(cx)?;
        // Exports and replay records expire by their buckets' lifecycle rules.
        Ok(ExpireReport::new())
    }
}
