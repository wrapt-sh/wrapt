//! The shell's C15 privacy handler and registry entry (ADR-0019, ADR-0090, SV7 plan D3, D5, D6
//! and D11 "shell").
//!
//! * **Own records** (Inbox items and occurrences where the subject is the recipient, saved
//!   views, user and notification preferences, deliveries, MCP tool requests): deleted in
//!   [`EraseMode::Delete`], kept in `Pseudonymize` (every row is keyed by the user id, which is
//!   pseudonymous once the user row is). Push subscriptions and visits (the entities the person
//!   opened recently, home-launchpad HL1) are deleted in both modes.
//! * **Shared records**: free text is redacted wherever the subject's identifiers occur, in both
//!   modes: comment bodies (the author id stays: "pseudonymise the author, redact mentions"),
//!   Inbox titles and bodies, proposal payloads, rationale and transitions. Redaction bumps
//!   `version` and emits nothing (an event diff would carry the old text again).
//! * **Legal holds** ([`PrivacyCtx::holds`]): comments on a held subject and proposals that are
//!   held, or aimed at a held target, are skipped and reported as `Retained`.
//! * [`PrivacyHandler::expire`] runs the shell's retention rules ([`retention::purge`]); the
//!   rules are `Sweeper` rules, so the platform sweeper replaces the old `shell.retention` job.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_graph::EntityAcl;
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::retention::{self, DELIVERY_STALE_HOURS};
use crate::{SCHEMA, ShellDeps};

/// The module name of the entry.
pub const MODULE: &str = "shell";

const INBOX_ITEM: &str = "shell.inbox_item";
const INBOX_OCCURRENCE: &str = "shell.inbox_occurrence";
const INBOX_OCCURRENCE_RULE: &str = "shell.inbox_occurrence";
const COMMENT: &str = "shell.comment";
const SAVED_VIEW: &str = "shell.saved_view";
const USER_PREF: &str = "shell.user_pref";
const ONBOARDING_TICK: &str = "shell.onboarding_tick";
const NOTIFICATION_PREF: &str = "shell.notification_pref";
const DELIVERY: &str = "shell.delivery";
const TOOL_REQUEST: &str = "shell.tool_request";
const PROPOSAL: &str = "shell.proposal";
const TRANSITION: &str = "shell.proposal_transition";
const PUSH_SUBSCRIPTION: &str = "shell.push_subscription";
const VISIT: &str = "shell.visit";
const PUSH_VAPID_KEY: &str = "shell.push_vapid_key";
const PROCESSED_EVENT: &str = "shell.processed_event";
/// Home's Ask (ADR-0129): a person's questions, answers and the model's transcript.
const ASK: &str = "shell.ask";
const ASK_TURN: &str = "shell.ask_turn";
/// The retention rule of asks: deleted whole 30 days after the first question.
const ASK_RULE: &str = "shell.ask";
/// Days an ask is kept (ADR-0129 decision 5).
pub const ASK_DAYS: u32 = 30;

/// Rows rewritten per transaction.
const PAGE: i64 = 200;

/// The shell's registry entry: every table of the `shell` schema, the seven retention rules (run
/// by the sweeper) and the handler.
#[must_use]
pub fn privacy_entry(handler: Arc<ShellPrivacy>, inbox_occurrence_days: u32) -> PrivacyEntry {
    let ledger = "a delivery or replay ledger, not evidence about any entity";
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::Work,
            "Notify people about work: Inbox items (title, body, recipient) and the occurrences that replay them",
            LegalBasis::LegitimateInterest,
            &[INBOX_ITEM, INBOX_OCCURRENCE],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Discuss work: comments on any entity, authored by a user or an agent for a user",
            LegalBasis::LegitimateInterest,
            &[COMMENT],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Review changes agents propose: payload, rationale, sources and the state history",
            LegalBasis::LegitimateInterest,
            &[PROPOSAL, TRANSITION],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Remember each person's saved views, display and notification preferences, and the first-run steps they report done",
            LegalBasis::LegitimateInterest,
            &[SAVED_VIEW, USER_PREF, NOTIFICATION_PREF, ONBOARDING_TICK],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Send notification email once: the recipient, the frozen content while pending and the provider reference",
            LegalBasis::LegitimateInterest,
            &[DELIVERY],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Replay an agent's write tool call for 24 hours: who called and the stored result",
            LegalBasis::LegitimateInterest,
            &[TOOL_REQUEST],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Answer a person's own questions about the company (Home's Ask, ADR-0129): the question, the steps, the answer, the refs it depends on and the model's transcript, the asker's only, for 30 days",
            LegalBasis::LegitimateInterest,
            &[ASK, ASK_TURN],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Show each person the entities they opened recently on every device (Home's Jump back in, the palette's recents): the reference, its project and when, the newest 200 per person, never shown to anyone else",
            LegalBasis::LegitimateInterest,
            &[VISIT],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Deliver notifications to the person's devices by Web Push: the browser endpoint and its keys, a device label and when a push last arrived",
            LegalBasis::LegitimateInterest,
            &[PUSH_SUBSCRIPTION],
        ))
        .not_personal(&[
            PROCESSED_EVENT,
            PUSH_VAPID_KEY,
            "shell.run_counter",
            "shell.onboarding_step_policy",
            "shell.onboarding_policy_init",
            // The state of an instance setup step; it stores no actor (OS6c).
            "shell.instance_step",
        ])
        .rule(
            RetentionRule::new(
                "shell.inbox_done",
                Category::Work,
                "done and resolved Inbox items, after their last change",
                Retention::Days(180),
                Enforcement::Sweeper,
            )
            .hold_exempt("a notification to its recipient, not evidence about the entity"),
        )
        .rule(
            RetentionRule::new(
                INBOX_OCCURRENCE_RULE,
                Category::Work,
                "detached inbox occurrences (their item is gone), once older than the setting and older than the replay bound of the event feed",
                Retention::days_or_keep(inbox_occurrence_days),
                Enforcement::Sweeper,
            )
            .hold_exempt(ledger),
        )
        .rule(
            RetentionRule::new(
                "shell.processed_event",
                Category::Work,
                "event ids a consumer has already handled",
                Retention::Days(90),
                Enforcement::Sweeper,
            )
            .hold_exempt(ledger),
        )
        .rule(
            RetentionRule::new(
                "shell.delivery",
                Category::Staff,
                "finished notification deliveries",
                Retention::Days(90),
                Enforcement::Sweeper,
            )
            .hold_exempt(ledger),
        )
        .rule(
            RetentionRule::new(
                "shell.delivery_stale",
                Category::Staff,
                "deliveries still pending, which are abandoned with their content dropped",
                Retention::Hours(u32::try_from(DELIVERY_STALE_HOURS).unwrap_or(48)),
                Enforcement::Sweeper,
            )
            .hold_exempt(ledger),
        )
        .rule(
            RetentionRule::new(
                "shell.tool_request",
                Category::Staff,
                "stored results of agent write tool calls",
                Retention::Hours(24),
                Enforcement::Sweeper,
            )
            .hold_exempt(ledger),
        )
        .rule(
            RetentionRule::new(
                "shell.push_subscription",
                Category::Staff,
                "Web Push subscriptions without a successful send (or creation) in 90 days; also deleted on a dead endpoint, on device sign-out and on erasure",
                Retention::Days(u32::try_from(retention::PUSH_SUBSCRIPTION_DAYS).unwrap_or(90)),
                Enforcement::Sweeper,
            )
            .hold_exempt("a device credential, not evidence about any entity"),
        )
        .rule(
            RetentionRule::new(
                ASK_RULE,
                Category::Staff,
                "asks (question, steps, answer, transcript), 30 days after the first question, whatever their follow-ups",
                Retention::Days(ASK_DAYS),
                Enforcement::Sweeper,
            )
            .hold_exempt("a person's own question to Ask, not evidence about any entity"),
        )
        .rule(RetentionRule::new(
            "shell.test_proposal",
            Category::Work,
            "test proposals, after creation",
            Retention::Days(7),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "shell.proposal",
            Category::Work,
            "proposals without an operation in flight, after their last update",
            Retention::Years(2),
            Enforcement::Sweeper,
        ))
        .rule(
            RetentionRule::new(
                PUSH_VAPID_KEY,
                Category::Secrets,
                "retired Web Push signing keys, after their replacement",
                Retention::Days(30),
                Enforcement::ModuleJob(crate::retention_logs::KIND),
            )
            .hold_exempt("secret material, not an entity"),
        )
        .handler(handler)
}

/// The shell's side of the C15 operations.
#[derive(Debug, Clone)]
pub struct ShellPrivacy {
    deps: ShellDeps,
}

fn unavailable(error: impl std::fmt::Display) -> PrivacyError {
    // Database errors name constraints and columns, never row text.
    PrivacyError::Unavailable(error.to_string())
}

fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn count(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn retained() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// The subject's identifiers as redaction needles plus the `ILIKE` patterns that select
/// candidate rows.
struct Needles {
    redactor: Redactor,
    patterns: Vec<String>,
}

impl Needles {
    fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let redactor = Redactor::new(&s.normalized())?;
        let patterns = redactor.like_patterns();
        Ok(Self { redactor, patterns })
    }

    fn json(&self, value: &mut Option<Value>) -> bool {
        value
            .as_mut()
            .is_some_and(|value| self.redactor.redact_json(value))
    }

    fn text(&self, value: &mut Option<String>) -> bool {
        let Some(text) = value.as_deref() else {
            return false;
        };
        match self.redactor.redact(text) {
            Some(new) => {
                *value = Some(new);
                true
            }
            None => false,
        }
    }
}

/// The counts of one redaction pass over a table.
#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
}

impl ShellPrivacy {
    /// A handler over the shell's deps.
    #[must_use]
    pub fn new(deps: ShellDeps) -> Self {
        Self { deps }
    }

    async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }

    /// The ACL of each entity in `ids`, in the export's shape.
    async fn acls(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<HashMap<Uuid, RowAcl>, PrivacyError> {
        let found = self
            .deps
            .graph
            .entity_acl_any(tx, ids)
            .await
            .map_err(unavailable)?;
        Ok(found
            .into_values()
            .map(|e: EntityAcl| (e.id, row_acl(e)))
            .collect())
    }

    async fn delete_own(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        if s.user_ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        let own: [(&str, &str); 8] = [
            (
                INBOX_OCCURRENCE,
                "DELETE FROM shell.inbox_occurrence WHERE recipient_id = ANY($1)",
            ),
            (
                INBOX_ITEM,
                "DELETE FROM shell.inbox_item WHERE recipient_id = ANY($1)",
            ),
            (
                SAVED_VIEW,
                "DELETE FROM shell.saved_view WHERE owner_id = ANY($1)",
            ),
            (
                USER_PREF,
                "DELETE FROM shell.user_pref WHERE user_id = ANY($1)",
            ),
            (
                NOTIFICATION_PREF,
                "DELETE FROM shell.notification_pref WHERE user_id = ANY($1)",
            ),
            (
                ONBOARDING_TICK,
                "DELETE FROM shell.onboarding_tick WHERE user_id = ANY($1)",
            ),
            (
                DELIVERY,
                "DELETE FROM shell.delivery WHERE user_id = ANY($1)",
            ),
            (
                TOOL_REQUEST,
                "DELETE FROM shell.tool_request WHERE right(actor_key, 36) = ANY($1)",
            ),
        ];
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        // The author's asks go whole (ADR-0129); a running turn's grant is revoked after the
        // commit, and its task finds no row to write to.
        let grants: Vec<Option<Uuid>> = sqlx::query_scalar(
            "SELECT t.grant_id FROM shell.ask_turn t JOIN shell.ask a ON a.id = t.ask_id \
             WHERE a.user_id = ANY($1) AND t.state = 'running'",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let turns = sqlx::query(
            "DELETE FROM shell.ask_turn WHERE ask_id IN \
             (SELECT id FROM shell.ask WHERE user_id = ANY($1))",
        )
        .bind(&s.user_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        let asks = sqlx::query("DELETE FROM shell.ask WHERE user_id = ANY($1)")
            .bind(&s.user_ids)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        report.add(ASK_TURN, EraseAction::Deleted, turns);
        report.add(ASK, EraseAction::Deleted, asks);
        for (store, sql) in own {
            let done = if store == TOOL_REQUEST {
                sqlx::query(sql).bind(&text_ids).execute(&mut *tx).await
            } else {
                sqlx::query(sql).bind(&s.user_ids).execute(&mut *tx).await
            }
            .map_err(unavailable)?
            .rows_affected();
            report.add(store, EraseAction::Deleted, done);
        }
        tx.commit().await.map_err(unavailable)?;
        self.revoke_grants(cx, grants.into_iter().flatten()).await;
        Ok(())
    }

    /// Revokes the grants of Ask turns an erasure stopped. A failure is logged: the grant expires
    /// within 180 s, and its turn's writes are already fenced out.
    async fn revoke_grants(&self, cx: &PrivacyCtx, grants: impl Iterator<Item = Uuid>) {
        for grant in grants {
            if let Err(error) = self
                .deps
                .identity
                .agent_grants()
                .revoke(
                    &cx.ctx,
                    wrapt_core::id::GrantId::from_uuid(grant),
                    "erasure",
                )
                .await
            {
                tracing::warn!(%error, "erasure: an Ask turn's grant could not be revoked");
            }
        }
    }

    /// Stops every running Ask turn before anything else is erased: a turn
    /// holds what its tools returned in memory until it ends, so its stored text cannot tell
    /// whether it read the subject. Each running ask moves to a new generation (the task's later
    /// writes match nothing), is marked `canceled` with its turn, and the turn's grant is revoked.
    /// The person can ask again; nothing else of the ask changes.
    async fn stop_running_asks(&self, cx: &PrivacyCtx) -> Result<(), PrivacyError> {
        let now = cx.ctx.now();
        let mut tx = self.begin(cx).await?;
        let grants: Vec<Option<Uuid>> = sqlx::query_scalar(
            "WITH stopped AS (\
                 UPDATE shell.ask SET state = 'canceled', generation = generation + 1, \
                     cancel_requested = true, updated_at = $1 \
                 WHERE state = 'running' RETURNING id) \
             UPDATE shell.ask_turn t SET state = 'canceled', finished_at = $1 \
             FROM stopped WHERE t.ask_id = stopped.id AND t.state = 'running' \
             RETURNING t.grant_id",
        )
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.revoke_grants(cx, grants.into_iter().flatten()).await;
        Ok(())
    }

    /// Redacts the subject in other people's asks (and the author's own, in `Pseudonymize`): the
    /// questions, answers and step labels; drops the transcript and closes the ask to follow-ups.
    /// A running turn is stopped at once: the ask's generation moves, so its task stores nothing
    /// more, and its grant is revoked (ADR-0129 decision 5).
    async fn redact_asks(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type Turn = (i64, String, Option<String>, Value, String);
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        let now = cx.ctx.now();
        loop {
            let mut tx = self.begin(cx).await?;
            let asks: Vec<(Uuid, String)> = sqlx::query_as(
                "SELECT a.id, a.state FROM shell.ask a \
                 WHERE a.id > $2 AND (a.transcript::text ILIKE ANY($1) OR EXISTS ( \
                     SELECT 1 FROM shell.ask_turn t WHERE t.ask_id = a.id AND \
                     (t.question ILIKE ANY($1) OR t.answer_md ILIKE ANY($1) \
                      OR t.steps::text ILIKE ANY($1)))) \
                 ORDER BY a.id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = asks.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            let mut grants = Vec::new();
            for (id, state) in asks {
                let turns: Vec<Turn> = sqlx::query_as(
                    "SELECT seq, question, answer_md, steps, state FROM shell.ask_turn \
                     WHERE ask_id = $1 ORDER BY seq FOR UPDATE",
                )
                .bind(id)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
                for (seq, question, answer, steps, turn_state) in turns {
                    let (mut question, mut answer, mut steps) =
                        (Some(question), answer, Some(steps));
                    let changed = n.text(&mut question) | n.text(&mut answer) | n.json(&mut steps);
                    let running = turn_state == "running";
                    if !changed && !running {
                        continue;
                    }
                    let grant: Option<Option<Uuid>> = sqlx::query_scalar(
                        "UPDATE shell.ask_turn SET question = $3, answer_md = $4, steps = $5, \
                             state = CASE WHEN state = 'running' THEN 'canceled' ELSE state END, \
                             finished_at = CASE WHEN state = 'running' THEN $6 ELSE finished_at END \
                         WHERE ask_id = $1 AND seq = $2 RETURNING CASE WHEN $7 THEN grant_id END",
                    )
                    .bind(id)
                    .bind(seq)
                    .bind(question)
                    .bind(answer)
                    .bind(steps)
                    .bind(now)
                    .bind(running)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                    grants.extend(grant.flatten());
                }
                sqlx::query(
                    "UPDATE shell.ask SET transcript = NULL, closed = true, \
                         generation = generation + 1, \
                         cancel_requested = cancel_requested OR state = 'running', \
                         state = CASE WHEN state = 'running' THEN 'canceled' ELSE state END, \
                         updated_at = $2 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                let _ = state;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            self.revoke_grants(cx, grants.into_iter()).await;
            after = last;
        }
    }

    /// A subscription is a device credential, not a record about the person, and a visit is a
    /// trail of what she opened that serves only her (home-launchpad E8): both go in both erase
    /// modes.
    async fn delete_in_both_modes(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        if s.user_ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        for (store, sql) in [
            (
                PUSH_SUBSCRIPTION,
                "DELETE FROM shell.push_subscription WHERE user_id = ANY($1)",
            ),
            (VISIT, "DELETE FROM shell.visit WHERE user_id = ANY($1)"),
        ] {
            let done = sqlx::query(sql)
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            report.add(store, EraseAction::Deleted, done);
        }
        tx.commit().await.map_err(unavailable)
    }

    async fn redact_comments(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type Row = (
            Uuid,
            Uuid,
            String,
            Option<Value>,
            Option<Value>,
            Option<Value>,
        );
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT id, subject_id, body_md, anchor, imported, author_via FROM shell.comment \
                 WHERE id > $2 AND (body_md ILIKE ANY($1) OR anchor::text ILIKE ANY($1) \
                     OR imported::text ILIKE ANY($1) OR author_via::text ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, subject, body, mut anchor, mut imported, mut via) in rows {
                let mut body = Some(body);
                let changed = n.text(&mut body)
                    | n.json(&mut anchor)
                    | n.json(&mut imported)
                    | n.json(&mut via);
                if !changed {
                    continue;
                }
                if cx.holds.is_held(subject) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE shell.comment SET body_md = $2, anchor = $3, imported = $4, \
                     author_via = $5, version = version + 1 WHERE id = $1",
                )
                .bind(id)
                .bind(body)
                .bind(anchor)
                .bind(imported)
                .bind(via)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_items(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type Row = (Uuid, String, String, Value);
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT id, title, body_md, actor FROM shell.inbox_item \
                 WHERE id > $2 AND (title ILIKE ANY($1) OR body_md ILIKE ANY($1) \
                     OR actor::text ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, title, body, actor) in rows {
                let (mut title, mut body, mut actor) = (Some(title), Some(body), Some(actor));
                if !(n.text(&mut title) | n.text(&mut body) | n.json(&mut actor)) {
                    continue;
                }
                sqlx::query(
                    "UPDATE shell.inbox_item SET title = $2, body_md = $3, actor = $4, \
                     version = version + 1 WHERE id = $1",
                )
                .bind(id)
                .bind(title)
                .bind(body)
                .bind(actor)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_proposals(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type Row = (Uuid, Option<Uuid>, Vec<Option<Value>>, Option<String>);
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            // The jsonb columns that carry text come back as one array so the row stays a tuple.
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT id, target_id, \
                    ARRAY[payload, sources, edits, validated, applied, error, decision, submitted], \
                    rationale_md \
                 FROM shell.proposal \
                 WHERE id > $2 AND (payload::text ILIKE ANY($1) OR rationale_md ILIKE ANY($1) \
                     OR sources::text ILIKE ANY($1) OR edits::text ILIKE ANY($1) \
                     OR validated::text ILIKE ANY($1) OR applied::text ILIKE ANY($1) \
                     OR error::text ILIKE ANY($1) OR decision::text ILIKE ANY($1) \
                     OR submitted::text ILIKE ANY($1)) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, target, mut columns, mut rationale) in rows {
                let mut changed = n.text(&mut rationale);
                for column in &mut columns {
                    changed |= n.json(column);
                }
                if !changed {
                    continue;
                }
                if cx.holds.is_held(id) || target.is_some_and(|t| cx.holds.is_held(t)) {
                    pass.held += 1;
                    continue;
                }
                let mut c = columns.into_iter();
                sqlx::query(
                    "UPDATE shell.proposal SET payload = COALESCE($2, payload), \
                     sources = COALESCE($3, sources), edits = $4, validated = $5, applied = $6, \
                     error = $7, decision = $8, submitted = COALESCE($9, submitted), \
                     rationale_md = $10, version = version + 1 WHERE id = $1",
                )
                .bind(id)
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(c.next().flatten())
                .bind(rationale)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Deletes asks whose first question is older than `cutoff`, whole (turns cascade).
    async fn expire_asks(&self, cx: &PrivacyCtx, cutoff: Timestamp) -> Result<u64, PrivacyError> {
        let mut total = 0;
        loop {
            let mut tx = self.begin(cx).await?;
            let done = sqlx::query(
                "DELETE FROM shell.ask WHERE id IN (SELECT id FROM shell.ask \
                 WHERE created_at < $1 ORDER BY created_at LIMIT $2)",
            )
            .bind(cutoff)
            .bind(PAGE)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += done;
            if done < u64::try_from(PAGE).unwrap_or(200) {
                return Ok(total);
            }
        }
    }

    async fn redact_transitions(&self, cx: &PrivacyCtx, n: &Needles) -> Result<Pass, PrivacyError> {
        type Row = (Uuid, i64, Option<Uuid>, Option<String>);
        let mut pass = Pass::default();
        let (mut after, mut after_seq) = (Uuid::nil(), 0_i64);
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<Row> = sqlx::query_as(
                "SELECT t.proposal_id, t.seq, p.target_id, t.note \
                 FROM shell.proposal_transition t JOIN shell.proposal p ON p.id = t.proposal_id \
                 WHERE (t.proposal_id, t.seq) > ($2, $3) AND t.note ILIKE ANY($1) \
                 ORDER BY t.proposal_id, t.seq LIMIT $4 FOR UPDATE OF t",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(after_seq)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&(last, last_seq, ..)) = rows.last() else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, seq, target, mut note) in rows {
                if !n.text(&mut note) {
                    continue;
                }
                if cx.holds.is_held(id) || target.is_some_and(|t| cx.holds.is_held(t)) {
                    pass.held += 1;
                    continue;
                }
                sqlx::query(
                    "UPDATE shell.proposal_transition SET note = $3 \
                     WHERE proposal_id = $1 AND seq = $2",
                )
                .bind(id)
                .bind(seq)
                .bind(note)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_seq) = (last, last_seq);
        }
    }
}

fn row_acl(e: EntityAcl) -> RowAcl {
    RowAcl {
        visibility: match e.acl.visibility {
            Visibility::Org => RowVisibility::Org,
            Visibility::Restricted => RowVisibility::Restricted,
        },
        principals: e.acl.principals,
        data_classes: e.classes.iter().collect(),
        entity_id: Some(e.id),
    }
}

fn finding(out: &mut Vec<Finding>, store: &str, relation: &str, n: i64) {
    if n > 0 {
        out.push(Finding {
            store: store.to_owned(),
            relation: relation.to_owned(),
            count: count(n),
        });
    }
}

type OwnCounts = (
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
);
type Item = (
    Uuid,
    String,
    String,
    Option<String>,
    Option<Uuid>,
    String,
    String,
    String,
    String,
);
type Comment = (Uuid, Uuid, String, String, String);

#[async_trait]
impl PrivacyHandler for ShellPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let needles = Needles::new(s)?;
        let mut tx = self.begin(cx).await?;
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let own: OwnCounts = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM shell.inbox_item WHERE recipient_id = ANY($1)), \
             (SELECT count(*) FROM shell.inbox_occurrence WHERE recipient_id = ANY($1)), \
             (SELECT count(*) FROM shell.saved_view WHERE owner_id = ANY($1)), \
             (SELECT count(*) FROM shell.user_pref WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.notification_pref WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.delivery WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.tool_request WHERE right(actor_key, 36) = ANY($2)), \
             (SELECT count(*) FROM shell.comment WHERE author_user_id = ANY($1)), \
             (SELECT count(*) FROM shell.proposal WHERE created_by = ANY($1)), \
             (SELECT count(*) FROM shell.onboarding_tick WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.push_subscription WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.ask WHERE user_id = ANY($1)), \
             (SELECT count(*) FROM shell.visit WHERE user_id = ANY($1))",
        )
        .bind(&s.user_ids)
        .bind(&text_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let text: (i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT \
             (SELECT count(*) FROM shell.comment WHERE body_md ILIKE ANY($1)), \
             (SELECT count(*) FROM shell.inbox_item \
                 WHERE title ILIKE ANY($1) OR body_md ILIKE ANY($1)), \
             (SELECT count(*) FROM shell.proposal \
                 WHERE payload::text ILIKE ANY($1) OR rationale_md ILIKE ANY($1)), \
             (SELECT count(*) FROM shell.proposal_transition WHERE note ILIKE ANY($1)), \
             (SELECT count(*) FROM shell.ask a WHERE a.transcript::text ILIKE ANY($1) \
                 OR EXISTS (SELECT 1 FROM shell.ask_turn t WHERE t.ask_id = a.id AND \
                     (t.question ILIKE ANY($1) OR t.answer_md ILIKE ANY($1) \
                      OR t.steps::text ILIKE ANY($1))))",
        )
        .bind(&needles.patterns)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut out = Vec::new();
        for (store, relation, n) in [
            (INBOX_ITEM, "recipient", own.0),
            (INBOX_OCCURRENCE, "recipient", own.1),
            (SAVED_VIEW, "owner", own.2),
            (USER_PREF, "owner", own.3),
            (NOTIFICATION_PREF, "owner", own.4),
            (DELIVERY, "recipient", own.5),
            (TOOL_REQUEST, "actor", own.6),
            (COMMENT, "author", own.7),
            (PROPOSAL, "created_by", own.8),
            (ONBOARDING_TICK, "owner", own.9),
            (PUSH_SUBSCRIPTION, "owner", own.10),
            (ASK, "owner", own.11),
            (VISIT, "owner", own.12),
            (COMMENT, "text", text.0),
            (INBOX_ITEM, "text", text.1),
            (PROPOSAL, "text", text.2),
            (TRANSITION, "text", text.3),
            (ASK, "text", text.4),
        ] {
            finding(&mut out, store, relation, n);
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let ids = &s.user_ids;
        let personal = |data: Value| ExportRow { acl: None, data };

        let views: Vec<(Uuid, String, String, bool, Value, Value)> = sqlx::query_as(
            "SELECT id, collection, name, shared, query, layout FROM shell.saved_view \
             WHERE owner_id = ANY($1) ORDER BY created_at, id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let views: Vec<ExportRow> = views
            .into_iter()
            .map(|(id, collection, name, shared, query, layout)| {
                personal(json!({"id": id, "collection": collection, "name": name,
                    "shared": shared, "query": query, "layout": layout}))
            })
            .collect();

        let prefs: Vec<(
            Uuid,
            String,
            bool,
            Option<String>,
            Vec<i64>,
            String,
            bool,
            String,
        )> = sqlx::query_as(
            "SELECT user_id, theme, single_key_shortcuts, time_zone, working_days, \
             digest_time::text, push_enabled, push_title FROM shell.user_pref \
             WHERE user_id = ANY($1) ORDER BY user_id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let prefs: Vec<ExportRow> = prefs
            .into_iter()
            .map(
                |(user, theme, keys, zone, days, digest, push, push_title)| {
                    personal(json!({"user_id": user, "theme": theme,
                    "single_key_shortcuts": keys, "time_zone": zone,
                    "working_days": days, "digest_time": digest,
                    "push_enabled": push, "push_title": push_title}))
                },
            )
            .collect();

        let notes: Vec<(Uuid, String, String, bool)> = sqlx::query_as(
            "SELECT user_id, type_or_class, channel, enabled FROM shell.notification_pref \
             WHERE user_id = ANY($1) ORDER BY user_id, type_or_class, channel",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let notes: Vec<ExportRow> = notes
            .into_iter()
            .map(|(user, kind, channel, enabled)| {
                personal(json!({"user_id": user, "type_or_class": kind,
                    "channel": channel, "enabled": enabled}))
            })
            .collect();

        let ticks: Vec<(Uuid, String, Timestamp)> = sqlx::query_as(
            "SELECT user_id, step_id, ticked_at FROM shell.onboarding_tick \
             WHERE user_id = ANY($1) ORDER BY user_id, step_id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let ticks: Vec<ExportRow> = ticks
            .into_iter()
            .map(|(user, step, at)| {
                personal(json!({"user_id": user, "step_id": step, "ticked_at": at}))
            })
            .collect();

        // The endpoint and the keys are credentials: only the device label and times are listed.
        let devices: Vec<(Uuid, Option<String>, Timestamp, Option<Timestamp>)> = sqlx::query_as(
            "SELECT id, user_agent, created_at, last_success_at FROM shell.push_subscription \
             WHERE user_id = ANY($1) ORDER BY created_at, id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let devices: Vec<ExportRow> = devices
            .into_iter()
            .map(|(id, agent, created, last)| {
                personal(json!({"id": id, "user_agent": agent, "created_at": created,
                    "last_success_at": last}))
            })
            .collect();

        // The author's asks: the questions, the context and the states (ADR-0129). The answers
        // are made of company records, which their own modules export with their ACLs.
        let asks: Vec<(Uuid, Uuid, String, Timestamp, Timestamp)> = sqlx::query_as(
            "SELECT id, project_id, state, created_at, expires_at FROM shell.ask \
             WHERE user_id = ANY($1) ORDER BY created_at, id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut ask_rows = Vec::with_capacity(asks.len());
        for (id, project, state, created, expires) in asks {
            let turns: Vec<(i64, String, Vec<String>, String, Timestamp)> = sqlx::query_as(
                "SELECT seq, question, context_refs, state, started_at FROM shell.ask_turn \
                 WHERE ask_id = $1 ORDER BY seq",
            )
            .bind(id)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let turns: Vec<Value> = turns
                .into_iter()
                .map(|(seq, question, context, state, at)| {
                    json!({"seq": seq, "question": question, "context": context,
                        "state": state, "started_at": at})
                })
                .collect();
            ask_rows.push(personal(
                json!({"id": id, "project_id": project, "state": state,
                "created_at": created, "expires_at": expires, "turns": turns}),
            ));
        }

        let visits: Vec<(String, Option<Uuid>, Timestamp)> = sqlx::query_as(
            "SELECT ref, project_id, visited_at FROM shell.visit WHERE user_id = ANY($1) \
             ORDER BY visited_at DESC, ref DESC",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let visits: Vec<ExportRow> = visits
            .into_iter()
            .map(|(reference, project, at)| {
                personal(json!({"ref": reference, "project_id": project, "visited_at": at}))
            })
            .collect();

        let items: Vec<Item> = sqlx::query_as(
            "SELECT id, type_id, class, subject_ref, subject_id, title, body_md, state, \
             created_at::text FROM shell.inbox_item WHERE recipient_id = ANY($1) \
             ORDER BY created_at, id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let comments: Vec<Comment> = sqlx::query_as(
            "SELECT id, subject_id, subject_ref, body_md, created_at::text FROM shell.comment \
             WHERE author_user_id = ANY($1) AND deleted_at IS NULL ORDER BY created_at, id",
        )
        .bind(ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let subjects: Vec<Uuid> = items
            .iter()
            .filter_map(|i| i.4)
            .chain(comments.iter().map(|c| c.1))
            .collect();
        let acls = self.acls(&mut tx, &subjects).await?;
        tx.rollback().await.map_err(unavailable)?;

        let items: Vec<ExportRow> = items
            .into_iter()
            .map(
                |(id, kind, class, subject_ref, subject, title, body, state, at)| ExportRow {
                    acl: subject.and_then(|s| acls.get(&s).cloned()),
                    data: json!({"id": id, "type_id": kind, "class": class,
                        "subject_ref": subject_ref, "title": title, "body_md": body,
                        "state": state, "created_at": at}),
                },
            )
            .collect();
        let comments: Vec<ExportRow> = comments
            .into_iter()
            .map(|(id, subject, subject_ref, body, at)| ExportRow {
                acl: acls.get(&subject).cloned(),
                data: json!({"id": id, "subject_ref": subject_ref, "body_md": body,
                    "created_at": at}),
            })
            .collect();

        let mut bundle = ExportBundle::new(MODULE);
        for (store, rows) in [
            (SAVED_VIEW, views),
            (USER_PREF, prefs),
            (NOTIFICATION_PREF, notes),
            (ONBOARDING_TICK, ticks),
            (PUSH_SUBSCRIPTION, devices),
            (ASK, ask_rows),
            (VISIT, visits),
            (INBOX_ITEM, items),
            (COMMENT, comments),
        ] {
            if !rows.is_empty() {
                bundle.sections.push(ExportSection {
                    store: store.to_owned(),
                    rows,
                });
            }
        }
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        authorize(cx)?;
        let needles = Needles::new(s)?;
        let mut report = EraseReport::new();
        self.stop_running_asks(cx).await?;
        if mode == EraseMode::Delete {
            self.delete_own(cx, s, &mut report).await?;
        }
        self.delete_in_both_modes(cx, s, &mut report).await?;
        for (store, pass) in [
            (COMMENT, self.redact_comments(cx, &needles).await?),
            (INBOX_ITEM, self.redact_items(cx, &needles).await?),
            (PROPOSAL, self.redact_proposals(cx, &needles).await?),
            (TRANSITION, self.redact_transitions(cx, &needles).await?),
            (ASK, self.redact_asks(cx, &needles).await?),
        ] {
            report.add(store, EraseAction::Redacted, pass.redacted);
            if pass.held > 0 {
                report.add(store, retained(), pass.held);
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
        let planned = retention::Cutoffs::from_rules(cutoffs);
        let done = retention::purge(&self.deps, &cx.ctx, planned, &cutoffs.holds)
            .await
            .map_err(unavailable)?;
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff(ASK_RULE) {
            let n = self.expire_asks(cx, cutoff).await?;
            report.add(ASK_RULE, ASK, n);
        }
        for (rule, store, n) in [
            ("shell.inbox_done", INBOX_ITEM, done.items_deleted),
            (
                "shell.processed_event",
                PROCESSED_EVENT,
                done.processed_events_deleted,
            ),
            (
                INBOX_OCCURRENCE_RULE,
                INBOX_OCCURRENCE,
                done.inbox_occurrences_deleted,
            ),
            ("shell.delivery", DELIVERY, done.deliveries_deleted),
            ("shell.delivery_stale", DELIVERY, done.deliveries_abandoned),
            (
                "shell.tool_request",
                TOOL_REQUEST,
                done.tool_requests_deleted,
            ),
            (
                "shell.push_subscription",
                PUSH_SUBSCRIPTION,
                done.push_subscriptions_deleted,
            ),
            ("shell.test_proposal", PROPOSAL, done.test_proposals_deleted),
            ("shell.proposal", PROPOSAL, done.proposals_deleted),
        ] {
            if cutoffs.cutoff(rule).is_some() {
                report.add(rule, store, n);
            }
        }
        Ok(report)
    }
}
