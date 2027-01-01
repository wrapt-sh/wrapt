//! The held first message (threads-composer TC6): a thread created with `hold_first_input` keeps
//! its first message as a draft until the web has uploaded the files that go with it and calls
//! `POST /threads/{key}/first-input`; a draft nobody releases is sent without files after
//! 15 minutes by the `threads.first_input.release` sweep.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::events::v1::EventKind;
use wrapt_threads_api::internal::{DriverCommandBody, SendAttachment};
use wrapt_threads_api::{EventOrigin, MessagePosted, MessagePostedV1, MessageRole, ThreadsError};

use super::{Failure, Service, conflict, unavailable};
use crate::attachments::{AttachmentFact, event_attachments};
use crate::chat::{self, Appended, NewChatEvent};
use crate::repo::{self, ThreadRow, Which};
use crate::{SCHEMA, ThreadsDeps};

/// How long a held draft waits for its files before the sweep sends it without them.
pub const HOLD_MINUTES: i64 = 15;

/// The conflict of a post while the first message is held.
pub(crate) const STILL_PREPARING: &str = "The first message is still being prepared.";
/// The conflict of a release when nothing is held.
pub(crate) const ALREADY_SENT: &str = "The first message was already sent.";
/// The system note of a draft the sweep released without files.
pub(crate) const FILES_MISSING_CODE: &str = "first_input.files_missing";
/// The text of that note.
pub(crate) const FILES_MISSING_TEXT: &str =
    "The attached files did not arrive, so the first message was sent without them.";

/// Whether thread `id` holds its first message.
pub(crate) async fn holds_draft(tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
    Ok(
        sqlx::query_scalar(
            "SELECT first_input_draft IS NOT NULL FROM threads.thread WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?,
    )
}

impl Service {
    /// Releases the held first message of thread `key` for a person (owner or collaborator).
    pub(crate) async fn first_input_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        facts: &[AttachmentFact],
    ) -> Result<(MessagePosted, Vec<Appended>), Failure> {
        let (row, caps) = self.locked(tx, cx, key).await?;
        // No driver is needed: a thread still queued takes its message when it is admitted.
        self.writable(cx, &row, None)?;
        if !caps.talks() {
            return Err(ThreadsError::Forbidden.into());
        }
        super::not_a_loop_run(&row)?;
        let draft: Option<String> =
            sqlx::query_scalar("SELECT first_input_draft FROM threads.thread WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut **tx)
                .await?;
        let Some(draft) = draft else {
            return Err(conflict(ALREADY_SENT).into());
        };
        self.check_named_in(tx, &row, facts).await?;
        let by = cx.principal().user_id.as_uuid();
        self.release_draft(tx, cx, &row, &draft, by, facts, false)
            .await
    }

    /// Stores the draft as the thread's first message by `by`, takes it off the row and sends it
    /// when the thread has a running generation (otherwise admission sends it). `lapsed` adds the
    /// note of a draft whose files never came.
    #[allow(clippy::too_many_arguments)]
    async fn release_draft(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
        draft: &str,
        by: Uuid,
        facts: &[AttachmentFact],
        lapsed: bool,
    ) -> Result<(MessagePosted, Vec<Appended>), Failure> {
        let now = cx.now();
        let generation: i64 =
            sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await?
                .unwrap_or(0);
        // As at create: a `[[…]]` that is not an entity key (pasted code) is plain text.
        let refs: Vec<String> = super::create::message_refs(draft)
            .into_iter()
            .filter(|r| super::chat::ref_ok(r))
            .collect();
        // *Plan first* (TC5) was asked for at create and waited with the draft.
        let plan: bool =
            sqlx::query_scalar("SELECT first_input_plan FROM threads.thread WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut **tx)
                .await?;
        let mut data = json!({"text": draft, "by": by, "refs": refs});
        if plan {
            data["plan"] = json!(true);
        }
        if !facts.is_empty() {
            data["attachments"] = event_attachments(facts);
        }
        let stored = chat::append(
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
        self.record_attachments(tx, row, stored.seq, now, facts)
            .await?;
        sqlx::query(
            "UPDATE threads.thread
             SET first_input_draft = NULL, first_input_plan = false, first_input_seq = $2,
                 last_activity_at = $3
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(stored.seq)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        let mut appended = vec![stored.clone()];
        if lapsed {
            appended.push(
                self.append_note(tx, row, now, FILES_MISSING_CODE, FILES_MISSING_TEXT)
                    .await?,
            );
        }
        let seq = u64::try_from(stored.seq).map_err(unavailable)?;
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
        // A session that already started (a turn ran while the draft was held, from the console)
        // takes no first input: the message goes as an ordinary send, as a follow-up does.
        let started: bool =
            sqlx::query_scalar("SELECT session_started FROM threads.thread WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut **tx)
                .await?;
        if started {
            self.enqueue_message(
                tx,
                cx,
                row.id,
                stored.seq,
                &DriverCommandBody::Send {
                    text: draft.to_owned(),
                    refs,
                    attachments: facts
                        .iter()
                        .map(|f| SendAttachment {
                            name: f.name.clone(),
                            file_id: f.id,
                        })
                        .collect(),
                    interrupt: false,
                    plan,
                },
            )
            .await?;
            return Ok((MessagePosted { seq, queued: false }, appended));
        }
        // A generation already running has missed admission's hand-over of the first input.
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.sandbox
                            WHERE thread_id = $1 AND generation > 0 AND desired_state = 'running')",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        if running {
            self.enqueue_first_input(tx, cx, row).await?;
        }
        Ok((MessagePosted { seq, queued: false }, appended))
    }
}

/// Releases every draft held for [`HOLD_MINUTES`] without files, once each. Returns how many it
/// released.
///
/// # Errors
/// `Unavailable` when the candidates cannot be read.
pub(crate) async fn release_lapsed(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    let cx = Ctx::system("threads.first_input.release", deps.clock.clone());
    let cutoff = crate::sweeps::minus_secs(cx.now(), HOLD_MINUTES * 60);
    let ids: Vec<Uuid> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            Ok::<_, Failure>(
                sqlx::query_scalar(
                    "SELECT id FROM threads.thread
                     WHERE first_input_draft IS NOT NULL AND deleted_at IS NULL
                       AND created_at <= $1
                     ORDER BY created_at LIMIT 200",
                )
                .bind(cutoff)
                .fetch_all(&mut **tx)
                .await?,
            )
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let service = Service::new(deps.clone());
    let mut released = 0;
    for id in ids {
        let done = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let service = service.clone();
            let cx = cx.clone();
            Box::pin(async move {
                let row = repo::read_system(tx, Which::Id(id), true).await?;
                // Re-read under the lock: a person may have released it since the candidates.
                let draft: Option<String> =
                    sqlx::query("SELECT first_input_draft FROM threads.thread WHERE id = $1")
                        .bind(id)
                        .fetch_one(&mut **tx)
                        .await?
                        .try_get(0)?;
                let Some(draft) = draft else {
                    return Ok::<_, Failure>(None);
                };
                let by = row.owner_id;
                let (_, appended) = service
                    .release_draft(tx, &cx, &row, &draft, by, &[], true)
                    .await?;
                Ok(Some(appended))
            })
        })
        .await;
        match done {
            Ok(Some(appended)) => {
                chat::publish(deps, &appended).await;
                released += 1;
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %ThreadsError::from(e), "releasing one held first message failed");
            }
        }
    }
    Ok(released)
}
