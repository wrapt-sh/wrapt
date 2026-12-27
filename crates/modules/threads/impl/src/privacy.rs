//! Threads' C15 privacy handler and registry entry (ADR-0019, SV7 plan D3, D5, D6 and D11
//! "threads").
//!
//! * **Shared records**: threads are kept in both modes. Free text is redacted wherever the
//!   subject's identifiers occur: the thread's `title`, `goal`, `result`, `failure_detail`,
//!   `context_text` and a first message held for its files, `first_input_draft` (and its graph title), every event's `payload` and `actor` in all monthly
//!   partitions and the default partition, the strings of `event_blob`, `driver_command`
//!   payloads, approvals, `context_ref` notes and `pooled_acceptance` notes.
//!   Redaction bumps `version` and emits no event and no activity.
//! * **Transcript copies that cannot be redacted**: the session archives of every *affected*
//!   thread (one where text was redacted, or one the subject owns or created) are deleted, and
//!   so are their console recordings (through [`ConsoleService::purge_thread_recordings`]).
//! * **Own records**: in [`EraseMode::Delete`] the subject's personal seat (bucket, credential,
//!   usage and released leases), freeze row and handovers are deleted; in `Pseudonymize` they stay
//!   (keyed by the user id). A seat with a live lease is reported `pending` and removed on a
//!   later run, once the lease is released.
//! * **Legal holds**: held threads are skipped by `erase` (reported `Retained`) and by `expire`.
//! * [`PrivacyHandler::expire`] runs `threads.transcripts`: events, blobs, receipts, driver
//!   commands, resolved approvals and session archives older than the cutoff, except those of
//!   held threads. It also runs `threads.trash` (the trash module): threads that sat in the
//!   trash past the horizon go with every child row and their graph entity, skipping held and
//!   running threads. [`crate::sweeps::event_partitions`] then drops the partitions that are empty.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use jiff::SignedDuration;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_graph::{EntityAcl, EntityMetaPatch, GraphError};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::{SCHEMA, ThreadsDeps};

/// The module name of the entry.
pub const MODULE: &str = "threads";

const THREAD: &str = "threads.thread";
const EVENT: &str = "threads.event";
const BLOB: &str = "threads.event_blob";
const COMMAND: &str = "threads.driver_command";
const APPROVAL: &str = "threads.approval";
const SUBAGENT: &str = "threads.subagent";
const CONTEXT: &str = "threads.context_ref";
const ACCEPTANCE: &str = "threads.pooled_acceptance";
const ARCHIVE: &str = "threads.session_archive";
const ARCHIVE_PART: &str = "threads.session_archive_part";
const RECEIPT: &str = "threads.event_receipt";
const BUCKET: &str = "threads.capacity_bucket";
const CREDENTIAL: &str = "threads.pool_credential";
const LEASE: &str = "threads.pool_lease";
const USAGE: &str = "threads.pool_usage";
const FREEZE: &str = "threads.user_freeze";
const HANDOVER: &str = "threads.thread_handover";
const MEMBER: &str = "threads.thread_member";
const PROFILE: &str = "threads.runner_profile";
const PROJECT_SETTING: &str = "threads.project_setting";
const PAIRING: &str = "threads.runner_pairing";
const PAIRING_TOKEN: &str = "threads.runner_pairing_token";
const CLOUD_SERVER: &str = "threads.cloud_server";
const CLOUD_SERVER_MEMBER: &str = "threads.cloud_server_member";
const AI_PAYER: &str = "threads.ai_payer";
const MESSAGE_ATTACHMENT: &str = "threads.message_attachment";
const CONSOLE: &str = "console.recordings";

/// The rule key of the transcript retention.
pub const TRANSCRIPTS_RULE: &str = "threads.transcripts";
/// The rule key of the thread trash.
pub const TRASH_RULE: &str = "threads.trash";

/// Rows rewritten per transaction.
const PAGE: i64 = 200;
/// Blobs rewritten per transaction (they can be large).
const BLOB_PAGE: i64 = 20;
/// Rows deleted per transaction by `expire`.
const DELETE_PAGE: i64 = 5_000;
/// `threads.thread.title` and the graph title hold at most this many characters.
const TITLE_CHARS: usize = 255;
/// `threads.thread.failure_detail` holds at most this many characters.
const DETAIL_CHARS: usize = 2_000;
/// `threads.thread.goal` and `result` hold at most this many bytes.
const TEXT_BYTES: usize = 102_400;
/// `threads.thread.context_text` holds at most this many bytes.
const CONTEXT_BYTES: usize = 204_800;
/// `threads.context_ref.note` holds at most this many characters.
const NOTE_CHARS: usize = 1_000;
/// `threads.approval.message` and `pooled_acceptance.note` hold at most this many characters.
const MESSAGE_CHARS: usize = 2_000;
/// `threads.pooled_acceptance.reference` holds at most this many characters.
const REFERENCE_CHARS: usize = 500;
/// How long a seat with a live lease may wait for its release before the task gives up.
const SEAT_WAIT_DAYS: i64 = 30;

/// The Threads registry entry: every table of the `threads` schema, the retention rules and the
/// handler. The partitioned parent `threads.event` stands for its monthly partitions.
#[must_use]
pub fn privacy_entry(handler: Arc<ThreadsPrivacy>) -> PrivacyEntry {
    let trash = match handler.trash_days {
        0 => Retention::Indefinite,
        days => Retention::Days(days),
    };
    PrivacyEntry::new(MODULE)
        .phase(Phase::Source)
        .category(CategoryUse::new(
            Category::AgentTranscripts,
            "Run agentic sessions: the conversation (messages, tool input and output, large outputs), which files each message attached, the subagents the agent started (their kind and what each was asked), commands sent to the driver, approvals asked of a person, and the agent's own session files",
            LegalBasis::LegitimateInterest,
            &[
                EVENT,
                "threads.event_default",
                BLOB,
                RECEIPT,
                COMMAND,
                APPROVAL,
                SUBAGENT,
                ARCHIVE,
                ARCHIVE_PART,
                MESSAGE_ATTACHMENT,
            ],
        ))
        .category(CategoryUse::new(
            Category::Work,
            "Track a thread: its title, goal, result, owner and members, the context it was given, repositories, pull requests, handovers, usage, the skills library and the skills each project starts with",
            LegalBasis::LegitimateInterest,
            &[
                THREAD,
                MEMBER,
                CONTEXT,
                "threads.thread_source",
                "threads.thread_repo",
                "threads.pr_link",
                "threads.thread_usage",
                "threads.thread_handover",
                "threads.skill",
                "threads.skill_version",
                "threads.skill_file",
                "threads.project_skillset",
                "threads.project_skillset_setting",
                "threads.thread_skill",
                PROJECT_SETTING,
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Allocate agent capacity to the people who use it: seat holders, leases, usage and freezes, who accepted pooled capacity, and who chose who pays for AI",
            LegalBasis::LegitimateInterest,
            &[
                BUCKET,
                LEASE,
                USAGE,
                FREEZE,
                ACCEPTANCE,
                AI_PAYER,
                "threads.sandbox",
                "threads.provision_step",
            ],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Name the people who may pick a runner profile and who acknowledged one that serves several people",
            LegalBasis::LegitimateInterest,
            &[PROFILE],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record which machine was paired as a runner and by whom (the person who paired it, confirmed it or ended the pairing), and the one-time tokens an administrator created to pair a server",
            LegalBasis::LegitimateInterest,
            &[PAIRING, PAIRING_TOKEN],
        ))
        .category(CategoryUse::new(
            Category::Staff,
            "Record the cloud servers Wrapt created for runners and by whom: the person who asked for one, asked to destroy it and destroyed it",
            LegalBasis::LegitimateInterest,
            &[CLOUD_SERVER],
        ))
        .category(CategoryUse::new(
            Category::Secrets,
            "Hold a seat's sealed credential so threads can use the holder's agent subscription",
            LegalBasis::LegitimateInterest,
            &[CREDENTIAL],
        ))
        .not_personal(&[
            "threads.thread_harness",
            "threads.capacity_quota",
            "threads.processed_event",
            "threads.migration_state",
            "threads.runner_lease",
            "threads.runner_binding",
            // The runner profiles a cloud server serves: key fingerprints and backend ids.
            CLOUD_SERVER_MEMBER,
            // The instance's own link key (OV4c): one row, sealed; no personal data.
            "threads.runner_link_key",
            // The check suites of a linked pull request's head (TC9b): suite ids, GitHub's status
            // and conclusion, run counts; deleted with their link.
            "threads.pr_check_suite",
            // The models the agent CLIs on this computer list (OS5b-1): ids, labels, versions and
            // the last attempt's error; no person.
            "threads.agent_catalog",
        ])
        .rule(RetentionRule::new(
            TRANSCRIPTS_RULE,
            Category::AgentTranscripts,
            "conversation events and their blobs, receipts, subagents, driver commands, resolved approvals and session archives",
            Retention::Months(12),
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            TRASH_RULE,
            Category::Work,
            "threads in the trash, after they were deleted, with everything they hold",
            trash,
            Enforcement::Sweeper,
        ))
        .rule(RetentionRule::new(
            "threads.snapshots",
            Category::Work,
            "workspace snapshots of threads finished for 30 days",
            Retention::Days(30),
            Enforcement::ModuleJob("threads.tiering"),
        ))
        // The retention job runs while the plugin is disabled or in maintenance (ADR-0115 A2).
        .maintenance_jobs(&[crate::retention_logs::KIND])
        .handler(handler)
}

/// Threads' side of the C15 operations.
#[derive(Clone)]
pub struct ThreadsPrivacy {
    pub(crate) deps: ThreadsDeps,
    /// Days a thread stays in the trash before it is purged; 0 keeps it.
    trash_days: u32,
}

impl std::fmt::Debug for ThreadsPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsPrivacy").finish_non_exhaustive()
    }
}

pub(crate) fn unavailable(_: impl std::fmt::Debug) -> PrivacyError {
    // The cause can name row content, so it is not repeated.
    PrivacyError::Unavailable("the threads store is unavailable".to_owned())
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

/// Records `n` held rows of `store` as retained; nothing when `n` is zero.
fn retain(report: &mut EraseReport, store: &str, n: u64) {
    if n > 0 {
        report.add(
            store,
            EraseAction::Retained {
                reason: "legal hold".to_owned(),
            },
            n,
        );
    }
}

/// `text` cut to at most `max` characters.
fn cut_chars(text: String, max: usize) -> String {
    if text.chars().count() <= max {
        text
    } else {
        text.chars().take(max).collect()
    }
}

/// `text` cut at a character boundary to at most `max` bytes.
fn cut_bytes(mut text: String, max: usize) -> String {
    if text.len() > max {
        let mut end = max;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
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

/// What one redaction pass did.
#[derive(Default)]
struct Pass {
    redacted: u64,
    held: u64,
}

/// The threads a run touched: those whose text was redacted (their transcript copies must go) and
/// those a legal hold kept from it.
#[derive(Default)]
struct Touched {
    affected: BTreeSet<Uuid>,
    held: BTreeSet<Uuid>,
    /// Discovery only: the passes collect the threads but change no row.
    discover: bool,
}

impl Touched {
    /// Notes a changed row of `thread`, or a held one.
    fn note(&mut self, cx: &PrivacyCtx, thread: Uuid) -> bool {
        if cx.holds.is_held(thread) {
            self.held.insert(thread);
            false
        } else {
            self.affected.insert(thread);
            true
        }
    }
}

/// The ACL an export row carries: the thread's graph entity, with every data class a reader must
/// hold (`EntityAcl::classes`, ADR-0009 multi-class entities). An entity the graph no longer
/// knows is withheld from everyone.
fn acl_of(acls: &HashMap<Uuid, EntityAcl>, thread: Uuid) -> RowAcl {
    match acls.get(&thread) {
        Some(e) => RowAcl {
            visibility: match e.acl.visibility {
                Visibility::Org => RowVisibility::Org,
                Visibility::Restricted => RowVisibility::Restricted,
            },
            principals: e.acl.principals.clone(),
            data_classes: e.classes.iter().collect(),
            entity_id: Some(thread),
        },
        None => RowAcl {
            visibility: RowVisibility::Restricted,
            principals: Vec::new(),
            data_classes: Vec::new(),
            entity_id: Some(thread),
        },
    }
}

type ApprovalText = (Uuid, Uuid, Value, Option<String>, Option<String>);

type ThreadText = (
    Uuid,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
);

impl ThreadsPrivacy {
    /// A handler over Threads' platform handles.
    #[must_use]
    pub fn new(deps: ThreadsDeps) -> Self {
        Self {
            deps,
            trash_days: 0,
        }
    }

    /// The days a thread stays in the trash before the sweeper purges it with everything it
    /// holds; 0 (the default) keeps trashed threads.
    #[must_use]
    pub fn with_trash_days(mut self, days: u32) -> Self {
        self.trash_days = days;
        self
    }

    pub(crate) async fn begin(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        authorize(cx)?;
        Tx::begin(&self.deps.db, SCHEMA, &cx.ctx)
            .await
            .map_err(unavailable)
    }

    /// The ids of the threads the subject owns or created.
    async fn own_threads(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Uuid>, PrivacyError> {
        if s.user_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin(cx).await?;
        let ids = sqlx::query_scalar(
            "SELECT id FROM threads.thread WHERE owner_id = ANY($1) OR created_by = ANY($1) \
             ORDER BY id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(ids)
    }

    async fn redact_threads(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<ThreadText> = sqlx::query_as(
                "SELECT id, title, goal, result, failure_detail, context_text, first_input_draft \
                 FROM threads.thread \
                 WHERE id > $2 AND (title ILIKE ANY($1) OR goal ILIKE ANY($1) \
                     OR result ILIKE ANY($1) OR failure_detail ILIKE ANY($1) \
                     OR context_text ILIKE ANY($1) OR first_input_draft ILIKE ANY($1)) \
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
            for (id, title, goal, result, detail, context, draft) in rows {
                let (mut title, mut goal, mut context) = (Some(title), Some(goal), Some(context));
                let (mut result, mut detail, mut draft) = (result, detail, draft);
                let changed = n.text(&mut title)
                    | n.text(&mut goal)
                    | n.text(&mut result)
                    | n.text(&mut detail)
                    | n.text(&mut context)
                    | n.text(&mut draft);
                if !changed {
                    continue;
                }
                if !touched.note(cx, id) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                let title = cut_chars(title.unwrap_or_default(), TITLE_CHARS);
                sqlx::query(
                    "UPDATE threads.thread SET title = $2, goal = $3, result = $4, \
                     failure_detail = $5, context_text = $6, first_input_draft = $7, \
                     version = version + 1 WHERE id = $1",
                )
                .bind(id)
                .bind(&title)
                .bind(cut_bytes(goal.unwrap_or_default(), TEXT_BYTES))
                .bind(result.map(|r| cut_bytes(r, TEXT_BYTES)))
                .bind(detail.map(|d| cut_chars(d, DETAIL_CHARS)))
                .bind(cut_bytes(context.unwrap_or_default(), CONTEXT_BYTES))
                .bind(draft)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                // The graph title mirrors the thread's; an ACL-less patch emits no event.
                match self
                    .deps
                    .graph
                    .update_entity(
                        &mut tx,
                        id,
                        EntityMetaPatch {
                            title: Some(title),
                            ..EntityMetaPatch::default()
                        },
                    )
                    .await
                {
                    Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                    Err(e) => return Err(unavailable(e)),
                }
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Events, in every monthly partition and the default one (the parent routes by key).
    async fn redact_events(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let (mut after, mut after_seq, mut after_at) = (
            Uuid::nil(),
            -1_i64,
            Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
        );
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, i64, Timestamp, Option<Value>, Value)> = sqlx::query_as(
                "SELECT thread_id, seq, at, actor, payload FROM threads.event \
                 WHERE (thread_id, seq, at) > ($2, $3, $4) \
                     AND (payload::text ILIKE ANY($1) OR actor::text ILIKE ANY($1)) \
                 ORDER BY thread_id, seq, at LIMIT $5 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(after_seq)
            .bind(after_at)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&(last, last_seq, last_at, ..)) = rows.last() else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (thread, seq, at, mut actor, payload) in rows {
                let mut payload = Some(payload);
                let changed = n.json(&mut actor) | n.json(&mut payload);
                if !changed {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                sqlx::query(
                    "UPDATE threads.event SET actor = $4, payload = $5 \
                     WHERE thread_id = $1 AND seq = $2 AND at = $3",
                )
                .bind(thread)
                .bind(seq)
                .bind(at)
                .bind(actor)
                .bind(payload.unwrap_or(Value::Null))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_seq, after_at) = (last, last_seq, last_at);
        }
    }

    /// The strings of large event fields (`event_blob.content` holds UTF-8 text).
    async fn redact_blobs(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
                "SELECT id, thread_id, convert_from(content, 'UTF8') FROM threads.event_blob \
                 WHERE id > $2 AND convert_from(content, 'UTF8') ILIKE ANY($1) \
                 ORDER BY id LIMIT $3 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(BLOB_PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(last) = rows.last().map(|r| r.0) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (id, thread, text) in rows {
                let mut text = Some(text);
                if !n.text(&mut text) {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                let bytes = text.unwrap_or_default().into_bytes();
                sqlx::query("UPDATE threads.event_blob SET content = $2, bytes = $3 WHERE id = $1")
                    .bind(id)
                    .bind(&bytes)
                    .bind(i64::try_from(bytes.len()).unwrap_or(i64::MAX))
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    async fn redact_commands(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let (mut after, mut after_seq) = (Uuid::nil(), -1_i64);
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, i64, Value)> = sqlx::query_as(
                "SELECT thread_id, seq, payload FROM threads.driver_command \
                 WHERE (thread_id, seq) > ($2, $3) AND payload::text ILIKE ANY($1) \
                 ORDER BY thread_id, seq LIMIT $4 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(after_seq)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some(&(last, last_seq, _)) = rows.last() else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (thread, seq, payload) in rows {
                let mut payload = Some(payload);
                if !n.json(&mut payload) {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                sqlx::query(
                    "UPDATE threads.driver_command SET payload = $3 \
                     WHERE thread_id = $1 AND seq = $2",
                )
                .bind(thread)
                .bind(seq)
                .bind(payload.unwrap_or(Value::Null))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_seq) = (last, last_seq);
        }
    }

    async fn redact_approvals(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<ApprovalText> = sqlx::query_as(
                "SELECT id, thread_id, request, tool, message FROM threads.approval \
                 WHERE id > $2 AND (request::text ILIKE ANY($1) OR tool ILIKE ANY($1) \
                     OR message ILIKE ANY($1)) \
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
            for (id, thread, request, mut tool, mut message) in rows {
                let mut request = Some(request);
                let changed = n.json(&mut request) | n.text(&mut tool) | n.text(&mut message);
                if !changed {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                sqlx::query(
                    "UPDATE threads.approval SET request = $2, tool = $3, message = $4 \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(request.unwrap_or(Value::Null))
                .bind(tool)
                .bind(message.map(|m| cut_chars(m, MESSAGE_CHARS)))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// The subagents' kind and title (what the agent was asked to do, written by the agent).
    async fn redact_subagents(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let (mut after, mut after_id) = (Uuid::nil(), String::new());
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, String, String, String)> = sqlx::query_as(
                "SELECT thread_id, tool_use_id, kind, title FROM threads.subagent \
                 WHERE (thread_id, tool_use_id) > ($2, $3) \
                     AND (kind ILIKE ANY($1) OR title ILIKE ANY($1)) \
                 ORDER BY thread_id, tool_use_id LIMIT $4 FOR UPDATE",
            )
            .bind(&n.patterns)
            .bind(after)
            .bind(&after_id)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let Some((last, last_id)) = rows.last().map(|r| (r.0, r.1.clone())) else {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(pass);
            };
            for (thread, id, kind, title) in rows {
                let (mut kind, mut title) = (Some(kind), Some(title));
                let changed = n.text(&mut kind) | n.text(&mut title);
                if !changed {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                sqlx::query(
                    "UPDATE threads.subagent SET kind = $3, title = $4 \
                     WHERE thread_id = $1 AND tool_use_id = $2",
                )
                .bind(thread)
                .bind(&id)
                .bind(cut_chars(kind.unwrap_or_default(), 100))
                .bind(cut_chars(title.unwrap_or_default(), 500))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            (after, after_id) = (last, last_id);
        }
    }

    async fn redact_context(
        &self,
        cx: &PrivacyCtx,
        n: &Needles,
        touched: &mut Touched,
    ) -> Result<Pass, PrivacyError> {
        let mut pass = Pass::default();
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
                "SELECT id, thread_id, note FROM threads.context_ref \
                 WHERE id > $2 AND note ILIKE ANY($1) ORDER BY id LIMIT $3 FOR UPDATE",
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
            for (id, thread, note) in rows {
                let mut note = Some(note);
                if !n.text(&mut note) {
                    continue;
                }
                if !touched.note(cx, thread) {
                    pass.held += 1;
                    continue;
                }
                if touched.discover {
                    continue;
                }
                sqlx::query("UPDATE threads.context_ref SET note = $2 WHERE id = $1")
                    .bind(id)
                    .bind(cut_chars(note.unwrap_or_default(), NOTE_CHARS))
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                pass.redacted += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Pooled acceptances are not thread-bound, so no hold applies to them.
    async fn redact_acceptances(&self, cx: &PrivacyCtx, n: &Needles) -> Result<u64, PrivacyError> {
        let mut total = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
                "SELECT id, note, reference FROM threads.pooled_acceptance \
                 WHERE id > $2 AND (note ILIKE ANY($1) OR reference ILIKE ANY($1)) \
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
                return Ok(total);
            };
            for (id, note, reference) in rows {
                let (mut note, mut reference) = (Some(note), Some(reference));
                let changed = n.text(&mut note) | n.text(&mut reference);
                if !changed {
                    continue;
                }
                sqlx::query(
                    "UPDATE threads.pooled_acceptance SET note = $2, reference = $3 WHERE id = $1",
                )
                .bind(id)
                .bind(cut_chars(note.unwrap_or_default(), MESSAGE_CHARS))
                .bind(cut_chars(reference.unwrap_or_default(), REFERENCE_CHARS))
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                total += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Seats of any sharing mode that carry the subject's email, in the account email or in the
    /// label made from it: the email is cleared and a label that held it becomes the default
    /// label without it (the plan alone, or `<Provider> seat N`).
    async fn redact_buckets(&self, cx: &PrivacyCtx, n: &Needles) -> Result<u64, PrivacyError> {
        let mut total = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let rows: Vec<(Uuid, String, String, String, Option<String>, bool)> = sqlx::query_as(
                "SELECT id, label, provider, plan, account_email, label_auto \
                 FROM threads.capacity_bucket \
                 WHERE id > $2 AND removed_at IS NULL \
                   AND (account_email ILIKE ANY($1) OR label ILIKE ANY($1)) \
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
                return Ok(total);
            };
            for (id, label, provider, plan, email, auto) in rows {
                let mut email_text = email.clone();
                let email_hit = n.text(&mut email_text);
                let mut label_text = Some(label);
                let label_hit = n.text(&mut label_text);
                if !email_hit && !label_hit {
                    continue;
                }
                let new_label = if label_hit {
                    let provider = provider.parse().map_err(|_| unavailable("provider"))?;
                    let known = (auto && !plan.is_empty()).then_some(plan.as_str());
                    Some(
                        crate::pool::admin::generated_label(
                            &mut tx,
                            provider,
                            known,
                            None,
                            Some(id),
                        )
                        .await
                        .map_err(unavailable)?,
                    )
                } else {
                    None
                };
                sqlx::query(
                    "UPDATE threads.capacity_bucket SET \
                         account_email = CASE WHEN $2 THEN NULL ELSE account_email END, \
                         label = COALESCE($3, label), version = version + 1, updated_at = now() \
                     WHERE id = $1",
                )
                .bind(id)
                .bind(email_hit)
                .bind(new_label)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                total += 1;
            }
            tx.commit().await.map_err(unavailable)?;
            after = last;
        }
    }

    /// Deletes the session archives of `threads` and purges their console recordings. Returns
    /// the number of archive rows and of console chunks deleted.
    async fn purge_transcript_copies(
        &self,
        cx: &PrivacyCtx,
        threads: &[Uuid],
    ) -> Result<(u64, u64), PrivacyError> {
        if threads.is_empty() {
            return Ok((0, 0));
        }
        let mut archives = 0;
        for chunk in threads.chunks(200) {
            let mut tx = self.begin(cx).await?;
            for id in chunk {
                archives += crate::sandbox::purge_session_archives(
                    &mut tx,
                    wrapt_threads_api::ThreadId::from_uuid(*id),
                )
                .await
                .map_err(unavailable)?;
            }
            tx.commit().await.map_err(unavailable)?;
        }
        let chunks = self
            .deps
            .console
            .purge_thread_recordings(&cx.ctx, threads)
            .await
            .map_err(unavailable)?;
        Ok((archives, chunks))
    }

    /// Removes the subject from runner profiles (OS4b): out of `allowed_for.users`, and
    /// no longer the person who acknowledged or last changed one. The profile and its
    /// configuration stay.
    async fn scrub_profiles(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<u64, PrivacyError> {
        let ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let mut tx = self.begin(cx).await?;
        let n = sqlx::query(
            "UPDATE threads.runner_profile SET
                allowed_for = jsonb_set(allowed_for, '{users}', COALESCE((
                    SELECT jsonb_agg(u) FROM jsonb_array_elements(allowed_for->'users') u
                    WHERE (u #>> '{}') <> ALL($2)), '[]'::jsonb)),
                acknowledged_by = CASE WHEN acknowledged_by = ANY($1) THEN NULL ELSE acknowledged_by END,
                updated_by = CASE WHEN updated_by = ANY($1) THEN NULL ELSE updated_by END
             WHERE acknowledged_by = ANY($1) OR updated_by = ANY($1) OR allowed_for->'users' ?| $2",
        )
        .bind(&s.user_ids)
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(n)
    }

    /// No longer names the subject as the person who chose who pays for AI. The choice stays.
    async fn scrub_ai_payer(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let n =
            sqlx::query("UPDATE threads.ai_payer SET chosen_by = NULL WHERE chosen_by = ANY($1)")
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(n)
    }

    /// No longer names the subject as the person who last changed a project's default runner.
    /// The default itself stays.
    async fn scrub_project_settings(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let n = sqlx::query(
            "UPDATE threads.project_setting SET updated_by = NULL WHERE updated_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(n)
    }

    /// No longer names the subject as the person who paired, confirmed or ended a pairing of a
    /// machine (OV4b). The pairing itself stays: it is the record of which machine a runner is.
    /// The one-time pairing tokens the subject created are deleted: they are credentials with a
    /// 60-minute life that nothing else refers to, and they cannot be kept without their
    /// creator.
    async fn scrub_pairings(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<(u64, u64), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let pairings = sqlx::query(
            "UPDATE threads.runner_pairing SET
                created_by = CASE WHEN created_by = ANY($1) THEN NULL ELSE created_by END,
                confirmed_by = CASE WHEN confirmed_by = ANY($1) THEN NULL ELSE confirmed_by END,
                ended_by = CASE WHEN ended_by = ANY($1) THEN NULL ELSE ended_by END
             WHERE created_by = ANY($1) OR confirmed_by = ANY($1) OR ended_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        let tokens =
            sqlx::query("DELETE FROM threads.runner_pairing_token WHERE created_by = ANY($1)")
                .bind(&s.user_ids)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok((pairings, tokens))
    }

    /// No longer names the subject as the person who asked for a cloud server, asked to destroy
    /// it or destroyed it (OV4d). The server row stays: it is the record of what Wrapt created
    /// and paid for.
    async fn scrub_cloud_servers(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<u64, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let n = sqlx::query(
            "UPDATE threads.cloud_server SET
                created_by = CASE WHEN created_by = ANY($1) THEN NULL ELSE created_by END,
                destroy_requested_by =
                    CASE WHEN destroy_requested_by = ANY($1) THEN NULL ELSE destroy_requested_by END,
                destroyed_by = CASE WHEN destroyed_by = ANY($1) THEN NULL ELSE destroyed_by END
             WHERE created_by = ANY($1) OR destroy_requested_by = ANY($1) OR destroyed_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(n)
    }

    /// The subject's own records (`Delete` mode): the personal seat, the freeze row and
    /// handovers.
    async fn delete_own(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        report: &mut EraseReport,
    ) -> Result<(), PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let freezes = sqlx::query("DELETE FROM threads.user_freeze WHERE user_id = ANY($1)")
            .bind(&s.user_ids)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        report.add(FREEZE, EraseAction::Deleted, freezes);

        // Handovers of held threads stay with them.
        let held: Vec<Uuid> = cx.holds.iter().collect();
        let handovers = sqlx::query(
            "DELETE FROM threads.thread_handover \
             WHERE (from_user = ANY($1) OR to_user = ANY($1) OR requested_by = ANY($1)) \
                 AND NOT thread_id = ANY($2)",
        )
        .bind(&s.user_ids)
        .bind(&held)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        report.add(HANDOVER, EraseAction::Deleted, handovers);
        let held_handovers: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM threads.thread_handover \
             WHERE (from_user = ANY($1) OR to_user = ANY($1) OR requested_by = ANY($1)) \
                 AND thread_id = ANY($2)",
        )
        .bind(&s.user_ids)
        .bind(&held)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        retain(report, HANDOVER, count(held_handovers));

        // Personal seats: a bucket held by the subject, with its credential, usage and released
        // leases. A bucket whose lease is still live waits for the release.
        let buckets: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM threads.capacity_bucket \
             WHERE sharing = 'personal' AND holder_id = ANY($1) ORDER BY id FOR UPDATE",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (mut gone, mut waiting) = (0_u64, 0_u64);
        let (mut credentials, mut leases, mut usage) = (0_u64, 0_u64, 0_u64);
        for bucket in buckets {
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.pool_lease \
                 WHERE bucket_id = $1 AND state <> 'released')",
            )
            .bind(bucket)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            if live {
                waiting += 1;
                continue;
            }
            leases += sqlx::query("DELETE FROM threads.pool_lease WHERE bucket_id = $1")
                .bind(bucket)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            usage += sqlx::query("DELETE FROM threads.pool_usage WHERE bucket_id = $1")
                .bind(bucket)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            credentials += sqlx::query("DELETE FROM threads.pool_credential WHERE bucket_id = $1")
                .bind(bucket)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            sqlx::query("DELETE FROM threads.capacity_bucket WHERE id = $1")
                .bind(bucket)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            gone += 1;
        }
        tx.commit().await.map_err(unavailable)?;
        report.add(BUCKET, EraseAction::Deleted, gone);
        report.add(CREDENTIAL, EraseAction::Deleted, credentials);
        report.add(LEASE, EraseAction::Deleted, leases);
        report.add(USAGE, EraseAction::Deleted, usage);
        let until = Timestamp::from_jiff(
            cx.ctx.now().as_jiff() + SignedDuration::from_hours(24 * SEAT_WAIT_DAYS),
        );
        report.add_pending(BUCKET, waiting, Some(until));
        Ok(())
    }

    /// Deletes rows of `table` older than `before` (by `column`) in pages, skipping held
    /// threads; `extra` narrows the rows and `key` names the primary key columns.
    #[allow(clippy::too_many_arguments)] // one table description, split over plain parameters
    async fn expire_table(
        &self,
        cx: &PrivacyCtx,
        table: &str,
        key: &[&str],
        column: &str,
        extra: &str,
        before: Timestamp,
        cutoffs: &Cutoffs,
    ) -> Result<u64, PrivacyError> {
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        let cols = key.join(", ");
        let join: String = key
            .iter()
            .map(|k| format!("t.{k} = d.{k}"))
            .collect::<Vec<_>>()
            .join(" AND ");
        // Table and column names are constants of this module, never input.
        let sql = format!(
            "DELETE FROM {table} t USING ( \
                 SELECT {cols} FROM {table} \
                 WHERE {column} < $1 AND NOT thread_id = ANY($2) {extra} LIMIT $3 \
             ) d WHERE {join}"
        );
        let mut total = 0;
        loop {
            let mut tx = self.begin(cx).await?;
            let n = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .bind(before)
                .bind(&held)
                .bind(DELETE_PAGE)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?
                .rows_affected();
            tx.commit().await.map_err(unavailable)?;
            total += n;
            if n < u64::try_from(DELETE_PAGE).unwrap_or(u64::MAX) {
                return Ok(total);
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct OwnedThread {
    id: Uuid,
    number: i64,
    title: String,
    created_at: String,
    updated_at: String,
    status: String,
    owned: bool,
}

#[async_trait]
impl PrivacyHandler for ThreadsPrivacy {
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
        let row = sqlx::query(
            "SELECT \
                 (SELECT count(*) FROM threads.thread WHERE owner_id = ANY($1) OR created_by = ANY($1)), \
                 (SELECT count(*) FROM threads.thread WHERE title ILIKE ANY($2) OR goal ILIKE ANY($2) \
                     OR result ILIKE ANY($2) OR failure_detail ILIKE ANY($2) OR context_text ILIKE ANY($2) \
                     OR first_input_draft ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.event WHERE payload::text ILIKE ANY($2) OR actor::text ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.event_blob WHERE convert_from(content, 'UTF8') ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.driver_command WHERE created_by = ANY($1)), \
                 (SELECT count(*) FROM threads.driver_command WHERE payload::text ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.approval WHERE decided_by = ANY($1)), \
                 (SELECT count(*) FROM threads.approval WHERE request::text ILIKE ANY($2) \
                     OR tool ILIKE ANY($2) OR message ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.context_ref WHERE note ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.pooled_acceptance WHERE note ILIKE ANY($2) OR reference ILIKE ANY($2)), \
                 (SELECT count(*) FROM threads.session_archive a JOIN threads.thread t ON t.id = a.thread_id \
                     WHERE t.owner_id = ANY($1) OR t.created_by = ANY($1)), \
                 (SELECT count(*) FROM threads.user_freeze WHERE user_id = ANY($1)), \
                 (SELECT count(*) FROM threads.thread_handover \
                     WHERE from_user = ANY($1) OR to_user = ANY($1) OR requested_by = ANY($1)), \
                 (SELECT count(*) FROM threads.capacity_bucket WHERE sharing = 'personal' AND holder_id = ANY($1)), \
                 (SELECT count(*) FROM threads.thread_member WHERE user_id = ANY($1)), \
                 (SELECT count(*) FROM threads.pr_link WHERE linked_by = ANY($1)), \
                 (SELECT count(*) FROM threads.capacity_bucket \
                     WHERE removed_at IS NULL AND (account_email ILIKE ANY($2) OR label ILIKE ANY($2))), \
                 (SELECT count(*) FROM threads.runner_profile WHERE acknowledged_by = ANY($1) \
                     OR updated_by = ANY($1) OR allowed_for->'users' ?| $3), \
                 (SELECT count(*) FROM threads.project_setting WHERE updated_by = ANY($1)), \
                 (SELECT count(*) FROM threads.runner_pairing WHERE created_by = ANY($1) \
                     OR confirmed_by = ANY($1) OR ended_by = ANY($1)), \
                 (SELECT count(*) FROM threads.runner_pairing_token WHERE created_by = ANY($1)), \
                 (SELECT count(*) FROM threads.ai_payer WHERE chosen_by = ANY($1)), \
                 (SELECT count(*) FROM threads.cloud_server WHERE created_by = ANY($1) \
                     OR destroy_requested_by = ANY($1) OR destroyed_by = ANY($1)), \
                 (SELECT count(*) FROM threads.subagent WHERE kind ILIKE ANY($2) OR title ILIKE ANY($2))",
        )
        .bind(&s.user_ids)
        .bind(&needles.patterns)
        .bind(s.user_ids.iter().map(Uuid::to_string).collect::<Vec<_>>())
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut c = [0_i64; 24];
        for (i, slot) in c.iter_mut().enumerate() {
            *slot = row.try_get(i).map_err(unavailable)?;
        }
        tx.rollback().await.map_err(unavailable)?;
        let mut out = Vec::new();
        for (store, relation, n) in [
            (THREAD, "owner", c[0]),
            (THREAD, "text", c[1]),
            (EVENT, "text", c[2]),
            (BLOB, "text", c[3]),
            (COMMAND, "created_by", c[4]),
            (COMMAND, "text", c[5]),
            (APPROVAL, "decided_by", c[6]),
            (APPROVAL, "text", c[7]),
            (CONTEXT, "text", c[8]),
            (ACCEPTANCE, "text", c[9]),
            (ARCHIVE, "owner", c[10]),
            (FREEZE, "user", c[11]),
            (HANDOVER, "participant", c[12]),
            (BUCKET, "holder", c[13]),
            (MEMBER, "member", c[14]),
            ("threads.pr_link", "linked_by", c[15]),
            (BUCKET, "text", c[16]),
            (PROFILE, "person", c[17]),
            (PROJECT_SETTING, "updated_by", c[18]),
            (PAIRING, "person", c[19]),
            (PAIRING_TOKEN, "created_by", c[20]),
            (AI_PAYER, "chosen_by", c[21]),
            (CLOUD_SERVER, "person", c[22]),
            (SUBAGENT, "text", c[23]),
        ] {
            if n > 0 {
                out.push(Finding {
                    store: store.to_owned(),
                    relation: relation.to_owned(),
                    count: count(n),
                });
            }
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let threads: Vec<OwnedThread> = sqlx::query_as(
            "SELECT id, number, title, created_at::text AS created_at, \
                 updated_at::text AS updated_at, status, owner_id = ANY($1) AS owned \
             FROM threads.thread WHERE owner_id = ANY($1) OR created_by = ANY($1) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let text_ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let messages: Vec<(Uuid, i64, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT t.id, t.number, e.seq, e.at::text, e.payload->>'text' \
             FROM threads.event e JOIN threads.thread t ON t.id = e.thread_id \
             WHERE e.kind = 'message.user' AND e.payload->>'by' = ANY($1) \
             ORDER BY e.at, t.number, e.seq",
        )
        .bind(&text_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut ids: Vec<Uuid> = threads
            .iter()
            .map(|t| t.id)
            .chain(messages.iter().map(|m| m.0))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let acls = self
            .deps
            .graph
            .entity_acl_any(&mut tx, &ids)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;

        let thread_rows: Vec<ExportRow> = threads
            .into_iter()
            .map(|t| ExportRow {
                acl: Some(acl_of(&acls, t.id)),
                data: json!({
                    "ref": format!("{}-{}", wrapt_threads_api::PREFIX, t.number),
                    "title": t.title,
                    "status": t.status,
                    "created_at": t.created_at,
                    "updated_at": t.updated_at,
                    "relation": if t.owned { "owner" } else { "creator" },
                }),
            })
            .collect();
        let message_rows: Vec<ExportRow> = messages
            .into_iter()
            .map(|(thread, number, seq, at, text)| ExportRow {
                acl: Some(acl_of(&acls, thread)),
                data: json!({
                    "ref": format!("{}-{number}", wrapt_threads_api::PREFIX),
                    "seq": seq,
                    "at": at,
                    "text": text,
                }),
            })
            .collect();
        // Seats that carry the subject's email (any sharing mode), for administrators.
        let needles = Needles::new(s)?;
        let mut tx = self.begin(cx).await?;
        let seats: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT label, plan, sharing, account_email FROM threads.capacity_bucket \
             WHERE removed_at IS NULL AND (account_email ILIKE ANY($1) OR label ILIKE ANY($1)) \
             ORDER BY label, id",
        )
        .bind(&needles.patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let seat_rows: Vec<ExportRow> = seats
            .into_iter()
            .map(|(label, plan, sharing, email)| ExportRow {
                acl: None,
                data: json!({
                    "label": label,
                    "plan": plan,
                    "sharing": sharing,
                    "account_email": email,
                }),
            })
            .collect();
        // Runner profiles that name the subject and project defaults the subject changed
        // (OS4b): which record and how, never a profile's configuration.
        let ids: Vec<String> = s.user_ids.iter().map(Uuid::to_string).collect();
        let mut tx = self.begin(cx).await?;
        let profiles: Vec<(String, bool, bool, bool, Option<String>)> = sqlx::query_as(
            "SELECT name, COALESCE(acknowledged_by = ANY($1), false), COALESCE(updated_by = ANY($1), false), \
                 COALESCE(allowed_for->'users' ?| $2, false), updated_at::text \
             FROM threads.runner_profile \
             WHERE acknowledged_by = ANY($1) OR updated_by = ANY($1) OR allowed_for->'users' ?| $2 \
             ORDER BY name",
        )
        .bind(&s.user_ids)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let settings: Vec<(Uuid, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT platform_project_id, default_runner, updated_at::text \
             FROM threads.project_setting WHERE updated_by = ANY($1) \
             ORDER BY platform_project_id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let pairings: Vec<(String, String, bool, bool, bool, String)> = sqlx::query_as(
            "SELECT profile, state, COALESCE(created_by = ANY($1), false), COALESCE(confirmed_by = ANY($1), false), \
                 COALESCE(ended_by = ANY($1), false), created_at::text \
             FROM threads.runner_pairing \
             WHERE created_by = ANY($1) OR confirmed_by = ANY($1) OR ended_by = ANY($1) \
             ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let payers: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT choice, chosen_at::text FROM threads.ai_payer WHERE chosen_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let token_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM threads.runner_pairing_token WHERE created_by = ANY($1)",
        )
        .bind(&s.user_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut pairing_rows: Vec<ExportRow> = pairings
            .into_iter()
            .map(|(profile, state, paired, confirmed, ended, at)| ExportRow {
                acl: None,
                data: json!({
                    "profile": profile,
                    "state": state,
                    "paired_the_machine": paired,
                    "confirmed_the_pairing": confirmed,
                    "ended_the_pairing": ended,
                    "created_at": at,
                }),
            })
            .collect();
        if token_count > 0 {
            pairing_rows.push(ExportRow {
                acl: None,
                data: json!({"pairing_tokens_created": token_count}),
            });
        }
        let payer_rows: Vec<ExportRow> = payers
            .into_iter()
            .map(|(choice, at)| ExportRow {
                acl: None,
                data: json!({"choice": choice, "chosen_at": at}),
            })
            .collect();
        let profile_rows: Vec<ExportRow> = profiles
            .into_iter()
            .map(|(name, acknowledged, changed, listed, at)| ExportRow {
                acl: None,
                data: json!({
                    "name": name,
                    "acknowledged_the_profile": acknowledged,
                    "last_changed_the_profile": changed,
                    "listed_in_allowed_users": listed,
                    "updated_at": at,
                }),
            })
            .collect();
        let setting_rows: Vec<ExportRow> = settings
            .into_iter()
            .map(|(project, runner, at)| ExportRow {
                acl: None,
                data: json!({
                    "project": project,
                    "default_runner": runner,
                    "updated_at": at,
                }),
            })
            .collect();
        let mut bundle = ExportBundle::new(MODULE);
        for (store, rows) in [
            (THREAD, thread_rows),
            (EVENT, message_rows),
            (BUCKET, seat_rows),
            (PROFILE, profile_rows),
            (PROJECT_SETTING, setting_rows),
            (PAIRING, pairing_rows),
            (AI_PAYER, payer_rows),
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

        if mode == EraseMode::Delete && !s.user_ids.is_empty() {
            self.delete_own(cx, s, &mut report).await?;
        }

        // Discover first, purge second, redact last. A read-only pass finds the
        // threads whose transcript copies (archives, recordings) must go: where text will be
        // redacted, and the subject's own threads. The copies are purged while the text still
        // names the subject, so a failed or interrupted purge is rediscovered by the retry.
        let mut touched = Touched {
            discover: true,
            ..Touched::default()
        };
        self.redact_threads(cx, &needles, &mut touched).await?;
        self.redact_events(cx, &needles, &mut touched).await?;
        self.redact_blobs(cx, &needles, &mut touched).await?;
        self.redact_commands(cx, &needles, &mut touched).await?;
        self.redact_approvals(cx, &needles, &mut touched).await?;
        self.redact_subagents(cx, &needles, &mut touched).await?;
        self.redact_context(cx, &needles, &mut touched).await?;
        // The subject's own threads carry their messages in copies that cannot be redacted.
        for id in self.own_threads(cx, s).await? {
            touched.note(cx, id);
        }
        let affected: Vec<Uuid> = touched.affected.iter().copied().collect();
        let (archives, chunks) = self.purge_transcript_copies(cx, &affected).await?;
        report.add(ARCHIVE, EraseAction::Deleted, archives);
        report.add(CONSOLE, EraseAction::Deleted, chunks);

        let mut done = Touched::default();
        for (store, pass) in [
            (THREAD, self.redact_threads(cx, &needles, &mut done).await?),
            (EVENT, self.redact_events(cx, &needles, &mut done).await?),
            (BLOB, self.redact_blobs(cx, &needles, &mut done).await?),
            (
                COMMAND,
                self.redact_commands(cx, &needles, &mut done).await?,
            ),
            (
                APPROVAL,
                self.redact_approvals(cx, &needles, &mut done).await?,
            ),
            (
                SUBAGENT,
                self.redact_subagents(cx, &needles, &mut done).await?,
            ),
            (CONTEXT, self.redact_context(cx, &needles, &mut done).await?),
        ] {
            report.add(store, EraseAction::Redacted, pass.redacted);
            retain(&mut report, store, pass.held);
        }
        report.add(
            ACCEPTANCE,
            EraseAction::Redacted,
            self.redact_acceptances(cx, &needles).await?,
        );
        report.add(
            BUCKET,
            EraseAction::Redacted,
            self.redact_buckets(cx, &needles).await?,
        );
        report.add(
            PROFILE,
            EraseAction::Redacted,
            self.scrub_profiles(cx, s).await?,
        );
        report.add(
            PROJECT_SETTING,
            EraseAction::Redacted,
            self.scrub_project_settings(cx, s).await?,
        );
        let (pairings, tokens) = self.scrub_pairings(cx, s).await?;
        report.add(PAIRING, EraseAction::Redacted, pairings);
        report.add(PAIRING_TOKEN, EraseAction::Deleted, tokens);
        report.add(
            AI_PAYER,
            EraseAction::Redacted,
            self.scrub_ai_payer(cx, s).await?,
        );
        report.add(
            CLOUD_SERVER,
            EraseAction::Redacted,
            self.scrub_cloud_servers(cx, s).await?,
        );

        // What a hold kept: the archives of held threads that were affected.
        if !touched.held.is_empty() {
            let held: Vec<Uuid> = touched.held.iter().copied().collect();
            let mut tx = self.begin(cx).await?;
            let kept: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM threads.session_archive WHERE thread_id = ANY($1)",
            )
            .bind(&held)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            retain(&mut report, ARCHIVE, count(kept));
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        authorize(cx)?;
        let mut report = ExpireReport::new();
        if let Some(before) = cutoffs.cutoff(TRASH_RULE) {
            let purged = self.purge_trash(cx, before, cutoffs).await?;
            report.add(TRASH_RULE, THREAD, purged);
        }
        let Some(before) = cutoffs.cutoff(TRANSCRIPTS_RULE) else {
            return Ok(report);
        };
        let tables: [(&str, &[&str], &str, &str); 8] = [
            (EVENT, &["thread_id", "seq", "at"], "at", ""),
            (BLOB, &["id"], "created_at", ""),
            (RECEIPT, &["thread_id", "event_id"], "received_at", ""),
            (
                COMMAND,
                &["thread_id", "seq"],
                "created_at",
                "AND acked_at IS NOT NULL",
            ),
            (APPROVAL, &["id"], "requested_at", "AND status <> 'pending'"),
            (SUBAGENT, &["thread_id", "tool_use_id"], "started_at", ""),
            (ARCHIVE_PART, &["archive_id", "part"], "created_at", ""),
            (ARCHIVE, &["id"], "created_at", ""),
        ];
        for (table, key, column, extra) in tables {
            let deleted = self
                .expire_table(cx, table, key, column, extra, before, cutoffs)
                .await?;
            report.add(TRANSCRIPTS_RULE, table, deleted);
        }
        Ok(report)
    }
}
