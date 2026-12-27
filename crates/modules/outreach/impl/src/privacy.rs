//! The Outreach C15 registry entry and handler (ADR-0019, ADR-0110 section 7).
//!
//! * **Contact records.** A send request keeps recipients and subject (never a body after the
//!   send) for the sender's Sent list; a draft keeps the same for the on-behalf-of person while
//!   it waits. Both are keyed by the user id of a staff account.
//! * **Erase.** The subject's own rows (as sender or as the person a draft is for) are deleted.
//!   The subject's address, name and person key inside other people's rows (recipients, subject,
//!   draft text, source references) are replaced by `[erased]` through the platform `Redactor`.
//!   A row under legal hold (its id, or the graph entity of its source, is in the holds: holds
//!   name graph entities, and a send request is held through what it was sent from) is kept as it is and reported `Retained`.
//! * **Expire.** `outreach.send_request` (24 months) deletes old send requests; `outreach.draft`
//!   (90 days after it closed) deletes closed drafts. Held rows are never deleted.
//! * `apply_ledger` holds proposal ids and the id of the send request: no person, no text.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_db::{Db, Tx};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::{SCHEMA, fence};

/// The module name in the privacy registry.
pub const PRIVACY_MODULE: &str = wrapt_outreach_api::MODULE;

const SEND_REQUEST: &str = "outreach.send_request";
const DRAFT: &str = "outreach.draft";
const LEDGER: &str = "outreach.apply_ledger";
const PROCESSED: &str = "outreach.processed_event";
const PURGE_FENCE: &str = "outreach.purge_fence";

/// The sweeper rule of send requests: 24 months, configurable by the registry's override.
pub const SEND_REQUEST_RULE: &str = "outreach.send_request";
/// The sweeper rule of closed drafts: 90 days after they closed.
pub const DRAFT_RULE: &str = "outreach.draft";

/// The registry entry: every table of the `outreach` schema, the rules and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<OutreachPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(PRIVACY_MODULE)
        .category(CategoryUse::new(
            Category::Contact,
            "Log the mail a person sent from their own Gmail (recipients, subject, status, what it was written from; the body is not kept after the send) and hold an agent's draft for the person it is for until they send or reject it",
            LegalBasis::LegitimateInterest,
            &[SEND_REQUEST, DRAFT],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Remember which proposals were applied: ids and the stored result of each application",
            LegalBasis::LegitimateInterest,
            &[LEDGER],
        ))
        .not_personal(&[
            // Consumer bookkeeping: event ids only.
            PROCESSED,
            // The purge fence: one row, a timestamp.
            PURGE_FENCE,
        ])
        .rule(RetentionRule::new(
            SEND_REQUEST_RULE,
            Category::Contact,
            "send requests (recipients and subject), after they were made",
            Retention::Months(24),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            DRAFT_RULE,
            Category::Contact,
            "sent, rejected and expired drafts (recipients and subject), after they closed",
            Retention::Days(90),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

/// The Outreach privacy handler.
pub struct OutreachPrivacy {
    db: Db,
}

impl std::fmt::Debug for OutreachPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutreachPrivacy").finish_non_exhaustive()
    }
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // The cause is logged; it can name row content, so it is not repeated to the caller.
    tracing::error!(error = %error, "outreach privacy store error");
    PrivacyError::Unavailable("the outreach store is unavailable".to_owned())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

impl OutreachPrivacy {
    /// The handler over the application pool.
    #[must_use]
    pub const fn new(db: Db) -> Self {
        Self { db }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)?;
        // C15 erasure and retention expiry are exempt from the purge fence: personal data stays
        // erasable and expirable while a failed purge leaves the plugin in maintenance.
        fence::exempt(&mut tx).await.map_err(unavailable)?;
        Ok(tx)
    }
}

fn user_ids(s: &SubjectIdentifiers) -> Vec<Uuid> {
    s.user_ids.clone()
}

/// The subject's identifiers as redaction needles; `None` when the subject has none (a staff
/// subject known only by user id).
fn needles(s: &SubjectIdentifiers) -> Result<Option<(Redactor, Vec<String>)>, PrivacyError> {
    let redactor = Redactor::new(&s.normalized())?;
    if redactor.is_empty() {
        return Ok(None);
    }
    let patterns = redactor.like_patterns();
    Ok(Some((redactor, patterns)))
}

fn strings_json(values: &[String]) -> serde_json::Value {
    json!(values)
}

fn json_strings(value: &serde_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// One row of either table as the columns that can name a person.
struct Text {
    id: Uuid,
    to: Vec<String>,
    cc: Vec<String>,
    subject: String,
    body: Option<String>,
    refs: serde_json::Value,
    source_ref: Option<String>,
}

impl Text {
    /// Redacts the subject; true when anything changed.
    fn redact(&mut self, r: &Redactor) -> bool {
        let mut changed = false;
        for list in [&mut self.to, &mut self.cc] {
            let mut v = strings_json(list);
            if r.redact_json(&mut v) {
                *list = json_strings(&v);
                changed = true;
            }
        }
        for text in [
            Some(&mut self.subject),
            self.body.as_mut(),
            self.source_ref.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(new) = r.redact(text) {
                *text = new;
                changed = true;
            }
        }
        changed |= r.redact_json(&mut self.refs);
        changed
    }
}

const CANDIDATES: &str = "(to_addrs::text ILIKE ANY($1) OR cc_addrs::text ILIKE ANY($1) \
     OR subject ILIKE ANY($1) OR coalesce(body_md, '') ILIKE ANY($1) \
     OR subject_refs::text ILIKE ANY($1) OR coalesce(source_ref, '') ILIKE ANY($1))";

fn text_row(r: &sqlx::postgres::PgRow) -> Result<Text, PrivacyError> {
    Ok(Text {
        id: r.try_get("id").map_err(unavailable)?,
        to: r.try_get("to_addrs").map_err(unavailable)?,
        cc: r.try_get("cc_addrs").map_err(unavailable)?,
        subject: r.try_get("subject").map_err(unavailable)?,
        body: r.try_get("body_md").map_err(unavailable)?,
        refs: r.try_get("subject_refs").map_err(unavailable)?,
        source_ref: r.try_get("source_ref").map_err(unavailable)?,
    })
}

/// What a scan for mentions needs: whose own rows to skip, the holds and the needles.
struct Scope<'a> {
    users: &'a [Uuid],
    held: &'a [Uuid],
    redactor: &'a Redactor,
    patterns: &'a [String],
}

/// The rows of `table` that are not the subject's own and not held, and whose text names the
/// subject, already redacted. The patterns select a superset; the redactor decides.
async fn mentions(
    tx: &mut Tx,
    table: &'static str,
    own: &'static str,
    scope: &Scope<'_>,
) -> Result<Vec<Text>, PrivacyError> {
    let sql = format!(
        "SELECT id, to_addrs, cc_addrs, subject, body_md, subject_refs, source_ref FROM {table} \
         WHERE {CANDIDATES} AND NOT ({own} = ANY($2)) AND coalesce(visibility_entity_id, id) <> ALL($3) AND id <> ALL($3) ORDER BY id FOR UPDATE"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(scope.patterns)
        .bind(scope.users)
        .bind(scope.held)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let mut out = Vec::new();
    for row in &rows {
        let mut t = text_row(row)?;
        if t.redact(scope.redactor) {
            out.push(t);
        }
    }
    Ok(out)
}

async fn write(
    tx: &mut Tx,
    table: &'static str,
    t: &Text,
    now: wrapt_core::time::Timestamp,
) -> Result<(), PrivacyError> {
    let version = if table == "outreach.draft" {
        ", version = version + 1"
    } else {
        ""
    };
    let sql = format!(
        "UPDATE {table} SET to_addrs = $2, cc_addrs = $3, subject = $4, body_md = $5, \
         subject_refs = $6, source_ref = $7, updated_at = $8{version} WHERE id = $1"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(t.id)
        .bind(&t.to)
        .bind(&t.cc)
        .bind(&t.subject)
        .bind(&t.body)
        .bind(&t.refs)
        .bind(&t.source_ref)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

#[async_trait]
impl PrivacyHandler for OutreachPrivacy {
    fn module(&self) -> &'static str {
        PRIVACY_MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let users = user_ids(s);
        let mut tx = self.begin(cx).await?;
        let sends: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM outreach.send_request WHERE sender_user_id = ANY($1)",
        )
        .bind(&users)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let drafts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM outreach.draft WHERE on_behalf_of_user_id = ANY($1)",
        )
        .bind(&users)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (mut named_sends, mut named_drafts) = (0_i64, 0_i64);
        if let Some((redactor, patterns)) = needles(s)? {
            let scope = Scope {
                users: &users,
                held: &[],
                redactor: &redactor,
                patterns: &patterns,
            };
            named_sends = mentions(&mut tx, "outreach.send_request", "sender_user_id", &scope)
                .await?
                .len() as i64;
            named_drafts = mentions(&mut tx, "outreach.draft", "on_behalf_of_user_id", &scope)
                .await?
                .len() as i64;
        }
        tx.commit().await.map_err(unavailable)?;
        let mut found = Vec::new();
        for (store, relation, n) in [
            (SEND_REQUEST, "sender", sends),
            (DRAFT, "on_behalf_of", drafts),
            (SEND_REQUEST, "named", named_sends),
            (DRAFT, "named", named_drafts),
        ] {
            if n > 0 {
                found.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: u64::try_from(n).unwrap_or(0),
                });
            }
        }
        Ok(found)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let users = user_ids(s);
        let mut tx = self.begin(cx).await?;
        // Other people's rows that name the subject (an external recipient has no user id).
        let (mut named_sends, mut named_drafts): (Vec<Uuid>, Vec<Uuid>) = (Vec::new(), Vec::new());
        if let Some((redactor, patterns)) = needles(s)? {
            let scope = Scope {
                users: &users,
                held: &[],
                redactor: &redactor,
                patterns: &patterns,
            };
            named_sends = mentions(&mut tx, "outreach.send_request", "sender_user_id", &scope)
                .await?
                .iter()
                .map(|t| t.id)
                .collect();
            named_drafts = mentions(&mut tx, "outreach.draft", "on_behalf_of_user_id", &scope)
                .await?
                .iter()
                .map(|t| t.id)
                .collect();
        }
        let sends = sqlx::query(
            "SELECT id, to_addrs, cc_addrs, subject, status, error_code, created_at, sent_at \
             FROM outreach.send_request WHERE sender_user_id = ANY($1) OR id = ANY($2) \
             ORDER BY created_at, id",
        )
        .bind(&users)
        .bind(&named_sends)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let drafts = sqlx::query(
            "SELECT id, to_addrs, cc_addrs, subject, status, created_at \
             FROM outreach.draft WHERE on_behalf_of_user_id = ANY($1) OR id = ANY($2) \
             ORDER BY created_at, id",
        )
        .bind(&users)
        .bind(&named_drafts)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        let rows = |rows: Vec<sqlx::postgres::PgRow>,
                    sent: bool|
         -> Result<Vec<ExportRow>, PrivacyError> {
            rows.into_iter()
                .map(|r| {
                    let mut data = json!({
                        "id": r.try_get::<Uuid, _>("id").map_err(unavailable)?,
                        "to": r.try_get::<Vec<String>, _>("to_addrs").map_err(unavailable)?,
                        "cc": r.try_get::<Vec<String>, _>("cc_addrs").map_err(unavailable)?,
                        "subject": r.try_get::<String, _>("subject").map_err(unavailable)?,
                        "status": r.try_get::<String, _>("status").map_err(unavailable)?,
                        "created_at": r.try_get::<wrapt_core::time::Timestamp, _>("created_at").map_err(unavailable)?,
                    });
                    if sent {
                        data["error_code"] = json!(
                            r.try_get::<Option<String>, _>("error_code").map_err(unavailable)?
                        );
                        data["sent_at"] = json!(
                            r.try_get::<Option<wrapt_core::time::Timestamp>, _>("sent_at")
                                .map_err(unavailable)?
                        );
                    }
                    Ok(ExportRow { acl: None, data })
                })
                .collect()
        };
        let mut bundle = ExportBundle::new(PRIVACY_MODULE);
        bundle.sections.push(ExportSection {
            store: SEND_REQUEST.to_owned(),
            rows: rows(sends, true)?,
        });
        bundle.sections.push(ExportSection {
            store: DRAFT.to_owned(),
            rows: rows(drafts, false)?,
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let users = user_ids(s);
        let held: Vec<Uuid> = cx.holds.iter().collect();
        let mut tx = self.begin(cx).await?;
        let sends = sqlx::query(
            "DELETE FROM outreach.send_request WHERE sender_user_id = ANY($1) AND coalesce(visibility_entity_id, id) <> ALL($2) AND id <> ALL($2)",
        )
        .bind(&users)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        let drafts = sqlx::query(
            "DELETE FROM outreach.draft WHERE on_behalf_of_user_id = ANY($1) AND coalesce(visibility_entity_id, id) <> ALL($2) AND id <> ALL($2)",
        )
        .bind(&users)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        let retained: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM outreach.draft WHERE on_behalf_of_user_id = ANY($1) AND (id = ANY($2) OR visibility_entity_id = ANY($2))",
        )
        .bind(&users)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let retained_sends: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM outreach.send_request WHERE sender_user_id = ANY($1) AND (id = ANY($2) OR visibility_entity_id = ANY($2))",
        )
        .bind(&users)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        // The subject inside other people's rows. A held row is left exactly as it is.
        let (mut redacted_sends, mut redacted_drafts) = (0_u64, 0_u64);
        if let Some((redactor, patterns)) = needles(s)? {
            let scope = Scope {
                users: &users,
                held: &held,
                redactor: &redactor,
                patterns: &patterns,
            };
            let now = cx.ctx.now();
            for row in mentions(&mut tx, "outreach.send_request", "sender_user_id", &scope).await? {
                write(&mut tx, "outreach.send_request", &row, now).await?;
                redacted_sends += 1;
            }
            for row in mentions(&mut tx, "outreach.draft", "on_behalf_of_user_id", &scope).await? {
                write(&mut tx, "outreach.draft", &row, now).await?;
                redacted_drafts += 1;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        let mut report = EraseReport::new();
        report.add(SEND_REQUEST, EraseAction::Deleted, sends);
        report.add(DRAFT, EraseAction::Deleted, drafts);
        report.add(SEND_REQUEST, EraseAction::Redacted, redacted_sends);
        report.add(DRAFT, EraseAction::Redacted, redacted_drafts);
        for (store, n) in [(DRAFT, retained), (SEND_REQUEST, retained_sends)] {
            if n > 0 {
                report.add(
                    store,
                    EraseAction::Retained {
                        reason: "legal hold".to_owned(),
                    },
                    u64::try_from(n).unwrap_or(0),
                );
            }
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(SEND_REQUEST_RULE) {
            let mut tx = self.begin(cx).await?;
            let n = sqlx::query(
                "DELETE FROM outreach.send_request WHERE created_at < $1 AND coalesce(visibility_entity_id, id) <> ALL($2) AND id <> ALL($2)",
            )
            .bind(before)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(SEND_REQUEST_RULE, SEND_REQUEST, n);
        }
        if let Some(before) = cutoffs.cutoff(DRAFT_RULE) {
            let mut tx = self.begin(cx).await?;
            let n = sqlx::query(
                "DELETE FROM outreach.draft WHERE closed_at < $1 AND coalesce(visibility_entity_id, id) <> ALL($2) AND id <> ALL($2) \
                 AND status IN ('sent', 'rejected', 'expired')",
            )
            .bind(before)
            .bind(&held)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            report.add(DRAFT_RULE, DRAFT, n);
        }
        Ok(report)
    }
}
