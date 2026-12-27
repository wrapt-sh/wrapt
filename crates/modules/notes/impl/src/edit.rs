//! `:edit` (plan D13): a person's operations apply directly; an agent's apply directly when its
//! write policy and the page's agent policy allow it, and otherwise go to the proposal gate.
//!
//! The gate is a small seam ([`EditGate`], filled late by the composition root with the shell's
//! `ProposalService`): the `notes.edit` handler that makes a gated edit appliable is plan H3.
//! Until it is registered, the shell answers a gated edit as an unregistered kind and this
//! service answers `503`.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::principal::{Scope, ScopeLevel};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError};
use wrapt_doc_format::Op;
use wrapt_notes_api::{
    AgentEditRecord, AgentPolicy, EditMode, EditOp, EditOutcome, EditRequest, EditStatus,
    EditSummary, MODULE, NotesError, OpOccurrence, OpOutlineItem, OpProblem, RevertConflict,
    RevertOutcome,
};
use wrapt_shell_api::{GateOutcome, ProposalDraft, ProposalService, ShellError};

use crate::collab::{Caller, DocRequest, OpError};
use crate::page_sql::{self, Life, parse_key};
use crate::pages::{effective_policy, read_role, write_role};
use crate::service::{Failure, Service, is_agent, unavailable};
use crate::tool_request::ToolRequest;

/// The proposal kind of a held-back edit (plan D14).
pub const EDIT_KIND: &str = "notes.edit";

/// How many edits `GET …/edits` returns when the caller names no limit.
pub const DEFAULT_EDIT_LIST: u16 = 50;
/// The most edits one `GET …/edits` returns.
pub const MAX_EDIT_LIST: u16 = 200;

/// ADR-0034: the edit operations one agent source may apply in a minute.
pub(crate) const RATE_LIMIT_PER_MINUTE: i64 = 30;

/// The source (`TH-7`) an agent's edits are recorded under, or `None` for a person.
pub(crate) fn agent_source(
    principal: &wrapt_core::principal::Principal,
    actor: &wrapt_core::actor::Actor,
) -> Option<String> {
    if let Some(scope) = &principal.agent {
        return Some(scope.subject.to_string());
    }
    match actor {
        wrapt_core::actor::Actor::Agent { agent, .. } => Some(agent.reference.to_string()),
        _ => None,
    }
}

/// How many operations `source` has applied in the last minute, including automatic proposals
/// and excluding proposals a person approved.
pub(crate) async fn recent_operations(
    conn: &mut sqlx::PgConnection,
    source: &str,
    now: wrapt_core::time::Timestamp,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(jsonb_array_length(ops)), 0)::bigint FROM notes.agent_edit
         WHERE source_ref = $1 AND created_at > $2 - interval '1 minute'
           AND COALESCE(summary->>'human_approved', 'false') <> 'true'",
    )
    .bind(source)
    .bind(now)
    .fetch_one(conn)
    .await
}

/// The largest gated payload, the shell's cap on a proposal.
const MAX_GATED_BYTES: usize = 64 * 1024;

/// The proposal gate as the edit path sees it.
#[async_trait]
pub trait EditGate: Send + Sync {
    /// Submits `draft` through the shell's gate on behalf of `cx`.
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError>;
}

/// The shell's [`ProposalService`] as an [`EditGate`].
#[derive(Clone)]
pub struct ProposalGate(pub Arc<dyn ProposalService>);

#[async_trait]
impl EditGate for ProposalGate {
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        self.0.gate(cx, draft).await
    }
}

/// The gate, bound after the platform handles exist (the shell is built after Notes' deps).
#[derive(Clone, Default)]
pub struct LateGate(Arc<OnceLock<Arc<dyn EditGate>>>);

impl LateGate {
    /// An unbound gate.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the gate; the first binding wins.
    pub fn set(&self, gate: Arc<dyn EditGate>) {
        let _ = self.0.set(gate);
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn EditGate>> {
        self.0.get()
    }
}

impl std::fmt::Debug for LateGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateGate")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> NotesError {
    NotesError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// The engine's operations for the request's, with the request's `base_version` where
/// `replace_all` needs one.
pub(crate) fn engine_ops(input: &EditRequest) -> Result<Vec<Op>, NotesError> {
    if input.ops.is_empty() {
        return Err(invalid("/ops", "too_short", "Give at least one operation."));
    }
    if input.ops.len() > wrapt_doc_format::ops::MAX_OPS {
        return Err(invalid(
            "/ops",
            "too_many",
            "A call takes at most 20 operations.",
        ));
    }
    input
        .ops
        .iter()
        .enumerate()
        .map(|(i, op)| {
            let at = |field: &str| format!("/ops/{i}/{field}");
            let oversized = match op {
                EditOp::StrReplace { old, new } => {
                    old.len().max(new.len()) > wrapt_doc_format::ops::MAX_MARKDOWN_BYTES
                }
                EditOp::Insert { markdown, .. }
                | EditOp::ReplaceSection { markdown, .. }
                | EditOp::Append { markdown }
                | EditOp::ReplaceAll { markdown } => {
                    markdown.len() > wrapt_doc_format::ops::MAX_MARKDOWN_BYTES
                }
            };
            if oversized {
                return Err(invalid(
                    &format!("/ops/{i}"),
                    "too_large",
                    "An operation takes at most 200 KB of Markdown.",
                ));
            }
            Ok(match op {
                EditOp::StrReplace { old, new } => Op::StrReplace {
                    old: old.clone(),
                    new: new.clone(),
                },
                EditOp::Insert {
                    after_block,
                    section,
                    markdown,
                } => {
                    let after = match (after_block, section) {
                        (Some(a), None) | (None, Some(a)) => a.clone(),
                        _ => {
                            return Err(invalid(
                                &at("after_block"),
                                "invalid",
                                "Give exactly one of `after_block` and `section`.",
                            ));
                        }
                    };
                    Op::Insert {
                        after,
                        markdown: markdown.clone(),
                    }
                }
                EditOp::ReplaceSection { heading, markdown } => Op::ReplaceSection {
                    heading: heading.clone(),
                    markdown: markdown.clone(),
                },
                EditOp::Append { markdown } => Op::Append {
                    markdown: markdown.clone(),
                },
                EditOp::ReplaceAll { markdown } => {
                    let base = input
                        .base_version
                        .and_then(|v| u64::try_from(v).ok())
                        .ok_or_else(|| {
                            invalid(
                                "/base_version",
                                "required",
                                "`replace_all` needs the `base_version` you read.",
                            )
                        })?;
                    Op::ReplaceAll {
                        markdown: markdown.clone(),
                        base_version: base,
                    }
                }
            })
        })
        .collect()
}

fn problem_code(problem: &wrapt_doc_format::OpProblem) -> String {
    serde_json::to_value(problem.code)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "invalid".to_owned())
}

fn api_problem(problem: &wrapt_doc_format::OpProblem) -> OpProblem {
    OpProblem {
        index: u32::try_from(problem.index).unwrap_or(u32::MAX),
        code: problem_code(problem),
        line: problem.line,
        closest: problem.closest.clone(),
        occurrences: problem
            .occurrences
            .iter()
            .map(|o| OpOccurrence {
                line: o.line,
                context: o.context.clone(),
            })
            .collect(),
        outline: problem
            .outline
            .iter()
            .map(|o| OpOutlineItem {
                id: o.id.clone(),
                level: o.level,
                text: o.text.clone(),
            })
            .collect(),
    }
}

/// An operation's failure as the service's.
pub(crate) fn op_failure(error: OpError) -> NotesError {
    match error {
        OpError::NotFound => NotesError::NotFound,
        OpError::Forbidden => NotesError::Forbidden,
        OpError::Disabled => NotesError::Disabled,
        OpError::RateLimited => NotesError::RateLimited,
        OpError::IdempotencyKeyReused => NotesError::IdempotencyKeyReused,
        OpError::Ops { problems } => {
            if let Some(conflict) = problems
                .iter()
                .find(|p| p.code == wrapt_doc_format::ops::OpProblemCode::Conflict)
            {
                return NotesError::Conflict(conflict.message.clone());
            }
            NotesError::Ops(problems.iter().map(api_problem).collect())
        }
        OpError::Refused { message } => NotesError::Conflict(message),
        other => unavailable(other.for_caller()),
    }
}

fn gate_failure(error: ShellError) -> NotesError {
    match error {
        ShellError::Forbidden | ShellError::PolicyRefused(_) => NotesError::Forbidden,
        ShellError::NotFound => NotesError::NotFound,
        ShellError::IdempotencyKeyReused => NotesError::IdempotencyKeyReused,
        ShellError::TooLarge => invalid("/ops", "too_large", "The edit is too large to review."),
        ShellError::Invalid(message) if message.contains("unregistered proposal kind") => {
            unavailable("the notes.edit review handler is not registered")
        }
        ShellError::Invalid(message) => invalid("/", "invalid", &message),
        ShellError::Conflict(message) => NotesError::Conflict(message),
        other => unavailable(other),
    }
}

fn applied_outcome(value: &Value) -> EditOutcome {
    let count = |name: &str| {
        value["summary"][name]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    };
    EditOutcome {
        status: EditStatus::Applied,
        doc_version: value["doc_version"].as_i64(),
        summary: Some(EditSummary {
            changed: count("changed"),
            inserted: count("inserted"),
            deleted: count("deleted"),
        }),
        changed_markdown: value["changed_markdown"].as_str().map(str::to_owned),
        agent_edit_id: value["agent_edit_id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok()),
        proposal: None,
    }
}

/// Detailed gate outcome retained for MCP; REST keeps its existing two-state DTO.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DetailedStatus {
    Applied,
    Proposed,
    Recorded,
    Pending,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct DetailedEdit {
    pub(crate) status: DetailedStatus,
    pub(crate) proposal: Option<String>,
    pub(crate) doc_version: Option<i64>,
    pub(crate) summary: Option<EditSummary>,
    pub(crate) changed_markdown: Option<String>,
    pub(crate) agent_edit_id: Option<Uuid>,
}
impl DetailedEdit {
    fn replay(value: Value) -> Result<Self, NotesError> {
        if value.get("status").is_some() {
            serde_json::from_value(value).map_err(unavailable)
        } else {
            // Direct writes retain the document actor's original result shape.
            Ok(Self::applied(&value))
        }
    }
    fn applied(value: &Value) -> Self {
        let outcome = applied_outcome(value);
        Self {
            status: DetailedStatus::Applied,
            proposal: None,
            doc_version: outcome.doc_version,
            summary: outcome.summary,
            changed_markdown: outcome.changed_markdown,
            agent_edit_id: outcome.agent_edit_id,
        }
    }
    fn rest(self) -> EditOutcome {
        let automatic = self.status == DetailedStatus::Applied && self.proposal.is_some();
        EditOutcome {
            status: if self.status == DetailedStatus::Applied {
                EditStatus::Applied
            } else {
                EditStatus::Proposed
            },
            doc_version: self.doc_version,
            summary: if automatic { None } else { self.summary },
            changed_markdown: if automatic {
                None
            } else {
                self.changed_markdown
            },
            agent_edit_id: self.agent_edit_id,
            proposal: if self.status == DetailedStatus::Applied {
                None
            } else {
                self.proposal
            },
        }
    }
}

impl Service {
    /// Compatibility mapping for the service trait and REST.
    pub(crate) async fn note_edit(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditRequest,
    ) -> Result<(Uuid, EditOutcome), NotesError> {
        self.edit_detailed(cx, key, input, None)
            .await
            .map(|(id, outcome)| (id, outcome.rest()))
    }
    /// `:edit` (plan D13).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn edit_detailed(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditRequest,
        tool_args: Option<Value>,
    ) -> Result<(Uuid, DetailedEdit), NotesError> {
        self.enabled(cx)?;
        let request = tool_args
            .as_ref()
            .map(|args| ToolRequest::new(cx, EDIT_KIND, args))
            .transpose()?;
        let recorded = match &request {
            Some(request) => self.replay_tool_request(cx, request).await?,
            None => None,
        };
        let ops = engine_ops(&input)?;
        if input
            .confidence
            .is_some_and(|c| !c.is_finite() || !(0.0..=1.0).contains(&c))
        {
            return Err(invalid(
                "/confidence",
                "invalid",
                "The confidence must be between 0 and 1.",
            ));
        }
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await
            .map_err(|failure: Failure| NotesError::from(failure))?
            .ok_or(NotesError::NotFound);
        tx.rollback().await.map_err(unavailable)?;
        let loaded = loaded?;
        read_role(principal, &loaded)?;
        write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        let note = loaded.row.id;
        if let Some(recorded) = recorded {
            return Ok((note, DetailedEdit::replay(recorded)?));
        }
        let caller = Caller::new(cx.actor().clone(), principal.clone());

        let mut direct = true;
        if is_agent(cx) {
            let policy = effective_policy(&loaded)?;
            if policy == AgentPolicy::ReadOnly {
                return Err(NotesError::Denied(
                    "the page's agent policy is read_only".to_owned(),
                ));
            }
            let scope = Scope::Module {
                module: MODULE.parse().map_err(unavailable)?,
                level: ScopeLevel::Write,
            };
            match agent_write_policy(principal, scope) {
                WriteDecision::Deny => {
                    return Err(NotesError::Denied(
                        "the agent's write policy for notes is deny".to_owned(),
                    ));
                }
                WriteDecision::Apply => {
                    direct = policy == AgentPolicy::Direct && input.mode == EditMode::Auto;
                }
                WriteDecision::Gate(_) => direct = false,
            }
        }
        if direct {
            let value = self
                .ops
                .call(
                    note,
                    match tool_args {
                        Some(args) => DocRequest::ToolEdit { args },
                        None => DocRequest::ApplyOps {
                            ops,
                            base_version: input.base_version,
                            idempotency_key: input.idempotency_key,
                            reason: input.reason,
                        },
                    },
                    &caller,
                )
                .await
                .map_err(op_failure)?;
            return Ok((note, DetailedEdit::replay(value)?));
        }
        // A gate that applies at once (`direct_above`) must not bypass the budget.
        if is_agent(cx) {
            let operations = i64::try_from(ops.len()).unwrap_or(i64::MAX);
            self.check_budget(cx, note, operations, input.idempotency_key.as_deref())
                .await?;
        }
        let result = self.gate_edit(cx, key, input).await?;
        let result = match request {
            Some(request) => {
                let value = serde_json::to_value(&result).map_err(unavailable)?;
                DetailedEdit::replay(self.record_gated_request(cx, &request, &value).await?)?
            }
            None => result,
        };
        Ok((note, result))
    }

    /// Refuses (`429`) an agent call whose operations, with those recorded in the last minute
    /// for its source, exceed the budget. A replay of a recorded call is not an operation.
    async fn check_budget(
        &self,
        cx: &Ctx,
        note: Uuid,
        operations: i64,
        idempotency_key: Option<&str>,
    ) -> Result<(), NotesError> {
        let Some(source) = agent_source(cx.principal(), cx.actor()) else {
            return Ok(());
        };
        let mut tx = self.begin(cx).await?;
        let replay: Option<bool> = match idempotency_key {
            Some(key) => sqlx::query_scalar(
                "SELECT true FROM notes.agent_edit
                 WHERE note_id = $1 AND source_ref = $2 AND idempotency_key = $3",
            )
            .bind(note)
            .bind(&source)
            .bind(key)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?,
            None => None,
        };
        let recent = recent_operations(&mut tx, &source, cx.now())
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if replay.is_none() && recent + operations > RATE_LIMIT_PER_MINUTE {
            return Err(NotesError::RateLimited);
        }
        Ok(())
    }

    async fn gate_edit(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditRequest,
    ) -> Result<DetailedEdit, NotesError> {
        let payload = json!({
            "ops": input.ops,
            "base_version": input.base_version,
            "reason": input.reason,
        });
        let size = serde_json::to_vec(&payload).map_err(unavailable)?.len();
        if size > MAX_GATED_BYTES {
            return Err(invalid(
                "/ops",
                "too_large",
                "The edit is too large to be held for review (64 KB).",
            ));
        }
        let reference: Ref = key.parse().map_err(|_| NotesError::NotFound)?;
        let Some(gate) = self.deps.gate.get() else {
            return Err(unavailable("the proposal gate is not bound"));
        };
        let draft = ProposalDraft {
            kind: EDIT_KIND.to_owned(),
            target_ref: Some(reference),
            payload,
            rationale_md: input.reason,
            sources: Vec::new(),
            confidence: input.confidence,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: input
                .idempotency_key
                .unwrap_or_else(|| Uuid::now_v7().to_string()),
            test: false,
            acl: None,
            review_required: input.mode == EditMode::Propose,
            project: None,
        };
        match gate.gate(cx, draft).await.map_err(gate_failure)? {
            GateOutcome::Applied { key, applied } => {
                let mut result = DetailedEdit::applied(&applied.inverse["result"]);
                result.proposal = Some(key.to_string());
                result.doc_version = result
                    .doc_version
                    .or_else(|| applied.version.map(wrapt_core::Version::get));
                result.agent_edit_id = result.agent_edit_id.or_else(|| {
                    applied.inverse["agent_edit_id"]
                        .as_str()
                        .and_then(|id| id.parse().ok())
                });
                Ok(result)
            }
            GateOutcome::Proposed(key) => Ok(DetailedEdit {
                status: DetailedStatus::Proposed,
                proposal: Some(key.to_string()),
                doc_version: None,
                summary: None,
                changed_markdown: None,
                agent_edit_id: None,
            }),
            GateOutcome::Pending(key) => Ok(DetailedEdit {
                status: DetailedStatus::Pending,
                proposal: Some(key.to_string()),
                doc_version: None,
                summary: None,
                changed_markdown: None,
                agent_edit_id: None,
            }),
            GateOutcome::Recorded(key) => Ok(DetailedEdit {
                status: DetailedStatus::Recorded,
                proposal: Some(key.to_string()),
                doc_version: None,
                summary: None,
                changed_markdown: None,
                agent_edit_id: None,
            }),
            GateOutcome::Denied => Err(NotesError::Denied(
                "the agent's write policy for notes is deny".into(),
            )),
        }
    }
}

type EditRow = (
    Uuid,
    String,
    Value,
    wrapt_core::time::Timestamp,
    Value,
    Option<wrapt_core::time::Timestamp>,
    Option<Uuid>,
);

impl Service {
    /// `GET /notes/{key}/edits` (plan D15): the page's agent edits, newest first, at most
    /// `limit` (1 to [`MAX_EDIT_LIST`]).
    #[tracing::instrument(skip_all)]
    pub(crate) async fn edit_list(
        &self,
        cx: &Ctx,
        key: &str,
        limit: u16,
    ) -> Result<Vec<AgentEditRecord>, NotesError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await
            .map_err(NotesError::from)?
            .ok_or(NotesError::NotFound);
        let loaded = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(error);
            }
        };
        let readable = read_role(principal, &loaded);
        let may_revert = !is_agent(cx) && write_role(principal, &loaded).is_ok();
        let rows: Result<Vec<EditRow>, sqlx::Error> = if readable.is_ok() {
            sqlx::query_as(
                "SELECT id, source_ref, actor, created_at, summary, reverted_at, proposal_id
                 FROM notes.agent_edit WHERE note_id = $1
                 ORDER BY created_at DESC, id DESC LIMIT $2",
            )
            .bind(loaded.row.id)
            .bind(i64::from(limit.clamp(1, MAX_EDIT_LIST)))
            .fetch_all(&mut *tx)
            .await
        } else {
            Ok(Vec::new())
        };
        tx.rollback().await.map_err(unavailable)?;
        readable?;
        let rows = rows.map_err(unavailable)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, source_ref, actor, created_at, summary, reverted_at, proposal_id)| {
                    let count = |name: &str| {
                        summary[name]
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .unwrap_or(0)
                    };
                    AgentEditRecord {
                        id,
                        source_ref,
                        on_behalf_of: actor["user_id"]
                            .as_str()
                            .and_then(|u| Uuid::parse_str(u).ok())
                            .map(wrapt_core::id::UserId::from_uuid),
                        created_at,
                        summary: EditSummary {
                            changed: count("changed"),
                            inserted: count("inserted"),
                            deleted: count("deleted"),
                        },
                        revertable: may_revert && reverted_at.is_none() && proposal_id.is_none(),
                        reverted_at,
                        proposal: proposal_id.map(|_| {
                            summary["proposal_key"]
                                .as_str()
                                .map_or_else(String::new, str::to_owned)
                        }),
                    }
                },
            )
            .collect())
    }

    /// `POST /notes/{key}/edits/{id}:revert` (plan D15): reverts one direct agent edit in the
    /// document's actor, as the caller, keeping what people changed since.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn edit_revert(
        &self,
        cx: &Ctx,
        key: &str,
        edit: Uuid,
    ) -> Result<(Uuid, RevertOutcome), NotesError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(NotesError::NotFound)?;
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let loaded = page_sql::load(&mut tx, principal, which, Life::Live, false)
            .await
            .map_err(NotesError::from)?
            .ok_or(NotesError::NotFound);
        tx.rollback().await.map_err(unavailable)?;
        let loaded = loaded?;
        read_role(principal, &loaded)?;
        write_role(principal, &loaded)?;
        self.project_writable(cx, loaded.row.project_id).await?;
        let caller = Caller::new(cx.actor().clone(), principal.clone());
        let value = self
            .ops
            .call(loaded.row.id, DocRequest::RevertEdit { edit }, &caller)
            .await
            .map_err(op_failure)?;
        let conflicts = value["conflicts"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|c| RevertConflict {
                        block_id: c["block_id"].as_str().unwrap_or_default().to_owned(),
                        markdown: c["markdown"].as_str().unwrap_or_default().to_owned(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let outcome = RevertOutcome {
            reverted: value["reverted"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
            conflicts,
        };
        Ok((loaded.row.id, outcome))
    }
}
