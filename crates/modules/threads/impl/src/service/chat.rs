//! Chat commands, events, blobs and approvals (plan D5, D10): what people do in a running
//! thread. Every command becomes a driver command of the current sandbox generation; the
//! driver reports what actually happened back as events.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{DriverCommandBody, SendAttachment};
use wrapt_threads_api::{
    ApprovalDecision, ApprovalId, ApprovalKind, ApprovalResolvedV1, ApprovalStatus, ApprovalView,
    BlobContent, DriverMode, EventOrigin, EventPage, EventView, MemberRole, MessagePosted,
    MessagePostedV1, MessageRole, PostMessage, ResolveApproval, SwitchDriver, ThreadsError,
};

use super::{Caps, Failure, Service, conflict, invalid, unavailable};
use crate::attachments::{AttachmentFact, event_attachments};
use crate::chat::{self, Appended, NewChatEvent};
use crate::repo::ThreadRow;

const DEFAULT_LIMIT: u16 = 100;
const MAX_LIMIT: u16 = 500;
pub(crate) const MAX_TEXT: usize = 20_000;
const NO_OPENCODE_CONSOLE: &str =
    "This runner's software is too old for OpenCode's console. Update the runner, or use the chat.";

impl Caps {
    /// The owner and the collaborators talk to the agent and decide its approvals; viewers read
    /// and an administrator who is not a member neither talks nor decides.
    pub(crate) fn talks(self) -> bool {
        matches!(
            self.role,
            Some(MemberRole::Owner | MemberRole::Collaborator)
        )
    }
}

/// The stored payload of a driver command: the body without its `kind` tag.
fn payload_of(body: &DriverCommandBody) -> Result<Value, Failure> {
    let mut value = serde_json::to_value(body).map_err(unavailable)?;
    if let Value::Object(map) = &mut value {
        map.remove("kind");
    }
    Ok(value)
}

pub(crate) fn ref_ok(r: &str) -> bool {
    !r.is_empty()
        && r.len() <= 100
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'/'))
}

fn view_of(r: &sqlx::postgres::PgRow) -> Result<ApprovalView, Failure> {
    let status: String = r.try_get("status")?;
    let kind: String = r.try_get("kind")?;
    let decision: Option<String> = r.try_get("decision")?;
    let decided_by: Option<Uuid> = r.try_get("decided_by")?;
    Ok(ApprovalView {
        id: r.try_get("id")?,
        kind: ApprovalKind::parse(&kind).ok_or_else(|| unavailable("approval kind"))?,
        tool: r.try_get("tool")?,
        request: r.try_get("request")?,
        status: ApprovalStatus::parse(&status).ok_or_else(|| unavailable("approval status"))?,
        decision: decision.as_deref().and_then(ApprovalDecision::parse),
        decided_by: decided_by.map(wrapt_core::id::UserId::from_uuid),
        message: r.try_get("message")?,
        requested_at: r.try_get("requested_at")?,
        decided_at: r.try_get("decided_at")?,
        subagent: r.try_get("subagent")?,
    })
}

const APPROVAL_COLUMNS: &str = "id, kind, tool, request, status, decision, decided_by, message, requested_at, decided_at, subagent";

impl Service {
    /// Queues a driver command for the thread's current sandbox generation.
    pub(crate) async fn enqueue_body(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        thread: Uuid,
        body: &DriverCommandBody,
    ) -> Result<(), Failure> {
        self.enqueue_driver_command(tx, cx, thread, body.kind(), &payload_of(body)?)
            .await
    }

    /// Queues a chat message for the agent: a `send` that names the message (its `seq`), so that it
    /// moves along when the generation changes before a driver fetched it (`service::waiting`).
    pub(crate) async fn enqueue_message(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        thread: Uuid,
        message: i64,
        body: &DriverCommandBody,
    ) -> Result<(), Failure> {
        self.insert_command(
            tx,
            cx,
            thread,
            body.kind(),
            &payload_of(body)?,
            Some(message),
        )
        .await
    }

    /// The caller may talk to the agent: member (owner or collaborator), not an agent, and the
    /// thread has a driver to take the command.
    pub(crate) fn may_talk(
        &self,
        cx: &Ctx,
        row: &ThreadRow,
        caps: Caps,
        needs_driver: bool,
    ) -> Result<(), ThreadsError> {
        self.writable(cx, row, None)?;
        if !caps.talks() {
            return Err(ThreadsError::Forbidden);
        }
        if needs_driver && !row.status.has_driver() {
            return Err(conflict(&format!(
                "The thread is {}; there is no agent to talk to.",
                row.status
            )));
        }
        Ok(())
    }

    pub(crate) async fn append_note(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        now: Timestamp,
        code: &str,
        text: &str,
    ) -> Result<Appended, Failure> {
        let generation: i64 =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0);
        chat::append_system(tx, row.id, row.number, generation, now, code, text).await
    }

    /// The first user message of an untitled thread names it: its first line, at most 80
    /// characters, in the same transaction (plan D7). Later messages leave the title alone.
    pub(crate) async fn title_from_first_message(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut crate::repo::ThreadRow,
        text: &str,
    ) -> Result<(), Failure> {
        let title = super::create::first_line(text);
        if title.is_empty() {
            return Ok(());
        }
        let claimed =
            sqlx::query("UPDATE threads.thread SET untitled = false WHERE id = $1 AND untitled")
                .bind(row.id)
                .execute(&mut **tx)
                .await?
                .rows_affected();
        if claimed == 0 {
            return Ok(());
        }
        let before = row.title.clone();
        row.title = title;
        let mut changes = std::collections::BTreeMap::new();
        super::diff(&mut changes, "title", &before, &row.title)?;
        crate::repo::save(tx, cx, row).await?;
        self.graph_update(tx, row).await?;
        self.emit_updated(tx, row, changes).await
    }

    pub(crate) async fn post_message_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: PostMessage,
        files: &[AttachmentFact],
    ) -> Result<(MessagePosted, Vec<Appended>), Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.may_talk(cx, &row, caps, true)?;
        super::not_a_loop_run(&row)?;
        if super::first_input::holds_draft(tx, row.id).await? {
            return Err(conflict(super::first_input::STILL_PREPARING).into());
        }
        let text = input.text.trim().to_owned();
        if text.is_empty() || text.chars().count() > MAX_TEXT {
            return Err(invalid("/text", "The message must be 1 to 20,000 characters.").into());
        }
        if input.refs.len() > 20 || input.refs.iter().any(|r| !ref_ok(r)) {
            return Err(invalid("/refs", "Up to 20 entity keys such as T-205.").into());
        }
        if input.plan {
            // *Plan first* (TC5): only for an agent with a plan mode (OS5b-1: Claude Code, every
            // model), and only where the machine can run it (E6).
            if !super::options::plan_mode_of(row.agent) {
                return Err(
                    invalid("/plan", "Plan first is available only for Claude Code.").into(),
                );
            }
            if !super::plan_mode_ok(tx, row.id).await? {
                return Err(ThreadsError::GuestOutdated.into());
            }
        }
        self.check_named_in(tx, &row, files).await?;
        let mut row = row;
        let input = PostMessage { text, ..input };
        self.store_message(tx, cx, &mut row, input, files, None)
            .await
    }

    /// Stores a checked message in the chat and queues it for the agent. `resend_of` is the
    /// message it repeats, which already named the files.
    pub(crate) async fn store_message(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        input: PostMessage,
        files: &[AttachmentFact],
        resend_of: Option<i64>,
    ) -> Result<(MessagePosted, Vec<Appended>), Failure> {
        let text = input.text;
        let now = cx.now();
        let by = cx.principal().user_id.as_uuid();
        let generation: i64 =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0);
        let mut data = json!({"text": text, "by": by, "refs": input.refs});
        if input.plan {
            data["plan"] = json!(true);
        }
        if !files.is_empty() {
            data["attachments"] = event_attachments(files);
        }
        if let Some(message) = resend_of {
            data["resend_of"] = json!(message);
        }
        // Stored at once, so the sender sees the message before the agent does.
        let message = chat::append(
            tx,
            row.id,
            row.number,
            generation,
            NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: now,
                turn: None,
                origin: EventOrigin::Chat,
                kind: EventKind::MessageUser.as_str().to_owned(),
                data,
            },
        )
        .await?;
        if resend_of.is_none() {
            self.record_attachments(tx, row, message.seq, now, files)
                .await?;
        }
        let mut appended = vec![message.clone()];
        self.title_from_first_message(tx, cx, row, &text).await?;
        let queued = row.driver == DriverMode::Console;
        if queued {
            appended.push(
                self.append_note(
                    tx,
                    row,
                    now,
                    "console.queued",
                    "Console has the agent; your message will be sent when it is idle.",
                )
                .await?,
            );
        }
        self.enqueue_message(
            tx,
            cx,
            row.id,
            message.seq,
            &DriverCommandBody::Send {
                text,
                refs: input.refs,
                attachments: files
                    .iter()
                    .map(|f| SendAttachment {
                        name: f.name.clone(),
                        file_id: f.id,
                    })
                    .collect(),
                interrupt: input.interrupt,
                plan: input.plan,
            },
        )
        .await?;
        let seq = u64::try_from(message.seq).map_err(unavailable)?;
        self.emit(
            tx,
            row,
            "threads.message.posted",
            &MessagePostedV1 {
                seq,
                role: MessageRole::User,
                origin: EventOrigin::Chat,
                by: Some(by),
            },
        )
        .await?;
        sqlx::query("UPDATE threads.thread SET last_activity_at = $2 WHERE id = $1")
            .bind(row.id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        Ok((MessagePosted { seq, queued }, appended))
    }

    /// Stores the caller's last input time (THR-FR-101). Only the thread's members can say they
    /// are present; an agent never can.
    pub(crate) async fn presence_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        _signal: wrapt_threads_api::PresenceSignal,
    ) -> Result<(), Failure> {
        if super::is_agent(cx) {
            return Err(ThreadsError::Forbidden.into());
        }
        let (row, caps) = self.visible(tx, cx, key).await?;
        if caps.role.is_none() {
            return Err(ThreadsError::Forbidden.into());
        }
        sqlx::query(
            "UPDATE threads.thread_member SET last_input_at = $3 WHERE thread_id = $1 AND user_id = $2",
        )
        .bind(row.id)
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(crate) async fn interrupt_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(), Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.may_talk(cx, &row, caps, true)?;
        self.enqueue_body(tx, cx, row.id, &DriverCommandBody::Interrupt)
            .await
    }

    pub(crate) async fn switch_driver_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: SwitchDriver,
    ) -> Result<Vec<Appended>, Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        self.may_talk(cx, &row, caps, true)?;
        super::not_a_loop_run(&row)?;
        if input.to == DriverMode::None {
            return Err(invalid("/to", "Switch to `chat` or `console`.").into());
        }
        // The newest switch threadd has not finished yet (it may wait for a turn to end) is where
        // the agent is going; a click back is compared with it, so it reaches threadd and cancels
        // that switch (OS5c-3 D1, D6). With none under way, the driver in charge decides.
        let under_way: Option<String> = sqlx::query_scalar(
            "SELECT c.payload->>'to' FROM threads.driver_command c
             JOIN threads.sandbox s ON s.thread_id = c.thread_id AND s.generation = c.generation
             WHERE c.thread_id = $1 AND c.kind = 'switch_driver' AND c.acked_at IS NULL
             ORDER BY c.seq DESC LIMIT 1",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await?;
        let going_to = under_way
            .as_deref()
            .and_then(DriverMode::parse)
            .unwrap_or(row.driver);
        if going_to == input.to {
            return Ok(Vec::new());
        }
        // An older runner opens no OpenCode terminal, and threadd would say so only after the fact
        // (OS5c-2 D8). Claude Code and Codex always have one here.
        if input.to == DriverMode::Console
            && !crate::runner::guest::agent_console(tx, row.id, row.agent).await?
        {
            return Err(invalid("/to", NO_OPENCODE_CONSOLE).into());
        }
        let note = self
            .append_note(
                tx,
                &row,
                cx.now(),
                "driver.switch_requested",
                &format!("Switching to the {}.", input.to),
            )
            .await?;
        self.enqueue_body(
            tx,
            cx,
            row.id,
            &DriverCommandBody::SwitchDriver {
                to: input.to,
                interrupt: input.interrupt,
            },
        )
        .await?;
        Ok(vec![note])
    }

    pub(crate) async fn events_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, Failure> {
        self.events_page(tx, cx, key, from, limit, None).await
    }

    /// The events of one subagent (TC7): what it produced and the two events of the call that
    /// started and ended it, within the span the projection recorded.
    pub(crate) async fn subagent_events_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        id: &str,
        from: u64,
        limit: Option<u16>,
    ) -> Result<EventPage, Failure> {
        self.events_page(tx, cx, key, from, limit, Some(id)).await
    }

    async fn events_page(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        from: u64,
        limit: Option<u16>,
        subagent: Option<&str>,
    ) -> Result<EventPage, Failure> {
        let (row, _) = self.visible(tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        let limit = limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("/limit", "The limit is between 1 and 500.").into());
        }
        let from = i64::try_from(from).unwrap_or(i64::MAX);
        let rows = if let Some(id) = subagent {
            sqlx::query(
                "SELECT e.seq, e.at, e.turn, e.parent, e.origin, e.kind, e.payload
                 FROM threads.subagent s
                 JOIN threads.event e ON e.thread_id = s.thread_id
                 WHERE s.thread_id = $1 AND s.tool_use_id = $2
                   AND e.seq >= GREATEST($3, s.started_seq)
                   AND (s.finished_seq IS NULL OR e.seq <= s.finished_seq)
                   AND (e.parent = $2 OR e.seq = s.started_seq OR e.seq = s.finished_seq)
                 ORDER BY e.seq LIMIT $4",
            )
            .bind(row.id)
            .bind(id)
            .bind(from)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut **tx)
            .await?
        } else {
            sqlx::query(
                "SELECT seq, at, turn, parent, origin, kind, payload FROM threads.event
                 WHERE thread_id = $1 AND seq >= $2 ORDER BY seq LIMIT $3",
            )
            .bind(row.id)
            .bind(from)
            .bind(i64::from(limit) + 1)
            .fetch_all(&mut **tx)
            .await?
        };
        let more = rows.len() > usize::from(limit);
        let authors = chat::ConsoleAuthors::load(tx, row.id, row.owner_id).await?;
        let mut events = Vec::with_capacity(rows.len());
        for r in rows.iter().take(usize::from(limit)) {
            let origin: String = r.try_get("origin")?;
            let origin = EventOrigin::parse(&origin).ok_or_else(|| unavailable("origin"))?;
            let at: Timestamp = r.try_get("at")?;
            let kind: String = r.try_get("kind")?;
            let mut data: Value = r.try_get("payload")?;
            authors.fill(origin, &kind, at, &mut data);
            events.push(EventView {
                v: wrapt_threads_api::events::v1::VERSION,
                thread: row.key(),
                seq: u64::try_from(r.try_get::<i64, _>("seq")?).map_err(unavailable)?,
                at,
                turn: r.try_get("turn")?,
                origin,
                kind,
                data,
                parent: r.try_get("parent")?,
            });
        }
        let next_from = if more {
            events.last().map(|e| e.seq + 1)
        } else {
            None
        };
        Ok(EventPage {
            events,
            next_from,
            head: u64::try_from(row.last_seq).map_err(unavailable)?,
        })
    }

    pub(crate) async fn blob_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        id: Uuid,
    ) -> Result<BlobContent, Failure> {
        let (row, _) = self.visible(tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        let bytes: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT content FROM threads.event_blob WHERE id = $1 AND thread_id = $2",
        )
        .bind(id)
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(BlobContent {
            bytes: bytes.ok_or(ThreadsError::NotFound)?,
        })
    }

    pub(crate) async fn approvals_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<ApprovalView>, Failure> {
        let (row, _) = self.visible(tx, cx, key).await?;
        self.require_row(cx, Action::Read, &row)?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {APPROVAL_COLUMNS} FROM threads.approval WHERE thread_id = $1
             ORDER BY requested_at DESC, id DESC LIMIT 200"
        )))
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await?;
        rows.iter().map(view_of).collect()
    }

    pub(crate) async fn resolve_approval_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: ResolveApproval,
    ) -> Result<(ApprovalView, Vec<Appended>), Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.may_talk(cx, &row, caps, false)?;
        let message = input
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_owned);
        if message.as_ref().is_some_and(|m| m.chars().count() > 2000) {
            return Err(invalid("/message", "At most 2,000 characters.").into());
        }
        let current = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {APPROVAL_COLUMNS}, generation FROM threads.approval
             WHERE id = $1 AND thread_id = $2 FOR UPDATE"
        )))
        .bind(id)
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ThreadsError::NotFound)?;
        let view = view_of(&current)?;
        // A plan is decided once: "for this thread" has no meaning for it (TC5).
        if view.kind == ApprovalKind::Plan && input.decision == ApprovalDecision::AllowThread {
            return Err(invalid(
                "/decision",
                "A plan is started on or kept in planning; it cannot be allowed for the thread.",
            )
            .into());
        }
        match view.status {
            ApprovalStatus::Resolved if view.decision == Some(input.decision) => {
                return Ok((view, Vec::new()));
            }
            ApprovalStatus::Resolved => {
                return Err(conflict("The approval was decided already.").into());
            }
            ApprovalStatus::Expired => {
                return Err(conflict("The approval belongs to an earlier session.").into());
            }
            ApprovalStatus::Pending => {}
        }
        // An approval of an older sandbox generation can never be answered: the driver that
        // asked is gone.
        let generation: i64 = current.try_get("generation")?;
        let live: Option<i64> =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?;
        if live != Some(generation) || !row.status.has_driver() {
            // `set_desired` expires the approvals of an older generation; this is the guard
            // for a row that escaped it.
            return Err(conflict("The approval belongs to an earlier session.").into());
        }
        let now = cx.now();
        let by = cx.principal().user_id.as_uuid();
        sqlx::query(
            "UPDATE threads.approval SET status = 'resolved', decision = $2, decided_by = $3,
                decided_at = $4, message = $5 WHERE id = $1",
        )
        .bind(id)
        .bind(input.decision.as_str())
        .bind(by)
        .bind(now)
        .bind(&message)
        .execute(&mut **tx)
        .await?;
        self.enqueue_body(
            tx,
            cx,
            row.id,
            &DriverCommandBody::Approve {
                approval_id: ApprovalId::from_uuid(id),
                decision: input.decision,
                message: message.clone(),
            },
        )
        .await?;
        let card = chat::append(
            tx,
            row.id,
            row.number,
            live.unwrap_or(0),
            NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: now,
                turn: None,
                origin: EventOrigin::Chat,
                kind: EventKind::ApprovalResolved.as_str().to_owned(),
                data: json!({"approval_id": id, "decision": input.decision, "by": by, "message": message}),
            },
        )
        .await?;
        // One pending approval fewer: a new version of the thread (its pending count and pill).
        crate::repo::advance_version(tx, &mut row).await?;
        self.emit(
            tx,
            &row,
            "threads.approval.resolved",
            &ApprovalResolvedV1 {
                approval_id: id,
                decision: input.decision,
                by: Some(by),
            },
        )
        .await?;
        let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {APPROVAL_COLUMNS} FROM threads.approval WHERE id = $1"
        )))
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        Ok((view_of(&updated)?, vec![card]))
    }
}
