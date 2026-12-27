//! `POST /sandbox/{id}/events` (plan D5): the batch of v1 events the driver reports.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_threads_api::events::v1::{
    ApprovalRequestedData, ApprovalResolvedData, ContextReportData, EventKind, GitStatusData,
    UsageData,
};
use wrapt_threads_api::internal::{
    AssignedSeq, EventBatch, EventBatchAck, InternalErrorCode, NewEvent,
};
use wrapt_threads_api::{
    ApprovalRequestedV2, ApprovalResolvedV1, Autonomy, DriverMode, Effort, FieldChange,
    GitRepoStatus, MessagePostedV1, MessageRole, SubagentEnd, SubagentFinishedV1,
    SubagentStartedV1, ThreadDriverChangedV1, ThreadGit, ThreadKind, ThreadsError,
};

use super::state::feed;
use super::{InternalError, fence, locate, number_of, system};
use crate::chat::{self, Appended, NewChatEvent};
use crate::lifecycle::Input;
use crate::repo::{self, ThreadRow};
use crate::service::{Failure, Service, draft_for, unavailable};
use crate::{SCHEMA, ThreadsDeps};
use wrapt_events::EventDraft;

/// Most events in one batch.
pub const MAX_BATCH: usize = 500;

/// Most repositories a `git.status` report may hold.
pub const MAX_GIT_REPOS: usize = 50;

/// Longest path, in bytes, a `git.status` report may hold.
pub const MAX_GIT_PATH: usize = 4096;

/// Most listed files per repository in the stored report (threadd enforces it; so do we).
const MAX_GIT_FILES: usize = 200;
/// The longest `repo` or `branch` of a `git.status` report, in bytes: with [`MAX_GIT_REPOS`]
/// the totals event (`from` and `to`) stays under the events platform's 64 KB payload, so a
/// valid report never fails its batch.
pub const MAX_GIT_NAME: usize = 200;

/// The largest token count a `context.report` may hold, for `used` and `window`.
pub const MAX_CONTEXT_TOKENS: u64 = 100_000_000;

/// What a committed batch asks the caller to publish.
struct Committed {
    ack: EventBatchAck,
    appended: Vec<Appended>,
    deltas: Vec<(String, Value)>,
}

/// `POST /sandbox/{id}/events`: stores a batch of v1 events and fans it out.
///
/// One transaction per batch with a constant number of set-based statements (plan F5): the thread
/// row is locked, one lookup finds the `event_id`s already seen (answered with their original
/// `seq`), the rest get one contiguous range of `seq`s reserved at once and are written by one
/// insert each for blobs (fields over 64 KB become `output_ref`, `diff_ref`), events and receipts,
/// then their reactions run in event order, and `turn.*`, `usage`, `approval.*` and `system`
/// (`driver.switched`) events update the thread; `session.started {session_id}` sets the Codex session id once. Deltas (`message.agent.delta`,
/// `tool.output.delta`) are neither stored nor given a `seq`: they go to `thread/delta`. After
/// the commit each stored event is published on `thread/output` with offset `seq`.
///
/// **`git.status`** (TC8) is a state report, not history: it gets no `seq`, is not written to
/// `threads.event` and is acknowledged at once (so the guest drops it from its outbox). A report
/// that does not parse or breaks its limits (more than [`MAX_GIT_REPOS`] repositories, a negative
/// count, a path over [`MAX_GIT_PATH`] bytes) is acknowledged and ignored, with a warning that
/// names no path. Of a live batch's reports only the last counts; it is applied at the end of the
/// batch ([`Reactions::finish`]): ignored when older than the stored one, otherwise stored in
/// `threads.thread.git` (files capped at 200 per repository, the rest counted in `more`) with
/// `sandbox.dirty` derived from it. `threads.thread.updated {changes: {git}}` goes out only when
/// the per-repo totals change, after the batch's `threads.message.posted` events (outbox order).
///
/// **`context.report`** (TC10) is a state report like `git.status`: no `seq`, not written to
/// `threads.event`, no receipt, acknowledged at once. A report that does not parse, has `used`
/// over [`MAX_CONTEXT_TOKENS`] or a `window` over it is acknowledged and ignored, with a warning
/// that holds no payload; a `window` of 0 counts as absent. Of a live batch's reports only the
/// last counts; it is applied at the end of the batch after the git report: ignored when the
/// stored report is of a newer generation, or of the same generation and a later time (an
/// out-of-order retry); a newer generation always replaces. The window is the report's, else the
/// model table's (it may stay unknown). The tokens, window, time and generation go to
/// `threads.thread` (an unchanged `(used, window)` keeps just the newer time and generation).
/// It emits no `threads.thread.updated` and bumps no version: a report arrives every turn, and each
/// such event would re-authorize and reindex the thread. The driver sends it before the turn's
/// `turn.completed`, so the figure is stored when that turn's status change refreshes the screen.
/// The `usage` accounting is not touched.
///
/// **Fencing differs from other calls**: a batch of a stale generation is stored (it
/// is history, for example the transcript flushed while suspending) but changes nothing else:
/// not the status, the driver, approvals, usage or any domain event, and its deltas are dropped.
/// The answer says `stale = true`.
///
/// # Errors
/// `NotFound`, `InvalidRequest` (more than [`MAX_BATCH`] events, an empty kind), `Unavailable`.
pub async fn ingest(
    deps: &ThreadsDeps,
    sandbox: &str,
    batch: &EventBatch,
) -> Result<EventBatchAck, InternalError> {
    number_of(sandbox)?;
    if batch.events.len() > MAX_BATCH || batch.events.iter().any(|e| e.kind.as_str().is_empty()) {
        return Err(InternalError::new(
            InternalErrorCode::InvalidRequest,
            format!("a batch holds 1 to {MAX_BATCH} events with a kind"),
        ));
    }
    let service = Service::new(deps.clone());
    let cx = system(deps);
    // F2-1: the values the core minted never reach the store or the stream.
    let mut batch = batch.clone();
    for event in &mut batch.events {
        super::redact::event_data(sandbox, &mut event.data);
    }
    let batch = &batch;
    let committed = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        let sandbox = sandbox.to_owned();
        let batch = batch.clone();
        Box::pin(async move { store(&service, tx, &cx, &sandbox, &batch).await })
    })
    .await
    .map_err(ThreadsError::from)?;
    chat::publish(deps, &committed.appended).await;
    for (key, data) in committed.deltas {
        deps.sink.delta(&key, data);
    }
    Ok(committed.ack)
}

/// How one event of a segment is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// A delta: live only, no `seq`.
    Delta,
    /// A state report, `git.status` (TC8) or `context.report` (TC10): acknowledged without a
    /// `seq`, kept out of `threads.event` and out of the receipts; the batch applies the last
    /// one of each kind.
    Report,
    /// Stored earlier (a receipt exists): answered with that `seq`.
    Seen(i64),
    /// The same `event_id` as an earlier event of the segment that is stored as `Store(k)`.
    Again(usize),
    /// An echo of a chat message, or a guest's resolution of a question: no `seq`.
    Dropped,
    /// Stored as the `k`th new event of the segment.
    Store(usize),
}

/// What the lookups of one segment found.
#[derive(Default)]
struct Found {
    /// R1: `event_id` to the stored `seq`.
    seen: HashMap<Uuid, i64>,
    /// R2: the candidate texts that repeat one of the thread's chat messages.
    echoes: HashSet<String>,
    /// R3: the approval ids that are questions of this thread.
    questions: HashSet<Uuid>,
    /// The single-event echo answers for candidates R2 could not take (a text with U+0000),
    /// by index in the segment.
    singles: HashMap<usize, bool>,
}

/// The text of an event that may be a driver's echo of a chat message: a chat-origin
/// `message.user` without `by` inside a turn with a string `text` (what [`repeats_chat_message`]
/// checks). Judged on the event as the guest sent it.
fn echo_text(event: &NewEvent) -> Option<&str> {
    if event.kind != EventKind::MessageUser
        || event.origin != wrapt_threads_api::EventOrigin::Chat
        || event.turn.is_none()
        || event.data.get("by").is_some()
    {
        return None;
    }
    event.data.get("text").and_then(Value::as_str)
}

/// Gives each event of a segment its fate, in today's order of checks (pure, no statements).
/// `Err(i)` means event `i` is an echo candidate whose text Postgres cannot take in a lookup (it
/// holds U+0000) and which is not a repeat: the caller answers it with the single-event query,
/// records it in [`Found::singles`] and decides again.
fn decide(events: &[NewEvent], found: &Found) -> Result<Vec<Fate>, usize> {
    let mut fates = Vec::with_capacity(events.len());
    let mut stored: HashMap<Uuid, usize> = HashMap::new();
    let mut next = 0;
    for (i, event) in events.iter().enumerate() {
        if event.kind.is_delta() {
            fates.push(Fate::Delta);
            continue;
        }
        if matches!(event.kind, EventKind::GitStatus | EventKind::ContextReport) {
            fates.push(Fate::Report);
            continue;
        }
        if let Some(seq) = found.seen.get(&event.event_id) {
            fates.push(Fate::Seen(*seq));
            continue;
        }
        if let Some(k) = stored.get(&event.event_id) {
            fates.push(Fate::Again(*k));
            continue;
        }
        if let Some(text) = echo_text(event) {
            let echo = if text.contains('\0') {
                *found.singles.get(&i).ok_or(i)?
            } else {
                found.echoes.contains(text)
            };
            if echo {
                // An old thread image echoed the message into its turn. It is answered without
                // a `seq` so the driver does not send it again.
                fates.push(Fate::Dropped);
                continue;
            }
        }
        // The guest is untrusted: it cannot name who spoke or who decided (F2-3), and it
        // cannot resolve a question, which only a person answers: the event is dropped
        // so the card stays open.
        if event.kind == EventKind::ApprovalResolved
            && let Ok(res) = serde_json::from_value::<ApprovalResolvedData>(event.data.clone())
            && found.questions.contains(&res.approval_id)
        {
            fates.push(Fate::Dropped);
            continue;
        }
        stored.insert(event.event_id, next);
        fates.push(Fate::Store(next));
        next += 1;
    }
    Ok(fates)
}

/// Cuts a batch into the runs that are looked up, decided, written and reacted to one after the
/// other. A new run starts at a non-delta `approval.resolved` whose approval id an
/// `approval.requested` of the current run names: its question check must read the approval the
/// request's reaction inserted (or did not insert), so the request's reaction runs first. Nearly
/// every batch is one run; an empty batch has none.
fn segments(events: &[NewEvent]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut requested: HashSet<Uuid> = HashSet::new();
    for (j, event) in events.iter().enumerate() {
        match event.kind {
            EventKind::ApprovalResolved => {
                if let Ok(res) = serde_json::from_value::<ApprovalResolvedData>(event.data.clone())
                    && requested.contains(&res.approval_id)
                {
                    out.push(start..j);
                    start = j;
                    requested.clear();
                }
            }
            EventKind::ApprovalRequested => {
                if let Ok(req) = serde_json::from_value::<ApprovalRequestedData>(event.data.clone())
                {
                    requested.insert(req.approval_id);
                }
            }
            _ => {}
        }
    }
    if start < events.len() {
        out.push(start..events.len());
    }
    out
}

/// The lookups of one segment (R1 to R3): constant statements, whatever its size.
async fn look_up(tx: &mut Tx, thread: Uuid, events: &[NewEvent]) -> Result<Found, Failure> {
    let mut found = Found::default();
    let ids: Vec<Uuid> = {
        let mut seen = HashSet::new();
        events
            .iter()
            .filter(|e| e.kind.is_persisted() && seen.insert(e.event_id))
            .map(|e| e.event_id)
            .collect()
    };
    if ids.is_empty() {
        return Ok(found);
    }
    let rows: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT event_id, seq FROM threads.event_receipt WHERE thread_id = $1 AND event_id = ANY($2)",
    )
    .bind(thread)
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    found.seen = rows.into_iter().collect();
    let unseen = |e: &&NewEvent| e.kind.is_persisted() && !found.seen.contains_key(&e.event_id);
    // Texts with U+0000 are left out: Postgres rejects the whole statement for one, and the
    // event may be a repeat that never reaches its echo check. The walk asks about it singly
    // when it is reached.
    let mut texts: Vec<&str> = events
        .iter()
        .filter(unseen)
        .filter_map(echo_text)
        .filter(|t| !t.contains('\0'))
        .collect();
    texts.sort_unstable();
    texts.dedup();
    let mut approvals: Vec<Uuid> = events
        .iter()
        .filter(unseen)
        .filter(|e| e.kind == EventKind::ApprovalResolved)
        .filter_map(|e| serde_json::from_value::<ApprovalResolvedData>(e.data.clone()).ok())
        .map(|res| res.approval_id)
        .collect();
    approvals.sort_unstable();
    approvals.dedup();
    if !texts.is_empty() {
        let echoes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT payload->>'text' FROM threads.event
             WHERE thread_id = $1 AND kind = 'message.user' AND origin = 'chat'
               AND turn IS NULL AND payload ? 'by' AND payload->>'text' = ANY($2)",
        )
        .bind(thread)
        .bind(&texts)
        .fetch_all(&mut **tx)
        .await?;
        found.echoes = echoes.into_iter().collect();
    }
    if !approvals.is_empty() {
        let questions: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM threads.approval
             WHERE thread_id = $1 AND kind = 'question' AND id = ANY($2)",
        )
        .bind(thread)
        .bind(&approvals)
        .fetch_all(&mut **tx)
        .await?;
        found.questions = questions.into_iter().collect();
    }
    Ok(found)
}

async fn store(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    sandbox: &str,
    batch: &EventBatch,
) -> Result<Committed, Failure> {
    let (mut row, sb) = locate(tx, sandbox, true).await?;
    crate::runner::lease::check_epoch(tx, sandbox, batch.epoch).await?;
    let stale = fence(&sb, batch.generation).is_err();
    let generation = i64::try_from(batch.generation).unwrap_or(i64::MAX);
    let key = row.key();
    let now = cx.now();
    let mut assigned = Vec::with_capacity(batch.events.len());
    let mut appended = Vec::new();
    let mut deltas = Vec::new();
    let mut active = false;
    let mut reactions = Reactions::default();
    if !stale {
        row.last_activity_at = Some(now);
    }
    for range in segments(&batch.events) {
        let events = &batch.events[range];
        let mut found = look_up(tx, row.id, events).await?;
        let fates = loop {
            match decide(events, &found) {
                Ok(fates) => break fates,
                Err(i) => {
                    // Fails in Postgres for the U+0000, as it always did.
                    let echo = repeats_chat_message(tx, row.id, &events[i]).await?;
                    found.singles.insert(i, echo);
                }
            }
        };
        let new: Vec<NewEvent> = events
            .iter()
            .zip(&fates)
            .filter(|(_, fate)| matches!(fate, Fate::Store(_)))
            .map(|(event, _)| untrusted(event))
            .collect();
        let stored = chat::append_many(
            tx,
            row.id,
            row.number,
            generation,
            new.iter()
                .map(|event| NewChatEvent {
                    parent: event.parent.clone(),
                    event_id: event.event_id,
                    at: event.at,
                    turn: event.turn.clone(),
                    origin: event.origin,
                    kind: event.kind.as_str().to_owned(),
                    data: event.data.clone(),
                })
                .collect(),
        )
        .await?;
        for (event, fate) in events.iter().zip(&fates) {
            let seq = match fate {
                Fate::Delta => {
                    if !stale {
                        deltas.push((key.clone(), delta_json(&key, event)));
                    }
                    None
                }
                Fate::Dropped => None,
                Fate::Report => {
                    // A late batch of an old generation changes nothing, as for every reaction.
                    if !stale {
                        if event.kind == EventKind::ContextReport {
                            reactions.context_report(event, generation);
                        } else {
                            reactions.git_report(event, generation);
                        }
                    }
                    None
                }
                Fate::Seen(seq) => Some(*seq),
                Fate::Again(k) | Fate::Store(k) => Some(stored[*k].seq),
            };
            assigned.push(AssignedSeq {
                event_id: event.event_id,
                seq: seq
                    .map(|seq| u64::try_from(seq).map_err(unavailable))
                    .transpose()?,
            });
        }
        if !stale {
            for (event, stored) in new.iter().zip(&stored) {
                active = true;
                reactions
                    .react(service, tx, cx, &mut row, &sb.generation, event, stored)
                    .await?;
            }
        }
        let mut stored = stored;
        // The stream serves what the events API serves: a console line names its author (D6).
        if stored.iter().any(|a| {
            a.json["kind"] == "message.user"
                && a.json["origin"] == "console"
                && a.json["data"].get("by").is_none()
        }) {
            let authors = chat::ConsoleAuthors::load(tx, row.id, row.owner_id).await?;
            for event in &mut stored {
                authors.fill_json(&mut event.json);
            }
        }
        appended.extend(stored);
    }
    reactions.finish(service, tx, cx, &mut row).await?;
    if active {
        // The row may have been saved by a transition; the activity time is not part of its
        // version, so write it directly as well. A change to the subagents moved the version in
        // memory only (`Reactions::version_subagents`): it is stored here, never backwards.
        sqlx::query(
            "UPDATE threads.thread SET last_activity_at = $2, version = GREATEST(version, $3)
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(now)
        .bind(row.version)
        .execute(&mut **tx)
        .await?;
    }
    Ok(Committed {
        ack: EventBatchAck { assigned, stale },
        appended,
        deltas,
    })
}

/// Whether `event` is a driver's echo of a chat message the core already stored when it was
/// posted: a chat-origin `message.user` without `by` inside a turn, whose text repeats one of the
/// thread's chat messages (they carry `by`). Console prompts are never echoes. The batch lookup
/// ([`look_up`]) answers this for every text Postgres can take; this single-event query is the
/// fallback for a text it cannot (one with U+0000), which fails the batch as it always did.
async fn repeats_chat_message(
    tx: &mut Tx,
    thread_id: Uuid,
    event: &NewEvent,
) -> Result<bool, Failure> {
    let Some(text) = echo_text(event) else {
        return Ok(false);
    };
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM threads.event
         WHERE thread_id = $1 AND kind = 'message.user' AND origin = 'chat'
           AND turn IS NULL AND payload ? 'by' AND payload->>'text' = $2
         LIMIT 1",
    )
    .bind(thread_id)
    .bind(text)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

/// A guest event without the identity it claims. Only the control plane knows who a person
/// is (ADR-0057 control 11): a guest `message.user` is console input, never a chat message
/// of a named person, and a guest `approval.resolved` carries no `by`.
fn untrusted(event: &NewEvent) -> NewEvent {
    let mut event = event.clone();
    // The guest is untrusted: a `parent` outside 1 to 200 characters is treated as absent.
    if event
        .parent
        .as_ref()
        .is_some_and(|p| !(1..=200).contains(&p.chars().count()))
    {
        event.parent = None;
    }
    if matches!(
        event.kind,
        EventKind::MessageUser | EventKind::ApprovalResolved
    ) && let Value::Object(map) = &mut event.data
    {
        map.remove("by");
    }
    if event.kind == EventKind::MessageUser {
        event.origin = wrapt_threads_api::EventOrigin::Console;
    }
    event
}

/// The published form of a delta: the event without a `seq`.
fn delta_json(key: &str, event: &NewEvent) -> Value {
    let mut json = json!({
        "v": wrapt_threads_api::events::v1::VERSION,
        "thread": key,
        "at": event.at,
        "turn": event.turn,
        "origin": event.origin,
        "kind": event.kind.as_str(),
        "data": event.data,
    });
    // The guest is untrusted here too: a `parent` outside 1 to 200 characters is dropped.
    if let (Some(parent), Value::Object(map)) = (untrusted(event).parent, &mut json) {
        map.insert("parent".to_owned(), json!(parent));
    }
    json
}

/// Stores a pending approval of the thread's current generation and announces it
/// (`threads.approval.requested`, which raises the Inbox item). Returns whether the approval is
/// new: a retried request is stored and announced once. Shared by the driver's
/// `approval.requested` event and the agent's `threads.request_approval` tool. A new approval is
/// a new version of the thread (its pending count and pill); the row must be locked.
#[allow(clippy::too_many_arguments)] // the request, where it belongs, and the subagent that asked
pub(crate) async fn open_approval(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    row: &mut ThreadRow,
    generation: i64,
    seq: u64,
    req: &ApprovalRequestedData,
    subagent: Option<&str>,
) -> Result<bool, Failure> {
    let tool = req
        .details
        .get("tool")
        .and_then(Value::as_str)
        .map(|t| t.chars().take(200).collect::<String>());
    let created = sqlx::query(
        "INSERT INTO threads.approval (id, thread_id, generation, kind, call_id, tool, request, status, requested_at, subagent)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', $8, $9) ON CONFLICT (id) DO NOTHING",
    )
    .bind(req.approval_id)
    .bind(row.id)
    .bind(generation)
    .bind(req.kind.as_str())
    .bind(&req.call_id)
    .bind(&tool)
    .bind(&req.details)
    .bind(cx.now())
    .bind(subagent)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if created == 0 {
        return Ok(false);
    }
    repo::advance_version(tx, row).await?;
    let approvers: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM threads.thread_member
         WHERE thread_id = $1 AND role IN ('owner', 'collaborator')
         ORDER BY role DESC, added_at",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    service
        .emit(
            tx,
            row,
            "threads.approval.requested",
            &ApprovalRequestedV2 {
                approval_id: req.approval_id,
                kind: req.kind,
                tool,
                seq,
                generation: u64::try_from(generation).unwrap_or(0),
                approvers,
                title: crate::sweeps::notice_title(row),
            },
        )
        .await?;
    Ok(true)
}

/// The effects of the stored events of the live generation, in event order.
///
/// **Reactions run after the segment's inserts**, not between the events: a reaction that reads
/// `threads.event` must bound itself by the event's `seq` (as `loop_report::last_agent_message`
/// does), or it would see events that came after the one it reacts to. Writes that only add up are
/// gathered and written once (plan F5): the loop run's session mark, the first-message title claim,
/// the `threads.message.posted` drafts (written by one `emit_many` right before any other reaction
/// that can emit, and at the end, so the outbox order is the event order) and the usage rows.
#[derive(Default)]
struct Reactions {
    /// The loop run's session mark has been written in this batch.
    session_marked: bool,
    /// The title claim has been attempted in this batch (after the first, `untitled` is false).
    title_tried: bool,
    /// `threads.message.posted` events built but not yet written.
    posted: Vec<EventDraft>,
    /// Usage rows to add at the end.
    usage: Vec<UsageData>,
    /// The last valid `git.status` report of the batch (TC8) and its generation, applied at
    /// the end.
    git: Option<(ThreadGit, i64)>,
    /// Subagent starts of this batch, for the projection (TC7).
    starts: Vec<SubagentStart>,
    /// Subagent finishes of this batch.
    finishes: Vec<SubagentFinish>,
    /// The `tool_use_id`s queued as starts in this batch.
    started: HashSet<String>,
    /// The `seq` of the last `turn.completed` of this batch that did not end `done`: running
    /// subagents that started before it are stopped.
    sweep: Option<i64>,
    /// The batch changed the thread's subagents, and the row's version moved on for it.
    subagents_versioned: bool,
    /// The last valid `context.report` of the batch (TC10), its time and generation.
    context: Option<(ContextReportData, Timestamp, i64)>,
}

/// Checks a `git.status` report against its limits.
fn valid_git(data: &GitStatusData) -> bool {
    data.repos.len() <= MAX_GIT_REPOS
        && data.repos.iter().all(|r| {
            r.repo.len() <= MAX_GIT_NAME
                && r.branch.as_ref().is_none_or(|b| b.len() <= MAX_GIT_NAME)
                && [r.ahead, r.files_changed, r.additions, r.deletions, r.more]
                    .iter()
                    .all(|n| *n >= 0)
                && r.files
                    .iter()
                    .all(|f| f.additions >= 0 && f.deletions >= 0 && f.path.len() <= MAX_GIT_PATH)
        })
}

/// Checks a `context.report` against its limits.
fn valid_context(data: &ContextReportData) -> bool {
    data.used <= MAX_CONTEXT_TOKENS && data.window.is_none_or(|w| w <= MAX_CONTEXT_TOKENS)
}

/// The per-repo totals of a report: what `threads.thread.updated` carries (never the files).
fn totals(repos: &[GitRepoStatus]) -> Value {
    Value::Array(
        repos
            .iter()
            .map(|r| {
                json!({
                    "repo": r.repo,
                    "branch": r.branch,
                    "ahead": r.ahead,
                    "files_changed": r.files_changed,
                    "additions": r.additions,
                    "deletions": r.deletions,
                })
            })
            .collect(),
    )
}

/// A subagent-family `tool.started`, queued for `threads.subagent`.
struct SubagentStart {
    id: String,
    kind: String,
    title: String,
    at: wrapt_core::Timestamp,
    seq: i64,
}

/// A subagent's `tool.completed`, queued for `threads.subagent`.
struct SubagentFinish {
    id: String,
    status: SubagentEnd,
    at: wrapt_core::Timestamp,
    seq: i64,
}

/// The first non-empty line of `text`, at most `max` characters.
fn line_of(text: &str, max: usize) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(line.chars().take(max).collect())
}

/// The `tool_use_id`, kind and title of a subagent-family `tool.started`; `None` when its
/// call id is not 1 to 200 characters.
fn subagent_start(data: &Value) -> Option<(String, String, String)> {
    let id = data.get("call_id").and_then(Value::as_str)?;
    if !(1..=200).contains(&id.chars().count()) {
        return None;
    }
    let input = data.get("input");
    let text = |key: &str, max: usize| {
        input
            .and_then(|i| i.get(key))
            .and_then(Value::as_str)
            .and_then(|t| line_of(t, max))
    };
    let kind = text("subagent_type", 100)
        .or_else(|| {
            data.get("name")
                .and_then(Value::as_str)
                .and_then(|n| line_of(n, 100))
        })
        .unwrap_or_else(|| "subagent".to_owned());
    let title = text("description", 500)
        .or_else(|| text("prompt", 500))
        .unwrap_or_else(|| kind.clone());
    Some((id.to_owned(), kind, title))
}

impl Reactions {
    /// Keeps the report of a live-generation `git.status` event, replacing an earlier one of the
    /// batch. A malformed report is ignored with a warning that holds no path.
    fn git_report(&mut self, event: &NewEvent, generation: i64) {
        match serde_json::from_value::<GitStatusData>(event.data.clone()) {
            Ok(mut data) if valid_git(&data) => {
                for repo in &mut data.repos {
                    let over = repo.files.len().saturating_sub(MAX_GIT_FILES);
                    if over > 0 {
                        repo.files.truncate(MAX_GIT_FILES);
                        repo.more = repo.more.saturating_add(i64::try_from(over).unwrap_or(0));
                    }
                }
                self.git = Some((
                    ThreadGit {
                        repos: data.repos,
                        reported_at: event.at,
                    },
                    generation,
                ));
            }
            _ => tracing::warn!(
                kind = "git.status",
                "a malformed git.status report was ignored"
            ),
        }
    }

    /// Keeps the last valid `context.report` of the batch; a malformed one is ignored with a
    /// warning that holds no payload.
    fn context_report(&mut self, event: &NewEvent, generation: i64) {
        match serde_json::from_value::<ContextReportData>(event.data.clone()) {
            Ok(mut data) if valid_context(&data) => {
                data.window = data.window.filter(|w| *w > 0);
                self.context = Some((data, event.at, generation));
            }
            _ => tracing::warn!(
                kind = "context.report",
                "a malformed context.report was ignored"
            ),
        }
    }

    /// Applies the batch's context report: see [`ingest`]. The thread row is locked for the batch.
    async fn apply_context(&mut self, tx: &mut Tx, row: &ThreadRow) -> Result<(), Failure> {
        let Some((data, at, generation)) = self.context.take() else {
            return Ok(());
        };
        let (tokens, window, old_at, old_generation): (
            Option<i64>,
            Option<i64>,
            Option<Timestamp>,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT context_tokens, context_window, context_at, context_generation
             FROM threads.thread WHERE id = $1",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await?;
        let newer_generation = old_generation.is_none_or(|g| generation > g);
        if let Some(g) = old_generation
            && (generation < g || (generation == g && old_at.as_ref().is_some_and(|old| at < *old)))
        {
            return Ok(());
        }
        let used = i64::try_from(data.used).unwrap_or(i64::MAX);
        // The window is the agent's own report: no agent's listing carries one, so the catalogs
        // have none to fall back on (OS5b-1 D5).
        let window_now = data.window.map(|w| i64::try_from(w).unwrap_or(i64::MAX));
        let old = tokens.map(|t| (t, window));
        if old == Some((used, window_now)) {
            if newer_generation || old_at.as_ref().is_none_or(|old| at > *old) {
                sqlx::query(
                    "UPDATE threads.thread SET context_at = $2, context_generation = $3 WHERE id = $1",
                )
                .bind(row.id)
                .bind(at)
                .bind(generation)
                .execute(&mut **tx)
                .await?;
            }
            return Ok(());
        }
        sqlx::query(
            "UPDATE threads.thread
             SET context_tokens = $2, context_window = $3, context_at = $4, context_generation = $5
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(used)
        .bind(window_now)
        .bind(at)
        .bind(generation)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Applies the batch's report: see [`ingest`]. The thread row is locked for the batch.
    async fn apply_git(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<(), Failure> {
        let Some((new, generation)) = self.git.take() else {
            return Ok(());
        };
        let stored: Option<Value> =
            sqlx::query_scalar("SELECT git FROM threads.thread WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut **tx)
                .await?;
        // The stored report keeps its generation beside the served fields (`Thread.git` does
        // not show it): times are compared only within one generation, since a resumed thread
        // may run on a machine whose clock is behind.
        let old_generation = stored
            .as_ref()
            .and_then(|v| v.get("generation"))
            .and_then(Value::as_i64);
        let old = stored.and_then(|v| serde_json::from_value::<ThreadGit>(v).ok());
        let mut value = serde_json::to_value(&new).map_err(unavailable)?;
        value["generation"] = json!(generation);
        let at: &Timestamp = &new.reported_at;
        if let Some(old) = &old {
            let newer_generation = old_generation.is_some_and(|g| generation > g);
            // An out-of-order retry.
            if !newer_generation && *at < old.reported_at {
                return Ok(());
            }
            // Nothing new: no version and no event, but the newer time is kept, so a delayed
            // report taken before this one is still recognised as older.
            if old.repos == new.repos {
                if newer_generation || *at > old.reported_at {
                    sqlx::query("UPDATE threads.thread SET git = $2 WHERE id = $1")
                        .bind(row.id)
                        .bind(&value)
                        .execute(&mut **tx)
                        .await?;
                }
                return Ok(());
            }
        }
        sqlx::query("UPDATE threads.thread SET git = $2 WHERE id = $1")
            .bind(row.id)
            .bind(&value)
            .execute(&mut **tx)
            .await?;
        let dirty = new.repos.iter().any(|r| r.files_changed > 0 || r.ahead > 0);
        sqlx::query("UPDATE threads.sandbox SET dirty = $2 WHERE thread_id = $1")
            .bind(row.id)
            .bind(dirty)
            .execute(&mut **tx)
            .await?;
        let from = old.as_ref().map(|o| totals(&o.repos));
        let to = totals(&new.repos);
        if from.as_ref() != Some(&to) {
            repo::save(tx, cx, row).await?;
            let mut changes = std::collections::BTreeMap::new();
            changes.insert(
                "git".to_owned(),
                FieldChange {
                    from: from.unwrap_or(Value::Null),
                    to,
                },
            );
            service.emit_updated(tx, row, changes).await?;
        }
        Ok(())
    }

    /// A change to the thread's subagents is a new version of the thread (they are part of its
    /// summary), once per batch: the row in memory moves on before the change's event is built, so
    /// the event carries it and realtime does not skip it as a version the client holds (ADR-0021).
    /// `ingest` stores the version with the batch's activity time, in the statement it already runs.
    fn version_subagents(&mut self, row: &mut ThreadRow) -> Result<(), Failure> {
        if !self.subagents_versioned {
            row.version = row
                .version
                .next()
                .ok_or_else(|| unavailable("version exhausted"))?;
            self.subagents_versioned = true;
        }
        Ok(())
    }

    /// Writes the queued `threads.message.posted` events, in order.
    async fn flush(&mut self, service: &Service, tx: &mut Tx) -> Result<(), Failure> {
        if !self.posted.is_empty() {
            service
                .deps
                .events
                .emit_many(tx, std::mem::take(&mut self.posted))
                .await?;
        }
        Ok(())
    }

    /// The effects of one stored event of the live generation.
    #[allow(clippy::too_many_arguments)]
    async fn react(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        generation: &i64,
        event: &NewEvent,
        stored: &Appended,
    ) -> Result<(), Failure> {
        let seq = u64::try_from(stored.seq).map_err(unavailable)?;
        // The agent has taken the thread's first input: it is no longer pending, and later
        // bindings resume the session. One statement per thread for its whole
        // life: the row carries the marker, and it is once per batch before that.
        if !self.session_marked
            && !row.session_started
            && matches!(
                event.kind,
                EventKind::TurnStarted | EventKind::TurnCompleted | EventKind::MessageAgent
            )
        {
            crate::service::mark_session_started(tx, row.id).await?;
            row.session_started = true;
            self.session_marked = true;
        }
        match &event.kind {
            EventKind::TurnStarted => {
                self.flush(service, tx).await?;
                feed(service, tx, cx, row, Input::TurnStarted, "turn", None).await?;
            }
            EventKind::ToolStarted
                if event.data.get("family").and_then(Value::as_str) == Some("subagent") =>
            {
                if let Some((id, kind, title)) = subagent_start(&event.data) {
                    self.version_subagents(row)?;
                    self.posted.push(draft_for(
                        row,
                        "threads.subagent.started",
                        &SubagentStartedV1 {
                            tool_use_id: id.clone(),
                            kind: kind.clone(),
                            title: title.clone(),
                            seq,
                        },
                    )?);
                    self.started.insert(id.clone());
                    self.starts.push(SubagentStart {
                        id,
                        kind,
                        title,
                        at: event.at,
                        seq: stored.seq,
                    });
                }
            }
            EventKind::ToolCompleted => {
                let id = event
                    .data
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|id| (1..=200).contains(&id.chars().count()));
                let subagent = event.data.get("family").and_then(Value::as_str) == Some("subagent")
                    || id.is_some_and(|id| self.started.contains(id));
                if let (true, Some(id)) = (subagent, id) {
                    let status = if event.data.get("status").and_then(Value::as_str) == Some("ok") {
                        SubagentEnd::Done
                    } else {
                        SubagentEnd::Failed
                    };
                    self.version_subagents(row)?;
                    self.posted.push(draft_for(
                        row,
                        "threads.subagent.finished",
                        &SubagentFinishedV1 {
                            tool_use_id: id.to_owned(),
                            status,
                            seq,
                        },
                    )?);
                    self.finishes.push(SubagentFinish {
                        id: id.to_owned(),
                        status,
                        at: event.at,
                        seq: stored.seq,
                    });
                }
            }
            EventKind::TurnCompleted => {
                if event.data.get("status").and_then(Value::as_str) != Some("done") {
                    self.sweep = Some(stored.seq);
                }
                self.flush(service, tx).await?;
                feed(service, tx, cx, row, Input::TurnCompleted, "turn", None).await?;
                // A loop run whose agent ends its turn has nothing more to do (AG6d D8).
                if row.kind == wrapt_threads_api::ThreadKind::LoopRun
                    && let Some(outcome) = event
                        .data
                        .get("status")
                        .and_then(Value::as_str)
                        .and_then(crate::loop_report::ReportOutcome::for_turn)
                {
                    crate::loop_report::request_report(
                        &service.deps,
                        tx,
                        row,
                        outcome,
                        cx.now(),
                        Some(stored.seq),
                    )
                    .await?;
                }
            }
            EventKind::MessageUser | EventKind::MessageAgent => {
                let user = event.kind == EventKind::MessageUser;
                // Only a message with a first line makes a claim, and only the first claim of
                // the batch matters: after it the thread is no longer untitled.
                if user
                    && !self.title_tried
                    && let Some(text) = event.data.get("text").and_then(Value::as_str)
                    && !crate::service::create::first_line(text).is_empty()
                {
                    self.flush(service, tx).await?;
                    self.title_tried = true;
                    service.title_from_first_message(tx, cx, row, text).await?;
                }
                let by = event
                    .data
                    .get("by")
                    .and_then(Value::as_str)
                    .and_then(|s| Uuid::parse_str(s).ok());
                // A subagent's message is not the thread's.
                if event.parent.is_none() {
                    self.posted.push(draft_for(
                        row,
                        "threads.message.posted",
                        &MessagePostedV1 {
                            seq,
                            role: if user {
                                MessageRole::User
                            } else {
                                MessageRole::Agent
                            },
                            origin: event.origin,
                            by: if user { by } else { None },
                        },
                    )?);
                }
            }
            EventKind::Usage => {
                if let Ok(usage) = serde_json::from_value::<UsageData>(event.data.clone()) {
                    self.usage.push(usage);
                }
            }
            EventKind::ApprovalRequested => {
                if let Ok(req) = serde_json::from_value::<ApprovalRequestedData>(event.data.clone())
                {
                    self.flush(service, tx).await?;
                    open_approval(
                        service,
                        tx,
                        cx,
                        row,
                        *generation,
                        seq,
                        &req,
                        event.parent.as_deref(),
                    )
                    .await?;
                }
            }
            EventKind::ApprovalResolved => {
                if let Ok(res) = serde_json::from_value::<ApprovalResolvedData>(event.data.clone())
                {
                    self.flush(service, tx).await?;
                    // A decision made in the console: the driver reports it, without a person
                    // (the guest cannot name one). A question is answered by a person in the
                    // chat only (F2-3).
                    let updated = sqlx::query(
                        "UPDATE threads.approval SET status = 'resolved', decision = $3, decided_by = $4,
                            decided_at = $5, message = $6
                         WHERE id = $1 AND thread_id = $2 AND status = 'pending'
                           AND kind <> 'question'",
                    )
                    .bind(res.approval_id)
                    .bind(row.id)
                    .bind(res.decision.as_str())
                    .bind(None::<Uuid>)
                    .bind(cx.now())
                    .bind(
                        res.message
                            .as_deref()
                            .map(|m| m.chars().take(2000).collect::<String>()),
                    )
                    .execute(&mut **tx)
                    .await?
                    .rows_affected();
                    if updated == 1 {
                        repo::advance_version(tx, row).await?;
                        service
                            .emit(
                                tx,
                                row,
                                "threads.approval.resolved",
                                &ApprovalResolvedV1 {
                                    approval_id: res.approval_id,
                                    decision: res.decision,
                                    by: None,
                                },
                            )
                            .await?;
                    }
                }
            }
            EventKind::System => {
                let code = event.data.get("code").and_then(Value::as_str);
                // The Codex driver reports the session it created; Claude threads got theirs at
                // creation. Set once, never overwritten; a malformed id is ignored.
                // OpenCode's id is not a UUID (`ses_…`): kept as a key, so a machine that lost its
                // volume still resumes and says the session was lost (M5). Its driver reports a
                // session only when it creates one, so the latest replaces an earlier one that a
                // lost volume took with it.
                if code == Some("session.started")
                    && row.agent == wrapt_threads_api::ThreadAgent::Opencode
                    && let Some(key) = event
                        .data
                        .get("session_id")
                        .and_then(Value::as_str)
                        .filter(|k| valid_session_key(k))
                {
                    let set = sqlx::query(
                        "UPDATE threads.thread SET agent_session_key = $2
                         WHERE id = $1 AND agent_session_key IS DISTINCT FROM $2",
                    )
                    .bind(row.id)
                    .bind(key)
                    .execute(&mut **tx)
                    .await?
                    .rows_affected();
                    if set == 1 {
                        row.agent_session_key = Some(key.to_owned());
                    }
                }
                if code == Some("session.started")
                    && row.agent_session_id.is_none()
                    && let Some(id) = event
                        .data
                        .get("session_id")
                        .and_then(Value::as_str)
                        .and_then(|t| t.parse::<Uuid>().ok())
                {
                    let set = sqlx::query(
                        "UPDATE threads.thread SET agent_session_id = $2
                         WHERE id = $1 AND agent_session_id IS NULL",
                    )
                    .bind(row.id)
                    .bind(id)
                    .execute(&mut **tx)
                    .await?
                    .rows_affected();
                    if set == 1 {
                        row.agent_session_id = Some(id);
                    }
                }
                let to = event
                    .data
                    .get("to")
                    .and_then(Value::as_str)
                    .and_then(DriverMode::parse);
                if let (Some("driver.switched"), Some(to)) = (code, to)
                    && row.driver != to
                {
                    self.flush(service, tx).await?;
                    let from = row.driver;
                    row.driver = to;
                    repo::save(tx, cx, row).await?;
                    service
                        .emit(
                            tx,
                            row,
                            "threads.thread.driver_changed",
                            &ThreadDriverChangedV1 { from, to },
                        )
                        .await?;
                }
                match code {
                    Some("permission.refused") => {
                        self.permission_refused(service, tx, cx, row, &event.data)
                            .await?;
                    }
                    Some("model.refused") => {
                        self.model_refused(service, tx, cx, row, &event.data)
                            .await?;
                    }
                    Some("model.changed")
                        if event.origin == wrapt_threads_api::EventOrigin::Console =>
                    {
                        self.model_chosen(service, tx, cx, row, &event.data).await?;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The agent refused *Approve for me* (TC4): the thread shows the mode the driver
    /// says is in force. The report is the guest's, so it can only take a thread off `auto`, to
    /// `autonomous` or `ask`.
    async fn permission_refused(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        data: &Value,
    ) -> Result<(), Failure> {
        let Some(mode) = data
            .get("mode")
            .and_then(Value::as_str)
            .and_then(Autonomy::parse)
        else {
            return Ok(());
        };
        if row.autonomy != Autonomy::Auto
            || row.kind == ThreadKind::LoopRun
            || !matches!(mode, Autonomy::Autonomous | Autonomy::Ask)
        {
            return Ok(());
        }
        self.flush(service, tx).await?;
        let mut changes = std::collections::BTreeMap::new();
        crate::service::diff(
            &mut changes,
            "autonomy",
            &row.autonomy.as_str(),
            &mode.as_str(),
        )?;
        row.autonomy = mode;
        repo::save(tx, cx, row).await?;
        service.emit_updated(tx, row, changes).await
    }

    /// The agent refused a model, effort or fast mode change (TC4): the thread shows
    /// the settings the driver says are in force, when the catalog of the thread's place knows
    /// the model, listed or retired, and that model offers the effort and fast mode (OS5b-1 D6,
    /// review M2). No effort in the report is the model's default.
    async fn model_refused(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        data: &Value,
    ) -> Result<(), Failure> {
        if row.kind == ThreadKind::LoopRun {
            return Ok(());
        }
        let Some(model) = data.get("model").and_then(Value::as_str) else {
            return Ok(());
        };
        let place = crate::service::catalog::place_of_thread(
            tx,
            &service.deps,
            row.id,
            row.platform_project_id,
        )
        .await?;
        let catalog = crate::service::catalog::catalog_of(tx, place, row.agent).await?;
        let Some(spec) = catalog.known(model) else {
            return Ok(());
        };
        let effort = match data.get("effort") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str().and_then(Effort::parse) {
                Some(effort) if spec.efforts.contains(&effort) => Some(effort),
                _ => return Ok(()),
            },
        };
        let fast = data.get("fast").and_then(Value::as_bool).unwrap_or(false);
        if fast && !spec.fast {
            return Ok(());
        }
        let mut changes = std::collections::BTreeMap::new();
        crate::service::diff(&mut changes, "model", &row.model.as_str(), &model)?;
        crate::service::diff(
            &mut changes,
            "effort",
            &row.effort.map(Effort::as_str),
            &effort.map(Effort::as_str),
        )?;
        crate::service::diff(&mut changes, "fast", &row.fast, &fast)?;
        if changes.is_empty() {
            return Ok(());
        }
        self.flush(service, tx).await?;
        model.clone_into(&mut row.model);
        row.effort = effort;
        row.fast = fast;
        repo::save(tx, cx, row).await?;
        service.emit_updated(tx, row, changes).await
    }

    /// A person chose another model or effort in OpenCode's terminal (OS5c-2 D5): the thread shows
    /// it. The driver lets through only a model OpenCode lists for the thread's vendor, so this
    /// takes what the driver takes and asks no catalog: a local model installed a minute ago is in
    /// none yet. The report is the guest's, so the vendor is checked here too, because the account
    /// and the data-class rules hang on it. No effort is the model's own.
    async fn model_chosen(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        data: &Value,
    ) -> Result<(), Failure> {
        let Some(model) = data.get("model").and_then(Value::as_str) else {
            return Ok(());
        };
        if row.kind == ThreadKind::LoopRun
            || row.agent != wrapt_threads_api::ThreadAgent::Opencode
            || !crate::service::create::opencode_model_of(&row.model, model)
        {
            return Ok(());
        }
        let effort = match data.get("effort") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str().and_then(Effort::parse) {
                Some(effort) => Some(effort),
                None => return Ok(()),
            },
        };
        let mut changes = std::collections::BTreeMap::new();
        crate::service::diff(&mut changes, "model", &row.model.as_str(), &model)?;
        crate::service::diff(
            &mut changes,
            "effort",
            &row.effort.map(Effort::as_str),
            &effort.map(Effort::as_str),
        )?;
        if changes.is_empty() {
            return Ok(());
        }
        self.flush(service, tx).await?;
        model.clone_into(&mut row.model);
        row.effort = effort;
        repo::save(tx, cx, row).await?;
        service.emit_updated(tx, row, changes).await
    }

    /// Writes the batch's subagent starts and finishes in one statement: the starts (merged with
    /// a finish of the same batch) are inserted, the rows of earlier batches that finished are
    /// updated. Nothing runs for a batch without either.
    async fn project_subagents(&mut self, tx: &mut Tx, row: &ThreadRow) -> Result<(), Failure> {
        if self.starts.is_empty() && self.finishes.is_empty() {
            return Ok(());
        }
        let starts = std::mem::take(&mut self.starts);
        let finishes = std::mem::take(&mut self.finishes);
        let ids: Vec<&str> = starts.iter().map(|s| s.id.as_str()).collect();
        let kinds: Vec<&str> = starts.iter().map(|s| s.kind.as_str()).collect();
        let titles: Vec<&str> = starts.iter().map(|s| s.title.as_str()).collect();
        let ats: Vec<wrapt_core::Timestamp> = starts.iter().map(|s| s.at).collect();
        let seqs: Vec<i64> = starts.iter().map(|s| s.seq).collect();
        let f_ids: Vec<&str> = finishes.iter().map(|f| f.id.as_str()).collect();
        let f_status: Vec<&str> = finishes.iter().map(|f| f.status.as_str()).collect();
        let f_ats: Vec<wrapt_core::Timestamp> = finishes.iter().map(|f| f.at).collect();
        let f_seqs: Vec<i64> = finishes.iter().map(|f| f.seq).collect();
        sqlx::query(
            "WITH fin AS (
                 SELECT DISTINCT ON (f.id) f.id, f.status, f.at, f.seq
                 FROM unnest($6::text[], $7::text[], $8::timestamptz[], $9::int8[])
                      AS f(id, status, at, seq)
                 ORDER BY f.id, f.seq DESC
             ), ins AS (
                 INSERT INTO threads.subagent
                     (thread_id, tool_use_id, kind, title, status, started_at, finished_at,
                      started_seq, finished_seq)
                 SELECT $1, u.id, u.kind, u.title, COALESCE(fin.status, 'running'), u.at,
                        fin.at, u.seq, fin.seq
                 FROM unnest($2::text[], $3::text[], $4::text[], $5::timestamptz[], $10::int8[])
                      AS u(id, kind, title, at, seq)
                 LEFT JOIN fin ON fin.id = u.id AND fin.seq > u.seq
                 ON CONFLICT (thread_id, tool_use_id) DO NOTHING
                 RETURNING 1
             )
             UPDATE threads.subagent t
             SET status = fin.status, finished_at = fin.at, finished_seq = fin.seq
             FROM fin
             WHERE t.thread_id = $1 AND t.tool_use_id = fin.id AND t.status = 'running'
               AND t.started_seq < fin.seq",
        )
        .bind(row.id)
        .bind(&ids)
        .bind(&kinds)
        .bind(&titles)
        .bind(&ats)
        .bind(&f_ids)
        .bind(&f_status)
        .bind(&f_ats)
        .bind(&f_seqs)
        .bind(&seqs)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// A turn that did not end `done` stops the subagents still running that started before its
    /// end, and announces each.
    async fn sweep_subagents(
        &mut self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<(), Failure> {
        let Some(bound) = self.sweep.take() else {
            return Ok(());
        };
        // The turn's end closes their span: `?subagent=` serves it as the event that stopped
        // them, and nothing after it.
        let stopped: Vec<String> = sqlx::query_scalar(
            "UPDATE threads.subagent SET status = 'stopped', finished_at = $2, finished_seq = $3
             WHERE thread_id = $1 AND status = 'running' AND started_seq < $3
             RETURNING tool_use_id",
        )
        .bind(row.id)
        .bind(cx.now())
        .bind(bound)
        .fetch_all(&mut **tx)
        .await?;
        let seq = u64::try_from(bound).map_err(unavailable)?;
        if !stopped.is_empty() {
            self.version_subagents(row)?;
        }
        let mut stopped = stopped;
        stopped.sort();
        for id in stopped {
            self.posted.push(draft_for(
                row,
                "threads.subagent.finished",
                &SubagentFinishedV1 {
                    tool_use_id: id,
                    status: SubagentEnd::Stopped,
                    seq,
                },
            )?);
        }
        Ok(())
    }

    /// The end of the batch: the queued domain events, then the git report (its
    /// `threads.thread.updated` follows the batch's `threads.message.posted` events), then the
    /// usage rows added in one upsert that sums them per model in SQL.
    async fn finish(
        &mut self,
        service: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<(), Failure> {
        self.project_subagents(tx, row).await?;
        self.sweep_subagents(tx, cx, row).await?;
        self.flush(service, tx).await?;
        self.apply_git(service, tx, cx, row).await?;
        self.apply_context(tx, row).await?;
        if self.usage.is_empty() {
            return Ok(());
        }
        let n = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
        let usage = std::mem::take(&mut self.usage);
        let models: Vec<String> = usage
            .iter()
            .map(|u| u.model.chars().take(100).collect())
            .collect();
        let column = |f: fn(&UsageData) -> u64| usage.iter().map(|u| n(f(u))).collect::<Vec<i64>>();
        sqlx::query(
            "INSERT INTO threads.thread_usage (thread_id, model, input, cache_read, cache_write, output, updated_at)
             SELECT $1, u.model, sum(u.input)::bigint, sum(u.cache_read)::bigint,
                    sum(u.cache_write)::bigint, sum(u.output)::bigint, $7
             FROM unnest($2::text[], $3::int8[], $4::int8[], $5::int8[], $6::int8[])
                  AS u(model, input, cache_read, cache_write, output)
             GROUP BY u.model
             ON CONFLICT (thread_id, model) DO UPDATE SET
                input = threads.thread_usage.input + EXCLUDED.input,
                cache_read = threads.thread_usage.cache_read + EXCLUDED.cache_read,
                cache_write = threads.thread_usage.cache_write + EXCLUDED.cache_write,
                output = threads.thread_usage.output + EXCLUDED.output,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(row.id)
        .bind(&models)
        .bind(column(|u| u.input))
        .bind(column(|u| u.cache_read))
        .bind(column(|u| u.cache_write))
        .bind(column(|u| u.output))
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

/// An agent session id threadd accepts in a binding: 1 to 256 ASCII letters, digits, `-` or `_`.
fn valid_session_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::Timestamp;
    use wrapt_threads_api::EventOrigin;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn event(n: u128, kind: EventKind, origin: EventOrigin, turn: bool, data: Value) -> NewEvent {
        NewEvent {
            parent: None,
            event_id: id(n),
            at: Timestamp::from_microsecond(0).expect("epoch"),
            turn: turn.then(|| "t1".to_owned()),
            origin,
            kind,
            data,
        }
    }

    fn plain(n: u128) -> NewEvent {
        event(
            n,
            EventKind::Reasoning,
            EventOrigin::Console,
            false,
            json!({}),
        )
    }

    fn echo(n: u128, text: &str) -> NewEvent {
        event(
            n,
            EventKind::MessageUser,
            EventOrigin::Chat,
            true,
            json!({"text": text}),
        )
    }

    fn requested(n: u128, approval: u128) -> NewEvent {
        event(
            n,
            EventKind::ApprovalRequested,
            EventOrigin::Console,
            false,
            json!({"approval_id": id(approval), "kind": "tool", "details": {}}),
        )
    }

    fn resolved(n: u128, approval: u128) -> NewEvent {
        event(
            n,
            EventKind::ApprovalResolved,
            EventOrigin::Console,
            false,
            json!({"approval_id": id(approval), "decision": "allow_once"}),
        )
    }

    #[test]
    fn a_delta_keeps_only_a_parent_of_1_to_200_characters() {
        // The guest is untrusted on the delta channel too.
        let parent = |p: &str| {
            let mut e = event(
                1,
                EventKind::MessageAgentDelta,
                EventOrigin::Chat,
                true,
                json!({"msg_id": "m", "text": "x"}),
            );
            e.parent = Some(p.to_owned());
            delta_json("TH-1", &e).get("parent").cloned()
        };
        assert_eq!(parent("toolu_a"), Some(json!("toolu_a")));
        assert_eq!(parent(""), None);
        assert_eq!(parent(&"p".repeat(201)), None);
        assert_eq!(parent(&"p".repeat(200)), Some(json!("p".repeat(200))));
    }

    #[test]
    fn deltas_get_no_seq_and_are_not_looked_up() {
        let delta = event(
            1,
            EventKind::MessageAgentDelta,
            EventOrigin::Console,
            false,
            json!({}),
        );
        let mut found = Found::default();
        // Even a receipt for its id does not matter: a delta is never deduplicated.
        found.seen.insert(id(1), 9);
        assert_eq!(decide(&[delta], &found), Ok(vec![Fate::Delta]));
    }

    #[test]
    fn a_seen_event_keeps_its_seq_and_the_rest_are_numbered_in_order() {
        let mut found = Found::default();
        found.seen.insert(id(2), 7);
        let fates = decide(&[plain(1), plain(2), plain(3)], &found);
        assert_eq!(
            fates,
            Ok(vec![Fate::Store(0), Fate::Seen(7), Fate::Store(1)])
        );
    }

    #[test]
    fn a_repeat_inside_the_batch_gets_the_first_one_s_number() {
        let fates = decide(&[plain(1), plain(2), plain(1)], &Found::default());
        assert_eq!(
            fates,
            Ok(vec![Fate::Store(0), Fate::Store(1), Fate::Again(0)])
        );
    }

    #[test]
    fn a_repeat_of_a_dropped_event_is_decided_on_its_own() {
        let mut found = Found::default();
        found.echoes.insert("hi".to_owned());
        // The first is an echo (dropped, no receipt written): the same id again is decided on
        // its own, so a second occurrence with another text is stored.
        let again = echo(1, "other");
        let fates = decide(&[echo(1, "hi"), again], &found);
        assert_eq!(fates, Ok(vec![Fate::Dropped, Fate::Store(0)]));
    }

    #[test]
    fn an_echo_of_a_chat_message_is_dropped_but_a_console_prompt_is_not() {
        let mut found = Found::default();
        found.echoes.insert("hi".to_owned());
        let console = event(
            2,
            EventKind::MessageUser,
            EventOrigin::Console,
            true,
            json!({"text": "hi"}),
        );
        let with_by = event(
            3,
            EventKind::MessageUser,
            EventOrigin::Chat,
            true,
            json!({"text": "hi", "by": id(9)}),
        );
        let no_turn = event(
            4,
            EventKind::MessageUser,
            EventOrigin::Chat,
            false,
            json!({"text": "hi"}),
        );
        let fates = decide(&[echo(1, "hi"), console, with_by, no_turn], &found);
        assert_eq!(
            fates,
            Ok(vec![
                Fate::Dropped,
                Fate::Store(0),
                Fate::Store(1),
                Fate::Store(2)
            ])
        );
    }

    #[test]
    fn a_resolution_of_a_known_question_is_dropped_and_of_a_tool_is_stored() {
        let mut found = Found::default();
        found.questions.insert(id(100));
        let fates = decide(&[resolved(1, 100), resolved(2, 101)], &found);
        assert_eq!(fates, Ok(vec![Fate::Dropped, Fate::Store(0)]));
    }

    #[test]
    fn an_echo_candidate_with_a_nul_needs_the_single_check_only_when_reached() {
        let nul = "a\0b";
        // Reached: asks for the single check, then decides with its answer.
        let events = [plain(1), echo(2, nul)];
        let mut found = Found::default();
        assert_eq!(decide(&events, &found), Err(1));
        found.singles.insert(1, false);
        assert_eq!(
            decide(&events, &found),
            Ok(vec![Fate::Store(0), Fate::Store(1)])
        );
        found.singles.insert(1, true);
        assert_eq!(
            decide(&events, &found),
            Ok(vec![Fate::Store(0), Fate::Dropped])
        );
        // A repeat of an id stored earlier, or seen, never reaches the check.
        let repeat = [echo(1, "x"), echo(1, nul)];
        assert_eq!(
            decide(&repeat, &Found::default()),
            Ok(vec![Fate::Store(0), Fate::Again(0)])
        );
        let mut seen = Found::default();
        seen.seen.insert(id(2), 4);
        assert_eq!(decide(&[echo(2, nul)], &seen), Ok(vec![Fate::Seen(4)]));
    }

    #[test]
    fn a_batch_without_approvals_is_one_segment() {
        assert_eq!(segments(&[plain(1), plain(2), plain(3)]), vec![0..3]);
        assert!(segments(&[]).is_empty());
    }

    #[test]
    fn a_resolution_after_its_request_starts_a_segment() {
        let events = [
            plain(1),
            requested(2, 50),
            plain(3),
            resolved(4, 50),
            plain(5),
        ];
        assert_eq!(segments(&events), vec![0..3, 3..5]);
    }

    #[test]
    fn a_resolution_before_its_request_does_not_cut() {
        let events = [resolved(1, 50), requested(2, 50)];
        assert_eq!(segments(&events), vec![0..2]);
    }

    #[test]
    fn two_request_and_resolution_pairs_make_three_segments() {
        let events = [
            requested(1, 50),
            resolved(2, 50),
            requested(3, 60),
            resolved(4, 60),
        ];
        assert_eq!(segments(&events), vec![0..1, 1..3, 3..4]);
    }

    #[test]
    fn a_resolution_of_another_request_does_not_cut() {
        let events = [requested(1, 50), resolved(2, 51)];
        assert_eq!(segments(&events), vec![0..2]);
    }
}
