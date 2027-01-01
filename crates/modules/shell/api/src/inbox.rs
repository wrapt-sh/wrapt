//! The Inbox contract (C14): type specs, drafts, the event view describers read, condition
//! checks and the service other modules call (ADR-0090 "Inbox").

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version, id};

use crate::error::ShellError;
use crate::names::{Channel, InboxClass, Lifecycle, PrimaryAction, Severity};

id!(
    /// Id of an Inbox item (`shell.inbox_item`).
    pub InboxItemId
);

/// What a module registers for one Inbox type (ADR-0090: `<module>.<type>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxTypeSpec {
    /// The type id, `<module>.<type>` with a registered module.
    pub id: &'static str,
    /// The class.
    pub class: InboxClass,
    /// The default severity.
    pub severity: Severity,
    /// How items of the type end.
    pub lifecycle: Lifecycle,
    /// Open items with the same group key collapse in lists; a template of `group_vars`.
    pub group_key: Option<&'static str>,
    /// The channels used unless the recipient's preferences say otherwise.
    pub default_channels: &'static [Channel],
    /// Event types whose arrival resolves open condition items of this type about the same
    /// subject.
    pub resolve_on: &'static [&'static str],
    /// The most items of the type one recipient gets per hour (default 20).
    pub rate_limit_per_hour: u32,
    /// Whether the recipient may mark an item `done`.
    pub done_allowed: bool,
}

/// One notice a producer wants to put in people's Inboxes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxDraft {
    /// The workspace project the item belongs to (ADR-0112). `None`: the producing event's
    /// project when an event made the draft, otherwise no project (read as Default until the
    /// contract step).
    pub project_id: Option<Uuid>,
    /// The registered type.
    pub type_id: String,
    /// Who should see it; each is checked against the subject's ACL.
    pub recipients: Vec<UserId>,
    /// The entity it is about.
    pub subject_ref: Option<Ref>,
    /// What produced it (a run, a job, an event id).
    pub source_ref: Option<String>,
    /// The title, up to 300 characters.
    pub title: String,
    /// The Markdown body, up to 2 KB; it must not quote restricted content.
    pub body_md: String,
    /// When it is due.
    pub due_at: Option<Timestamp>,
    /// Values for the type's group key.
    pub group_vars: BTreeMap<String, String>,
    /// What the main button does.
    pub primary_action: PrimaryAction,
    /// An open item with the same `(recipient, type, dedupe_key)` is updated instead of
    /// duplicated.
    pub dedupe_key: Option<String>,
    /// A test run's draft: refused by the Inbox (test runs never reach it).
    pub test: bool,
}

/// An event as describers see it: the facts of `wrapt_events::Event` without its ACL
/// snapshot (an `-api` crate may not depend on the events crate, ADR-0002).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventView {
    /// The event type, e.g. `tasks.task.assigned`.
    pub event_type: String,
    /// The payload schema version.
    pub schema_version: i16,
    /// When it happened.
    pub occurred_at: Timestamp,
    /// Who did it.
    pub actor: Actor,
    /// The entity it is about.
    pub subject_ref: Ref,
    /// The entity's id.
    pub subject_id: Uuid,
    /// The entity's version after the change, if it has one.
    pub subject_version: Option<Version>,
    /// The payload, as the type's schema describes it.
    pub payload: serde_json::Value,
    /// The queryable facets, if any.
    pub facets: Option<serde_json::Map<String, serde_json::Value>>,
}

/// An open or snoozed condition item, as a [`ConditionCheck`] sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionItem {
    /// The item's type.
    pub type_id: String,
    /// The entity it is about.
    pub subject_ref: Option<Ref>,
    /// What produced it.
    pub source_ref: Option<String>,
    /// The item's dedupe key.
    pub dedupe_key: Option<String>,
}

/// Turns events into Inbox drafts. Pure and synchronous: it reads the event only.
#[wrapt_core::contract]
pub trait InboxDescriber: Send + Sync {
    /// The drafts `event` calls for; none when it calls for none.
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft>;
}

/// Tells whether a condition item is still true when its snooze ends.
#[wrapt_core::contract]
#[async_trait]
pub trait ConditionCheck: Send + Sync {
    /// `true` keeps the item (it reopens); `false` resolves it (`condition_cleared`). `cx` acts as
    /// the recipient.
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool;

    /// The same with a third answer: `None` when nobody can say now, because the module is another
    /// program that does not run at this moment. The item then stays snoozed.
    async fn holds(&self, cx: &Ctx, item: &ConditionItem) -> Option<bool> {
        Some(self.still_true(cx, item).await)
    }
}

/// What happened to one recipient's item in [`InboxService::raise`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaiseKind {
    /// A new item.
    Created,
    /// An open item with the same dedupe key was updated.
    Updated,
    /// The hourly limit was reached; the occurrence was folded into another item.
    Folded,
}

/// One recipient's result of [`InboxService::raise`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Raised {
    /// The recipient.
    pub recipient_id: UserId,
    /// The item that now carries the notice.
    pub item_id: InboxItemId,
    /// What happened.
    pub kind: RaiseKind,
}

/// The result of [`InboxService::raise`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaiseOutcome {
    /// One entry per recipient who got the notice.
    pub raised: Vec<Raised>,
    /// Recipients who were dropped: unknown or inactive users, or who cannot read the subject.
    pub dropped: Vec<UserId>,
}

/// The event that calls for something in the Inbox, for whoever has read it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboxEvent {
    /// Its id: the same event does everything once.
    pub id: Uuid,
    /// Its type.
    pub event_type: String,
    /// When it happened.
    pub occurred_at: Timestamp,
    /// Who did it.
    pub actor: Actor,
    /// What it is about.
    pub subject_ref: Ref,
}

/// What other modules and agents call to use the Inbox.
#[wrapt_core::contract(remote = "inbox")]
#[async_trait]
pub trait InboxService: Send + Sync {
    /// Puts `draft` in its recipients' Inboxes.
    ///
    /// # Errors
    /// [`ShellError::UnknownType`] for an unregistered type; [`ShellError::Invalid`] for a bad
    /// draft (a body over 2 KB, a test draft, no recipient).
    async fn raise(&self, cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError>;

    /// As [`raise`](Self::raise), once for each `occurrence`: whoever did not hear the answer can
    /// ask again, which changes nothing and answers the same.
    ///
    /// # Errors
    /// As [`raise`](Self::raise).
    async fn raise_once(
        &self,
        cx: &Ctx,
        occurrence: Uuid,
        draft: InboxDraft,
    ) -> Result<RaiseOutcome, ShellError> {
        let _ = (cx, occurrence, draft);
        Err(ShellError::Unavailable("inbox".to_owned()))
    }

    /// Resolves the open and snoozed items of `type_id` with exactly this dedupe key; returns
    /// how many.
    ///
    /// # Errors
    /// [`ShellError::UnknownType`] for an unregistered type.
    async fn resolve(&self, cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError>;

    /// What `event` does to Inboxes: puts `drafts` in them in the name of who caused it, and
    /// resolves the open condition items of the types `ends` about its subject. For a plugin that
    /// is a program of its own and reads its events itself; repeating it changes nothing. A
    /// recipient who has the item already is among the dropped ones.
    ///
    /// # Errors
    /// As [`raise`](Self::raise).
    async fn on_event(
        &self,
        cx: &Ctx,
        event: InboxEvent,
        drafts: Vec<InboxDraft>,
        ends: Vec<String>,
    ) -> Result<RaiseOutcome, ShellError> {
        let _ = (cx, event, drafts, ends);
        Err(ShellError::Unavailable("inbox".to_owned()))
    }
}
