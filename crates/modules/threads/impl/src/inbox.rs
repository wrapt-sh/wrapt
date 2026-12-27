//! C14 Inbox types and pure describers for Threads (plan D18). A describer reads the event only:
//! recipients come from the payload (the owner from the `owner_id` facet, the people who can
//! approve and the administrators by name) and the shell drops the ones who cannot read the
//! subject. A title carries the thread key and title only when the thread holds no restricted
//! data class (the emitter leaves the title out of the payload then); otherwise it is neutral.
//! No title or body ever quotes message text, failure detail or an approval's tool input.
//!
//! | Type | Recipients | Event | Ends on |
//! |---|---|---|---|
//! | `threads.waiting_for_reply` | owner | `threads.thread.waiting_for_reply` | a message, a status change |
//! | `threads.approval_requested` | owner and collaborators | `threads.approval.requested` | `threads.approval.resolved` |
//! | `threads.failed` | owner | `threads.thread.failed` | resume, finish, a status change (retry) |
//! | `threads.handover_requested` | the new owner | `threads.thread.handover_requested` | handed over, declined |
//! | `threads.ttl_warning` | owner | `threads.thread.ttl_warning` | resume, finish, a status change |
//! | `threads.bucket_unhealthy` | administrators | `threads.bucket.status_changed` to `unhealthy` | done by the admin |
//! | `threads.containment` | administrators | `threads.thread.contained` | done by the admin |
//! | `threads.release_unconfirmed` | administrators | `threads.thread.suspended` (`release_unconfirmed`) | done by the admin |
//!
//! The three administrator types carry no subject: a bucket is not a graph entity, and an
//! administrator who lacks a restricted class must still hear that its thread was contained.

use std::sync::Arc;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};
use wrapt_threads_api::{
    ApprovalRequestedV2, BucketStatus, BucketStatusChangedV1, PREFIX, ThreadContainedV1,
    ThreadFailedV1, ThreadHandoverRequestedV1, ThreadSuspendedV1, ThreadTtlWarningV1,
    ThreadWaitingForReplyV1,
};

use crate::repo::{self, Which};
use crate::sweeps::TTL_FINISH_DAYS;
use crate::{LateThreads, SCHEMA};

const WAITING_RESOLVE: &[&str] = &["threads.message.posted", "threads.thread.status_changed"];
const ENDED_RESOLVE: &[&str] = &[
    "threads.thread.resumed",
    "threads.thread.finished",
    "threads.thread.status_changed",
];
const MAX_LABEL_TITLE: usize = 100;

/// The Threads Inbox vocabulary, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    [
        (
            "threads.waiting_for_reply",
            InboxClass::ActionItem,
            Severity::Info,
            Lifecycle::Condition,
            WAITING_RESOLVE,
        ),
        (
            "threads.approval_requested",
            InboxClass::ActionItem,
            Severity::Warn,
            Lifecycle::Condition,
            &["threads.approval.resolved"][..],
        ),
        (
            "threads.failed",
            InboxClass::Alert,
            Severity::Bad,
            Lifecycle::Condition,
            ENDED_RESOLVE,
        ),
        (
            "threads.handover_requested",
            InboxClass::ActionItem,
            Severity::Info,
            Lifecycle::Condition,
            &[
                "threads.thread.handed_over",
                "threads.thread.handover_declined",
            ][..],
        ),
        (
            "threads.ttl_warning",
            InboxClass::Alert,
            Severity::Warn,
            Lifecycle::Condition,
            ENDED_RESOLVE,
        ),
        (
            "threads.bucket_unhealthy",
            InboxClass::Alert,
            Severity::Bad,
            Lifecycle::Event,
            &[][..],
        ),
        (
            "threads.containment",
            InboxClass::Alert,
            Severity::Bad,
            Lifecycle::Event,
            &[][..],
        ),
        (
            "threads.release_unconfirmed",
            InboxClass::Alert,
            Severity::Warn,
            Lifecycle::Event,
            &[][..],
        ),
    ]
    .into_iter()
    .map(
        |(id, class, severity, lifecycle, resolve_on)| InboxTypeSpec {
            id,
            class,
            severity,
            lifecycle,
            group_key: None,
            default_channels: if lifecycle == Lifecycle::Event {
                &[Channel::InApp, Channel::EmailImmediate]
            } else {
                &[Channel::InApp]
            },
            resolve_on,
            rate_limit_per_hour: 20,
            done_allowed: lifecycle == Lifecycle::Event,
        },
    )
    .collect()
}

/// One pure describer for each event that raises a Threads Inbox item.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    [
        "threads.thread.waiting_for_reply",
        "threads.approval.requested",
        "threads.thread.failed",
        "threads.thread.handover_requested",
        "threads.thread.ttl_warning",
        "threads.bucket.status_changed",
        "threads.thread.contained",
        "threads.thread.suspended",
    ]
    .into_iter()
    .map(|kind| (kind, Arc::new(Notice(kind)) as Arc<dyn InboxDescriber>))
    .collect()
}

struct Notice(&'static str);

impl InboxDescriber for Notice {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        if ev.event_type != self.0 {
            return Vec::new();
        }
        notice(ev).into_iter().collect()
    }
}

fn payload<T: DeserializeOwned>(ev: &EventView) -> Option<T> {
    serde_json::from_value(ev.payload.clone()).ok()
}

/// Whether the event's subject is a thread (`TH-n`).
fn about_a_thread(ev: &EventView) -> bool {
    ev.subject_ref
        .to_string()
        .strip_prefix(&format!("{PREFIX}-"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The owner every thread event names in its facets.
fn facet_owner(ev: &EventView) -> Option<Uuid> {
    ev.facets
        .as_ref()?
        .get("owner_id")?
        .as_str()
        .and_then(|s| s.parse().ok())
}

/// `TH-12 "Title"`, or `None` for a thread that holds a restricted class (no title in the event).
fn label(ev: &EventView, title: Option<&str>) -> Option<String> {
    let title = title.map(str::trim).filter(|t| !t.is_empty())?;
    let shown: String = if title.chars().count() > MAX_LABEL_TITLE {
        let cut: String = title.chars().take(MAX_LABEL_TITLE).collect();
        format!("{cut}…")
    } else {
        title.to_owned()
    };
    Some(format!("{} \"{shown}\"", ev.subject_ref))
}

/// `"{label} {rest}"`, or `"{neutral}"` when there is no label.
fn line(label: Option<String>, rest: &str, neutral: &str) -> String {
    match label {
        Some(label) => format!("{label} {rest}"),
        None => neutral.to_owned(),
    }
}

fn users(ids: impl IntoIterator<Item = Uuid>) -> Vec<UserId> {
    ids.into_iter().map(UserId::from_uuid).collect()
}

struct Draft {
    kind: &'static str,
    recipients: Vec<UserId>,
    with_subject: bool,
    title: String,
    body: String,
    due_at: Option<wrapt_core::Timestamp>,
    action: PrimaryAction,
    dedupe: String,
}

/// Whether the event is about a loop-run thread (its facet `kind`).
fn about_a_loop_run(ev: &EventView) -> bool {
    ev.facets
        .as_ref()
        .and_then(|f| f.get("kind"))
        .and_then(|k| k.as_str())
        == Some("loop_run")
}

fn notice(ev: &EventView) -> Option<InboxDraft> {
    let thread = ev.subject_id;
    // Loops raises `loops.run_failed` for a failed run; a loop-run thread adds no second
    // notification, no reply request and no TTL warning for every past run (AG6d D12).
    if about_a_loop_run(ev)
        && matches!(
            ev.event_type.as_str(),
            "threads.thread.waiting_for_reply"
                | "threads.thread.failed"
                | "threads.thread.ttl_warning"
        )
    {
        return None;
    }
    let d = match ev.event_type.as_str() {
        "threads.thread.waiting_for_reply" if about_a_thread(ev) => {
            let p: ThreadWaitingForReplyV1 = payload(ev)?;
            Draft {
                kind: "waiting_for_reply",
                recipients: users([p.owner_id]),
                with_subject: true,
                title: line(
                    label(ev, p.title.as_deref()),
                    "is waiting for your reply",
                    "A thread is waiting for your reply",
                ),
                body: String::new(),
                due_at: None,
                action: PrimaryAction::Reply,
                dedupe: format!("waiting_for_reply:{thread}"),
            }
        }
        "threads.approval.requested" if about_a_thread(ev) => {
            let p: ApprovalRequestedV2 = payload(ev)?;
            let recipients = if p.approvers.is_empty() {
                users(facet_owner(ev))
            } else {
                users(p.approvers.iter().copied())
            };
            Draft {
                kind: "approval_requested",
                recipients,
                with_subject: true,
                title: line(
                    label(ev, p.title.as_deref()),
                    "needs your approval",
                    "A thread needs your approval",
                ),
                body: String::new(),
                due_at: None,
                action: PrimaryAction::Review,
                dedupe: format!("approval_requested:{}", p.approval_id),
            }
        }
        "threads.thread.failed" if about_a_thread(ev) => {
            let p: ThreadFailedV1 = payload(ev)?;
            let class = p.failure_class.as_str().replace('_', " ");
            Draft {
                kind: "failed",
                recipients: users(facet_owner(ev)),
                with_subject: true,
                title: line(
                    label(ev, p.title.as_deref()),
                    &format!("failed ({class})"),
                    &format!("A thread failed ({class})"),
                ),
                body: String::new(),
                due_at: None,
                action: PrimaryAction::Open,
                dedupe: format!("failed:{thread}"),
            }
        }
        "threads.thread.handover_requested" if about_a_thread(ev) => {
            let p: ThreadHandoverRequestedV1 = payload(ev)?;
            Draft {
                kind: "handover_requested",
                recipients: users([p.to_user]),
                with_subject: true,
                title: match label(ev, p.title.as_deref()) {
                    Some(label) => format!("{label}: a handover is waiting for you"),
                    None => "A thread handover is waiting for you".to_owned(),
                },
                body: String::new(),
                due_at: None,
                action: PrimaryAction::Review,
                dedupe: format!("handover_requested:{}", p.handover_id),
            }
        }
        "threads.thread.ttl_warning" if about_a_thread(ev) => {
            let p: ThreadTtlWarningV1 = payload(ev)?;
            let left = u32::try_from(TTL_FINISH_DAYS)
                .unwrap_or(14)
                .saturating_sub(p.suspended_days);
            let when = match left {
                0 => "soon".to_owned(),
                1 => "in 1 day".to_owned(),
                n => format!("in {n} days"),
            };
            Draft {
                kind: "ttl_warning",
                recipients: users([p.owner_id]),
                with_subject: true,
                title: line(
                    label(ev, p.title.as_deref()),
                    &format!("will be finished {when}"),
                    &format!("A suspended thread will be finished {when}"),
                ),
                body: String::new(),
                due_at: Some(p.finishes_at),
                action: PrimaryAction::Open,
                dedupe: format!("ttl_warning:{thread}"),
            }
        }
        "threads.bucket.status_changed" => {
            let p: BucketStatusChangedV1 = payload(ev)?;
            if p.to != BucketStatus::Unhealthy {
                return None;
            }
            Draft {
                kind: "bucket_unhealthy",
                recipients: users(p.admins.iter().copied()),
                with_subject: false,
                title: format!("Seat {} is unhealthy", short(&p.label)),
                body: "The provider refused the seat's credential. It leases nothing until it is replaced or recovers.".to_owned(),
                due_at: None,
                action: PrimaryAction::Open,
                dedupe: format!("bucket_unhealthy:{}", p.bucket_id),
            }
        }
        "threads.thread.contained" if about_a_thread(ev) => {
            let p: ThreadContainedV1 = payload(ev)?;
            let trigger = p.trigger.as_str().replace('_', " ");
            Draft {
                kind: "containment",
                recipients: users(p.admins.iter().copied()),
                with_subject: false,
                title: line(
                    label(ev, Some(&p.title)),
                    &format!("was contained ({trigger})"),
                    &format!("A thread was contained ({trigger})"),
                ),
                body: p.detail.clone(),
                due_at: None,
                action: PrimaryAction::Open,
                dedupe: format!("containment:{thread}:{}", p.trigger.as_str()),
            }
        }
        "threads.thread.suspended" if about_a_thread(ev) => {
            let p: ThreadSuspendedV1 = payload(ev)?;
            if p.reason != "release_unconfirmed" {
                return None;
            }
            Draft {
                kind: "release_unconfirmed",
                recipients: users(p.admins.iter().copied()),
                with_subject: false,
                title: match label(ev, p.title.as_deref()) {
                    Some(label) => format!("{label}: the seat release is unconfirmed"),
                    None => "A thread's seat release is unconfirmed".to_owned(),
                },
                body: "The sandbox was suspended after ten minutes without confirmation that the seat credential was removed. The seat stays held until the machine is detached.".to_owned(),
                due_at: None,
                action: PrimaryAction::Open,
                dedupe: format!("release_unconfirmed:{thread}"),
            }
        }
        _ => return None,
    };
    if d.recipients.is_empty() {
        return None;
    }
    Some(InboxDraft {
        project_id: None,
        type_id: format!("threads.{}", d.kind),
        recipients: d.recipients,
        subject_ref: d.with_subject.then(|| ev.subject_ref.clone()),
        source_ref: None,
        title: d.title,
        body_md: d.body,
        due_at: d.due_at,
        group_vars: Default::default(),
        primary_action: d.action,
        dedupe_key: Some(d.dedupe),
        test: false,
    })
}

/// Resolves open Inbox items by type and dedupe key (the shell's `InboxService::resolve`).
/// Threads holds it behind this seam because the shell is composed after Threads; a bucket is not
/// a graph entity, so its alert cannot end by subject.
#[async_trait]
pub trait InboxResolver: Send + Sync {
    /// Resolves the open and snoozed items of `type_id` with exactly this dedupe key.
    ///
    /// # Errors
    /// [`wrapt_threads_api::ThreadsError::Unavailable`] when the Inbox cannot be reached.
    async fn resolve(
        &self,
        cx: &Ctx,
        type_id: &str,
        dedupe_key: &str,
    ) -> Result<(), wrapt_threads_api::ThreadsError>;
}

/// The late handle to the [`InboxResolver`]; the composition root binds it once.
#[derive(Clone, Default)]
pub struct InboxLink(std::sync::Arc<std::sync::OnceLock<Arc<dyn InboxResolver>>>);

impl InboxLink {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the resolver once. Returns whether this value was bound.
    pub fn bind(&self, resolver: Arc<dyn InboxResolver>) -> bool {
        self.0.set(resolver).is_ok()
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn InboxResolver>> {
        self.0.get()
    }
}

impl std::fmt::Debug for InboxLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxLink")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// A label typed by an administrator, cut to a readable length.
fn short(text: &str) -> String {
    let t = text.trim();
    if t.chars().count() > MAX_LABEL_TITLE {
        let cut: String = t.chars().take(MAX_LABEL_TITLE).collect();
        format!("{cut}…")
    } else {
        t.to_owned()
    }
}

const CONDITION_TYPES: &[&str] = &[
    "threads.waiting_for_reply",
    "threads.approval_requested",
    "threads.failed",
    "threads.handover_requested",
    "threads.ttl_warning",
];

/// The condition checks of the five condition types, run when a snooze ends: the item stays only
/// while its condition holds. The late cell is filled in every process role.
#[must_use]
pub fn condition_checks(late: LateThreads) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    let check: Arc<dyn ConditionCheck> = Arc::new(ThreadCondition { late });
    CONDITION_TYPES
        .iter()
        .map(|kind| (*kind, Arc::clone(&check)))
        .collect()
}

struct ThreadCondition {
    late: LateThreads,
}

#[async_trait]
impl ConditionCheck for ThreadCondition {
    #[tracing::instrument(skip_all)]
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        if !CONDITION_TYPES.contains(&item.type_id.as_str()) {
            return false;
        }
        // A failed read cannot prove that the condition ended.
        self.check(cx, item).await.unwrap_or(true)
    }
}

impl ThreadCondition {
    async fn check(&self, cx: &Ctx, item: &ConditionItem) -> Option<bool> {
        let deps = self.late.get()?;
        let reference = item.subject_ref.as_ref()?;
        let Some(which @ Which::Number(_)) = repo::parse_key(&reference.to_string()) else {
            return Some(false);
        };
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.ok()?;
        // The recipient's own content predicate: a thread they can no longer read is not theirs
        // to be reminded of.
        let row = match repo::read(&mut tx, cx.principal(), which, false).await {
            Ok(row) => row,
            Err(wrapt_threads_api::ThreadsError::NotFound) => return Some(false),
            Err(_) => return None,
        };
        let id_of = |prefix: &str| -> Option<Uuid> {
            item.dedupe_key
                .as_deref()?
                .strip_prefix(prefix)?
                .parse()
                .ok()
        };
        let holds = match item.type_id.as_str() {
            "threads.waiting_for_reply" => {
                row.status == wrapt_threads_api::ThreadStatus::Idle
                    && row.waiting_reason == Some(wrapt_threads_api::WaitingReason::Reply)
            }
            "threads.failed" => row.status == wrapt_threads_api::ThreadStatus::Failed,
            "threads.ttl_warning" => row.status == wrapt_threads_api::ThreadStatus::Suspended,
            "threads.approval_requested" => sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.approval
                 WHERE thread_id = $1 AND status = 'pending' AND ($2::uuid IS NULL OR id = $2))",
            )
            .bind(row.id)
            .bind(id_of("approval_requested:"))
            .fetch_one(&mut *tx)
            .await
            .ok()?,
            "threads.handover_requested" => sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.thread_handover
                 WHERE thread_id = $1 AND phase = 'requested' AND to_user = $3
                   AND ($2::uuid IS NULL OR id = $2))",
            )
            .bind(row.id)
            .bind(id_of("handover_requested:"))
            .bind(cx.principal().user_id.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .ok()?,
            _ => false,
        };
        tx.rollback().await.ok()?;
        Some(holds)
    }
}
