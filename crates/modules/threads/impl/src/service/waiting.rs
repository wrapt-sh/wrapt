//! Messages that wait while the container of their thread stops (ADR-0052).
//!
//! A chat message is a `send` command of one generation, and a driver is served the commands of
//! its own generation only. Every change of the desired state makes a new generation, so the
//! message has to follow, or it is lost:
//!
//! * One that **no driver ever fetched** moves along, with its place in the order.
//! * One that a driver **fetched and did not confirm** stays behind: the agent may have acted on
//!   it. The chat says so at the message and offers to send it again ([`Service::resend_in`]).
//! * Only commands of the generation just before count, and only those with a `message_seq`. What
//!   was lost earlier stays lost, and the other kinds of commands belong to the container they
//!   were written for.
//!
//! **During an upgrade** a server of the version before may run beside this one. It does not mark
//! what it hands out (`driver_command.fetched_at`): a message it handed out and nobody confirmed
//! looks unfetched here, and would run a second time if the container stops right then. The
//! self-hosted installation stops the old server before it starts the new one, so it has no such
//! window.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_threads_api::internal::DriverCommandBody;
use wrapt_threads_api::{
    EventOrigin, MessagePosted, PostMessage, SandboxDesiredState, ThreadKind, ThreadStatus,
    ThreadsError,
};

use super::{Failure, Service, conflict};
use crate::attachments::{AttachmentFact, MACHINE_TOO_OLD, machine_lacks_attachments};
use crate::chat::{self, Appended, NewChatEvent};
use crate::repo::ThreadRow;

/// The `system` event of a message that may not have arrived; `message` is its `seq`.
pub(crate) const UNDELIVERED_CODE: &str = "message.undelivered";
const UNDELIVERED_TEXT: &str = "This message may not have reached the agent.";
/// The conflict of sending a message again that is on its way, arrived or was sent again.
const NOT_LOST: &str =
    "This message is on its way, or it already reached the agent, or it was already sent again.";

/// The commands of thread `$1` that carry a message no driver has fetched.
macro_rules! waiting {
    () => {
        "thread_id = $1 AND kind = 'send' AND message_seq IS NOT NULL
           AND fetched_at IS NULL AND acked_at IS NULL"
    };
}

impl Service {
    /// Takes the waiting messages of the generation before `generation` along to it, and says in
    /// the chat which messages stay behind. Called where the generation changes, with the
    /// thread's row locked.
    ///
    /// A fetch under way holds the rows it hands out (`sandbox::driver_commands`), so the move
    /// waits for it and then sees them as fetched, and a fetch that comes later finds nothing in
    /// the old generation.
    pub(crate) async fn carry_messages(
        &self,
        tx: &mut Tx,
        row: &ThreadRow,
        generation: i64,
        desired: SandboxDesiredState,
        now: Timestamp,
    ) -> Result<(), Failure> {
        let before = generation - 1;
        // A thread that ends takes nothing along: it may be reopened much later, and must not
        // start to work on an old message then.
        let ends = matches!(
            desired,
            SandboxDesiredState::Finished | SandboxDesiredState::Purged
        );
        if !ends {
            sqlx::query(concat!(
                "UPDATE threads.driver_command SET generation = $3 WHERE generation = $2 AND ",
                waiting!()
            ))
            .bind(row.id)
            .bind(before)
            .bind(generation)
            .execute(&mut **tx)
            .await?;
        }
        let lost: Vec<i64> = sqlx::query_scalar(
            "SELECT message_seq FROM threads.driver_command
             WHERE thread_id = $1 AND generation = $2 AND kind = 'send'
               AND message_seq IS NOT NULL AND acked_at IS NULL
             ORDER BY seq",
        )
        .bind(row.id)
        .bind(before)
        .fetch_all(&mut **tx)
        .await?;
        let notes = lost
            .into_iter()
            .map(|message| NewChatEvent {
                parent: None,
                event_id: Uuid::now_v7(),
                at: now,
                turn: None,
                origin: EventOrigin::System,
                kind: "system".to_owned(),
                data: json!({
                    "code": UNDELIVERED_CODE,
                    "text": UNDELIVERED_TEXT,
                    "message": message,
                }),
            })
            .collect();
        let appended = chat::append_many(tx, row.id, row.number, generation, notes).await?;
        if !appended.is_empty() {
            let deps = self.deps.clone();
            tx.after_commit(move |_| {
                tokio::spawn(async move { chat::publish(&deps, &appended).await });
            });
        }
        Ok(())
    }

    /// Puts the messages that moved along behind the command just queued: the thread's first
    /// message, which admission queues again under a new number, was written before them.
    pub(crate) async fn behind_first_input(
        &self,
        tx: &mut Tx,
        thread: Uuid,
    ) -> Result<(), Failure> {
        sqlx::query(concat!(
            "WITH waiting AS (
                 SELECT seq AS old, row_number() OVER (ORDER BY seq) AS place,
                        count(*) OVER () AS many
                 FROM threads.driver_command
                 WHERE generation = (SELECT generation FROM threads.sandbox WHERE thread_id = $1)
                   AND ",
            waiting!(),
            "),
             numbered AS (
                 UPDATE threads.thread SET last_command_seq = last_command_seq + w.many
                 FROM (SELECT DISTINCT many FROM waiting) w
                 WHERE id = $1 RETURNING last_command_seq
             )
             UPDATE threads.driver_command c
             SET seq = n.last_command_seq - w.many + w.place
             FROM waiting w, numbered n
             WHERE c.thread_id = $1 AND c.seq = w.old"
        ))
        .bind(thread)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Notes whether the messages that wait in the thread's current generation resume it once its
    /// container is down. `true` counts once per message: a container that keeps stopping is not
    /// started again and again for the same message.
    pub(crate) async fn set_wakes(
        &self,
        tx: &mut Tx,
        thread: Uuid,
        wakes: bool,
    ) -> Result<(), Failure> {
        sqlx::query(concat!(
            "UPDATE threads.driver_command SET wakes = $2
             WHERE generation = (SELECT generation FROM threads.sandbox WHERE thread_id = $1)
               AND (wakes IS NULL OR NOT $2) AND ",
            waiting!()
        ))
        .bind(thread)
        .bind(wakes)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Resumes a suspended thread whose container is down when a message waits for that, in the
    /// name of the person who wrote it: the same as when somebody writes to a suspended thread.
    /// Through admission as every resume, so without a seat or a slot the thread queues. Not for
    /// a frozen person, and not while the thread is being handed over.
    pub(crate) async fn wake_for_messages(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<(), Failure> {
        if row.status != ThreadStatus::Suspended || row.kind == ThreadKind::LoopRun {
            return Ok(());
        }
        let handed_over: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.thread_handover
             WHERE thread_id = $1 AND phase = 'scrubbing')",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        if handed_over || crate::kill::is_frozen(tx, row.owner_id).await? {
            return Ok(());
        }
        let authors: Vec<(i64, Option<Uuid>)> = sqlx::query_as(concat!(
            "UPDATE threads.driver_command SET wakes = false
             WHERE generation = (SELECT generation FROM threads.sandbox WHERE thread_id = $1)
               AND wakes AND ",
            waiting!(),
            " RETURNING seq, created_by"
        ))
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await?;
        let Some((_, by)) = authors.into_iter().min_by_key(|(seq, _)| *seq) else {
            return Ok(());
        };
        self.resume_suspended(tx, cx, row, by.unwrap_or(row.owner_id))
            .await
    }

    /// Sends a message again that may not have arrived, as a new message of the caller
    /// (owner, collaborator) that names the old one, and resumes the thread if it is suspended.
    /// Once per message.
    pub(crate) async fn resend_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        seq: u64,
    ) -> Result<(MessagePosted, Vec<Appended>), Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        let suspended = row.status == ThreadStatus::Suspended;
        self.may_talk(cx, &row, caps, !suspended)?;
        super::not_a_loop_run(&row)?;
        let message = i64::try_from(seq).map_err(|_| ThreadsError::NotFound)?;
        let (command, payload, lost): (i64, Value, bool) = sqlx::query_as(
            "SELECT c.seq, c.payload, c.acked_at IS NULL AND c.generation < s.generation
             FROM threads.driver_command c JOIN threads.sandbox s ON s.thread_id = c.thread_id
             WHERE c.thread_id = $1 AND c.message_seq = $2",
        )
        .bind(row.id)
        .bind(message)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(ThreadsError::NotFound)?;
        if !lost {
            return Err(conflict(NOT_LOST).into());
        }
        let DriverCommandBody::Send {
            text,
            refs,
            attachments,
            plan,
            ..
        } = crate::sandbox::body_of("send", &payload)?
        else {
            return Err(ThreadsError::NotFound.into());
        };
        // The machine may be another one than the message was written for.
        if plan && !super::plan_mode_ok(tx, row.id).await? {
            return Err(ThreadsError::GuestOutdated.into());
        }
        if !attachments.is_empty() && machine_lacks_attachments(tx, row.id).await? {
            return Err(conflict(MACHINE_TOO_OLD).into());
        }
        // Settled: nobody sends it a second time.
        sqlx::query(
            "UPDATE threads.driver_command SET acked_at = $3, outcome = 'skipped'
             WHERE thread_id = $1 AND seq = $2",
        )
        .bind(row.id)
        .bind(command)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        let files: Vec<AttachmentFact> = attachments
            .into_iter()
            .map(|a| AttachmentFact {
                id: a.file_id,
                name: a.name,
                owner_ref: row.key(),
            })
            .collect();
        let input = PostMessage {
            text,
            refs,
            attachments: Vec::new(),
            // It was meant for a turn that ended with the container.
            interrupt: false,
            plan,
        };
        let posted = self
            .store_message(tx, cx, &mut row, input, &files, Some(message))
            .await?;
        if suspended {
            let by = cx.principal().user_id.as_uuid();
            self.resume_suspended(tx, cx, &mut row, by).await?;
        }
        Ok(posted)
    }
}
