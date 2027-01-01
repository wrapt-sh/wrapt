//! What Counters holds about people: who created a counter, who changed one, and who wrote what in
//! the notes.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_collab::CollabError;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, SubjectIdentifiers,
};

use crate::MODULE;
use crate::counters::{Counters, CountersError};
use crate::work::TIDY;

const COUNTER: &str = "counters.counter";
const CHANGE: &str = "counters.change";
const UPDATE: &str = "counters.doc_update";
const SNAPSHOT: &str = "counters.doc_snapshot";
const CLIENT: &str = "counters.doc_client";
/// The rule that ends the history of a counter.
const HISTORY: &str = "counters.change_history";

/// What the plugin says about its data. Wrapt asks the handler when a person asks for their data
/// or wants it gone, also while the plugin is off or removed.
pub(crate) fn entry(counters: Counters) -> PrivacyEntry {
    PrivacyEntry {
        categories: vec![CategoryUse::new(
            Category::Work,
            "Who created and changed a counter, and what people write in the notes",
            LegalBasis::LegitimateInterest,
            &[
                COUNTER,
                CHANGE,
                UPDATE,
                SNAPSHOT,
                CLIENT,
                "counters.doc_request",
            ],
        )],
        not_personal: vec!["counters.processed_event", "counters.collab_leader"],
        retention: vec![RetentionRule::new(
            HISTORY,
            Category::Work,
            "Who changed a counter and when",
            Retention::Years(2),
            Enforcement::Sweeper,
        )],
        maintenance_jobs: vec![TIDY.kind],
        handler: Some(Arc::new(Care(counters))),
        ..PrivacyEntry::new(MODULE)
    }
}

struct Care(Counters);

fn unavailable(error: impl Into<CountersError>) -> PrivacyError {
    PrivacyError::Unavailable(error.into().to_string())
}

fn not_now(error: &CollabError) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

#[async_trait]
impl PrivacyHandler for Care {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        who: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let mut tx = self.0.begin(&cx.ctx).await.map_err(unavailable)?;
        let mut found = Vec::new();
        for (store, relation, sql) in [
            (
                COUNTER,
                "created_by",
                "SELECT count(*) FROM counters.counter WHERE created_by = ANY($1)",
            ),
            (
                CHANGE,
                "made_by",
                "SELECT count(*) FROM counters.change WHERE made_by = ANY($1)",
            ),
            (
                CLIENT,
                "wrote_in",
                "SELECT count(DISTINCT doc_id) FROM counters.doc_client WHERE actor_id = ANY($1)",
            ),
        ] {
            let n: i64 = sqlx::query_scalar(sql)
                .bind(&who.user_ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
            if n > 0 {
                found.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
                });
            }
        }
        Ok(found)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        who: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.0.begin(&cx.ctx).await.map_err(unavailable)?;
        let mut bundle = ExportBundle::new(MODULE);
        for (store, sql) in [
            (
                COUNTER,
                "SELECT jsonb_build_object('key', key, 'name', name, 'created_at', created_at) \
                 FROM counters.counter WHERE created_by = ANY($1) ORDER BY created_at",
            ),
            (
                CHANGE,
                "SELECT jsonb_build_object('counter', c.key, 'amount', h.amount, 'at', h.made_at) \
                 FROM counters.change h JOIN counters.counter c ON c.id = h.counter_id \
                 WHERE h.made_by = ANY($1) ORDER BY h.made_at",
            ),
        ] {
            let rows: Vec<serde_json::Value> = sqlx::query_scalar(sql)
                .bind(&who.user_ids)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            bundle.sections.push(ExportSection {
                store: store.to_owned(),
                rows: rows
                    .into_iter()
                    .map(|data| ExportRow { acl: None, data })
                    .collect(),
            });
        }
        // A note has no authors line by line, so whoever wrote in one gets all of it.
        let notes: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT DISTINCT c.id, c.key FROM counters.doc_client w \
             JOIN counters.counter c ON c.id = w.doc_id WHERE w.actor_id = ANY($1) ORDER BY c.key",
        )
        .bind(&who.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut rows = Vec::new();
        for (id, key) in notes {
            let text = self.0.note(id).await.map_err(|e| not_now(&e))?;
            rows.push(ExportRow {
                acl: None,
                data: json!({"counter": key, "note": text}),
            });
        }
        bundle.sections.push(ExportSection {
            store: SNAPSHOT.to_owned(),
            rows,
        });
        Ok(bundle)
    }

    /// The counters and the notes stay, without the name of the person.
    async fn erase(
        &self,
        cx: &PrivacyCtx,
        who: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let mut report = EraseReport::new();
        let names = Redactor::new(who)?;
        let changed = self.0.forget_in_notes(&cx.ctx, &names).await;
        report.add(
            SNAPSHOT,
            EraseAction::Redacted,
            changed.map_err(|e| not_now(&e))?,
        );
        let mut tx = self.0.begin(&cx.ctx).await.map_err(unavailable)?;
        for (store, sql) in [
            (
                COUNTER,
                "UPDATE counters.counter SET created_by = NULL WHERE created_by = ANY($1)",
            ),
            (
                CHANGE,
                "UPDATE counters.change SET made_by = NULL WHERE made_by = ANY($1)",
            ),
            (
                CLIENT,
                "DELETE FROM counters.doc_client WHERE actor_id = ANY($1)",
            ),
        ] {
            let done = sqlx::query(sql)
                .bind(&who.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            report.add(store, EraseAction::Pseudonymized, done.rows_affected());
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        let mut report = ExpireReport::new();
        let Some(before) = cutoffs.cutoff(HISTORY) else {
            return Ok(report);
        };
        let mut tx = self.0.begin(&cx.ctx).await.map_err(unavailable)?;
        let done = sqlx::query("DELETE FROM counters.change WHERE made_at < $1")
            .bind(before)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        report.add(HISTORY, CHANGE, done.rows_affected());
        Ok(report)
    }
}
