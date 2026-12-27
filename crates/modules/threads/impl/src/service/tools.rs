//! What the MCP tools need beyond the REST service (plan D18): the agent writes to its own
//! thread, a text search over what the caller may read, and the agent's questions.

use std::time::Duration;

use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_threads_api::events::v1::ApprovalRequestedData;
use wrapt_threads_api::{
    AddContext, ApprovalDecision, ApprovalKind, ContextRefView, EventOrigin, MessagePostedV1,
    MessageRole, ThreadGroup, ThreadSummary, ThreadsError,
};

use super::{Failure, Service, conflict, invalid, is_agent, unavailable};
use crate::chat::{self, Appended, NewChatEvent};
use crate::repo::{self, COLUMNS};
use crate::sandbox::dedupe_id;
use crate::view;

/// The longest an agent's question may wait for an answer inside one tool call; the gateway
/// stops a call at 60 seconds.
pub(crate) const MAX_WAIT_SECONDS: u64 = 45;
const POLL: Duration = Duration::from_millis(250);
const MAX_TEXT: usize = 20_000;
const MAX_QUESTION: usize = 2_000;

/// What an approval looks like to the agent that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ApprovalOutcome {
    pub(crate) approval_id: Uuid,
    pub(crate) decision: Option<ApprovalDecision>,
    pub(crate) message: Option<String>,
}

fn escape_like(q: &str) -> String {
    q.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

impl Service {
    /// The key an MCP call means. An agent means its own thread: no key is its subject, and any
    /// other key is "not found" (its grant's `resource_limit` says the same in the database; this
    /// is the second lock on the door). A person must name the thread.
    pub(crate) async fn tool_key(
        &self,
        cx: &Ctx,
        key: Option<&str>,
    ) -> Result<String, ThreadsError> {
        match cx.principal().agent.as_ref() {
            Some(agent) if is_agent(cx) => {
                let subject = agent.subject.to_string();
                // A loop run's agent means the thread of its run (plan D5).
                let own = match crate::grants::parse_subject(&subject) {
                    Some(crate::grants::SubjectRef::Run(_)) => {
                        let mut tx = self.begin(cx).await?;
                        let found = crate::grants::thread_for_subject(&mut tx, &subject)
                            .await
                            .map_err(unavailable)?;
                        let (_, number) = found.ok_or(ThreadsError::NotFound)?;
                        format!("TH-{number}")
                    }
                    _ => subject.clone(),
                };
                match key {
                    None => Ok(own),
                    Some(k) if k == own || k == subject => Ok(own),
                    Some(_) => Err(ThreadsError::NotFound),
                }
            }
            _ => key
                .map(str::to_owned)
                .ok_or_else(|| invalid("/key", "Name the thread, for example TH-12.")),
        }
    }

    /// Threads the caller can read whose title, goal or result contain `q`, newest first.
    pub(crate) async fn tool_search(
        &self,
        cx: &Ctx,
        q: Option<&str>,
        group: Option<ThreadGroup>,
        limit: u16,
    ) -> Result<Vec<ThreadSummary>, ThreadsError> {
        self.enabled(cx)?;
        let own = match cx.principal().agent.as_ref() {
            Some(agent) if is_agent(cx) => Some(agent.subject.to_string()),
            _ => None,
        };
        let mut tx = self.begin(cx).await?;
        let mut query = QueryBuilder::<Postgres>::new(format!(
            "SELECT {COLUMNS} FROM threads.thread t WHERE t.deleted_at IS NULL AND "
        ));
        repo::push_visible(&mut query, cx.principal(), "t")?;
        if let Some(own) = &own {
            // An agent finds its own thread and nothing else.
            // A thread's agent is `TH-n`; a loop run's is the run reference.
            query
                .push(" AND ('TH-' || t.number::text = ")
                .push_bind(own.clone())
                .push(" OR t.loop_run_ref = ")
                .push_bind(own.clone())
                .push(")");
        }
        match group {
            Some(ThreadGroup::Open) => {
                query.push(" AND t.status NOT IN ('done', 'failed')");
            }
            Some(ThreadGroup::Finished) => {
                query.push(" AND t.status IN ('done', 'failed')");
            }
            None => {}
        }
        if let Some(text) = q.map(str::trim).filter(|t| !t.is_empty()) {
            let pattern = format!("%{}%", escape_like(text));
            query
                .push(" AND (t.title ILIKE ")
                .push_bind(pattern.clone())
                .push(" OR t.goal ILIKE ")
                .push_bind(pattern.clone())
                .push(" OR COALESCE(t.result, '') ILIKE ")
                .push_bind(pattern)
                .push(")");
        }
        query
            .push(" ORDER BY t.id DESC LIMIT ")
            .push_bind(i64::from(limit));
        let rows = query
            .build()
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let row = repo::row_of(row).map_err(unavailable)?;
            items.push(view::summary(&mut tx, &self.deps, cx.principal(), &row).await?);
        }
        Ok(items)
    }

    /// The thread's `CONTEXT.md` (the text the sandbox binding serves) and its refs.
    pub(crate) async fn tool_context(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<(String, Vec<ContextRefView>), ThreadsError> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let (row, _) = self.visible(&mut tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        let binding =
            crate::sandbox::build_binding_with(&mut tx, &self.deps, row.id, false).await?;
        let refs = view::context(&mut tx, &self.deps, cx.principal(), row.id).await?;
        Ok((binding.context_md, refs))
    }

    /// Attaches an entity as the agent's own tool call.
    pub(crate) async fn tool_add_context(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddContext,
    ) -> Result<ContextRefView, ThreadsError> {
        self.enabled(cx)?;
        in_tx!(self, cx, [key = key.to_owned(), input], |s, tx, c| s
            .add_context_in(tx, &c, &key, input, true)
            .await)
    }

    /// Appends a `message.agent` event (origin `system`: the Wrapt wrote it for the agent) and
    /// announces it. The same `idempotency_key` answers the same `seq`.
    pub(crate) async fn tool_agent_message(
        &self,
        cx: &Ctx,
        key: &str,
        text: &str,
        idempotency_key: &str,
    ) -> Result<u64, ThreadsError> {
        self.enabled(cx)?;
        let text = text.trim().to_owned();
        if text.is_empty() || text.chars().count() > MAX_TEXT {
            return Err(invalid(
                "/text",
                "The message must be 1 to 20,000 characters.",
            ));
        }
        let (seq, appended) = in_tx!(
            self,
            cx,
            [
                key = key.to_owned(),
                text,
                idem = idempotency_key.to_owned()
            ],
            |s, tx, c| s.agent_message_in(tx, &c, &key, &text, &idem).await
        )?;
        chat::publish(&self.deps, &appended).await;
        Ok(seq)
    }

    async fn agent_message_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        text: &str,
        idem: &str,
    ) -> Result<(u64, Vec<Appended>), Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.writable_by(cx, &row, None, true)?;
        if !caps.talks() {
            return Err(ThreadsError::Forbidden.into());
        }
        let event_id = dedupe_id(&format!("{}:post_message:{idem}", row.id));
        let seen: Option<i64> = sqlx::query_scalar(
            "SELECT seq FROM threads.event_receipt WHERE thread_id = $1 AND event_id = $2",
        )
        .bind(row.id)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(seq) = seen {
            return Ok((u64::try_from(seq).map_err(unavailable)?, Vec::new()));
        }
        let generation = self.generation_of(tx, row.id).await?;
        let now = cx.now();
        let message = chat::append(
            tx,
            row.id,
            row.number,
            generation,
            NewChatEvent {
                parent: None,
                event_id,
                at: now,
                turn: None,
                origin: EventOrigin::System,
                kind: "message.agent".to_owned(),
                data: json!({"msg_id": format!("m_{}", Uuid::now_v7().simple()), "text": text}),
            },
        )
        .await?;
        let seq = u64::try_from(message.seq).map_err(unavailable)?;
        self.emit(
            tx,
            &row,
            "threads.message.posted",
            &MessagePostedV1 {
                seq,
                role: MessageRole::Agent,
                origin: EventOrigin::System,
                by: None,
            },
        )
        .await?;
        sqlx::query("UPDATE threads.thread SET last_activity_at = $2 WHERE id = $1")
            .bind(row.id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        Ok((seq, vec![message]))
    }

    async fn generation_of(&self, tx: &mut Tx, thread: Uuid) -> Result<i64, Failure> {
        Ok(
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(thread)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0),
        )
    }

    /// Raises a question for the thread's people and waits up to `wait` for the answer. The same
    /// `idempotency_key` is the same approval (a retry waits for the one that exists).
    pub(crate) async fn tool_request_approval(
        &self,
        cx: &Ctx,
        key: &str,
        question: &str,
        details: Option<&str>,
        idempotency_key: &str,
        wait: Duration,
    ) -> Result<ApprovalOutcome, ThreadsError> {
        self.enabled(cx)?;
        if !is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        let question = question.trim().to_owned();
        if question.is_empty() || question.chars().count() > MAX_QUESTION {
            return Err(invalid(
                "/question",
                "The question must be 1 to 2,000 characters.",
            ));
        }
        let details = details
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned);
        if details
            .as_ref()
            .is_some_and(|d| d.chars().count() > MAX_TEXT)
        {
            return Err(invalid("/details", "At most 20,000 characters."));
        }
        let (approval_id, appended) = in_tx!(
            self,
            cx,
            [
                key = key.to_owned(),
                question,
                details,
                idem = idempotency_key.to_owned()
            ],
            |s, tx, c| s
                .open_question_in(tx, &c, &key, &question, details.as_deref(), &idem)
                .await
        )?;
        chat::publish(&self.deps, &appended).await;
        let started = tokio::time::Instant::now();
        loop {
            let outcome = self.approval_outcome(cx, approval_id).await?;
            if outcome.decision.is_some() || started.elapsed() >= wait {
                return Ok(outcome);
            }
            tokio::time::sleep(POLL.min(wait.saturating_sub(started.elapsed()))).await;
        }
    }

    async fn open_question_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        question: &str,
        details: Option<&str>,
        idem: &str,
    ) -> Result<(Uuid, Vec<Appended>), Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable_by(cx, &row, None, true)?;
        if !caps.talks() {
            return Err(ThreadsError::Forbidden.into());
        }
        let id = dedupe_id(&format!("{}:request_approval:{idem}", row.id));
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM threads.approval WHERE id = $1)")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        if exists {
            return Ok((id, Vec::new()));
        }
        if !row.status.has_driver() {
            return Err(conflict(&format!(
                "The thread is {}; there is nobody to answer yet.",
                row.status
            ))
            .into());
        }
        let generation = self.generation_of(tx, row.id).await?;
        let mut request = json!({"question": question});
        if let (Some(details), Value::Object(map)) = (details, &mut request) {
            map.insert("details".to_owned(), json!(details));
        }
        let card = chat::append(
            tx,
            row.id,
            row.number,
            generation,
            NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: cx.now(),
                turn: None,
                origin: EventOrigin::System,
                kind: "approval.requested".to_owned(),
                data: json!({"approval_id": id, "kind": "question", "details": request}),
            },
        )
        .await?;
        let seq = u64::try_from(card.seq).map_err(unavailable)?;
        crate::sandbox::open_approval(
            self,
            tx,
            cx,
            &mut row,
            generation,
            seq,
            &ApprovalRequestedData {
                approval_id: id,
                call_id: None,
                kind: ApprovalKind::Question,
                details: request,
            },
            None,
        )
        .await?;
        Ok((id, vec![card]))
    }

    async fn approval_outcome(&self, cx: &Ctx, id: Uuid) -> Result<ApprovalOutcome, ThreadsError> {
        let mut tx = self.begin(cx).await?;
        let row = sqlx::query(
            "SELECT status, decision, decided_by, message FROM threads.approval WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(ThreadsError::NotFound)?;
        let decision: Option<String> = row.try_get("decision").map_err(unavailable)?;
        // Only a person's decision answers the agent's question: a guest-reported one has no
        // `decided_by`, and the agent could forge it (F2-3).
        let decided_by: Option<Uuid> = row.try_get("decided_by").map_err(unavailable)?;
        let decision = decision.filter(|_| decided_by.is_some());
        Ok(ApprovalOutcome {
            approval_id: id,
            decision: decision.as_deref().and_then(ApprovalDecision::parse),
            message: row.try_get("message").map_err(unavailable)?,
        })
    }
}
