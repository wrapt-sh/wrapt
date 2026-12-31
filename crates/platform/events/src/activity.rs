//! Activity (ADR-0006, plan D10): what a describer returns for an event, the stored entry, the
//! hook that tells realtime about new entries, and the platform consumer `activity` that writes
//! and coalesces entries.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_db::Tx;

use crate::SCHEMA;
use crate::consumer::{ConsumerSpec, EventFilter, EventHandler, HandlerCtx, HandlerError};
use crate::envelope::{AclSnapshot, ActivityEntryId, Event, EventId, Visibility};
use crate::error::EventsError;

/// The platform consumer that writes the activity feed.
pub(crate) const CONSUMER: &str = "activity";

/// The platform event on which an entity's entries are deleted (ADR-0006 "Activity": deleted when
/// the entity is hard-deleted). It is emitted by the graph's `purge`; the events crate owns
/// `events.activity`, so the deletion lives here.
const ENTITY_PURGED: &str = "graph.entity.purged";

/// One timeline entry a describer wants written for an event.
///
/// Activity is the permanent change history (the event log expires): `data` keeps every
/// `from`/`to` pair of a field change.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityDraft {
    /// The kind, such as `field_changed` or `linked`.
    pub kind: String,
    /// Structured detail for rich rendering.
    pub data: Value,
    /// A one-line text for the CLI, MCP and unknown kinds.
    pub summary: String,
    /// Other entities the entry belongs on (ids, resolved by the describer from the payload).
    pub related_ids: Vec<Uuid>,
    /// Whether the entry appears in company-wide "notable" feeds.
    pub notable: bool,
    /// Entries with the same key, subject and actor within five minutes may merge.
    pub coalesce_key: Option<String>,
}

impl ActivityDraft {
    /// A draft with no related ids, not notable and not coalescing.
    #[must_use]
    pub fn new(kind: impl Into<String>, summary: impl Into<String>, data: Value) -> Self {
        Self {
            kind: kind.into(),
            data,
            summary: summary.into(),
            related_ids: Vec::new(),
            notable: false,
            coalesce_key: None,
        }
    }

    /// Adds the ids of other entities the entry belongs on.
    #[must_use]
    pub fn related(mut self, ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.related_ids.extend(ids);
        self
    }

    /// Marks the entry notable.
    #[must_use]
    pub const fn notable(mut self) -> Self {
        self.notable = true;
        self
    }

    /// Lets the entry merge with earlier ones that carry the same key.
    #[must_use]
    pub fn coalesce_key(mut self, key: impl Into<String>) -> Self {
        self.coalesce_key = Some(key.into());
        self
    }
}

/// A row of `events.activity`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityEntry {
    /// The entry id.
    pub id: ActivityEntryId,
    /// The (newest) event behind the entry.
    pub event_id: EventId,
    /// When the (newest) event happened.
    pub occurred_at: Timestamp,
    /// The entity the entry is about.
    pub subject_id: Uuid,
    /// Its reference.
    pub subject_ref: String,
    /// Other entities the entry belongs on.
    pub related_ids: Vec<Uuid>,
    /// Who acted.
    pub actor: Actor,
    /// The accountable user.
    pub actor_user_id: UserId,
    /// The kind.
    pub kind: String,
    /// Structured detail.
    pub data: Value,
    /// The one-line text.
    pub summary: String,
    /// Whether the entry is notable.
    pub notable: bool,
    /// The coalescing key.
    pub coalesce_key: Option<String>,
    /// The event's visibility.
    pub visibility: Visibility,
    /// The event's ACL principals.
    pub acl_principals: Vec<Uuid>,
    /// The event's data class (the primary one).
    pub data_class: Option<String>,
    /// Every class the entry was written under (wire names, canonical order); empty for an entry
    /// with no class. Readers take the union with `data_class`.
    pub data_classes: Vec<String>,
}

/// Turns the events of one module into timeline entries.
///
/// A describer sees only the envelope. It returns no draft for events that need no entry.
pub trait ActivityDescriber: Send + Sync {
    /// The entries for `event` (usually one).
    fn describe(&self, event: &Event) -> Vec<ActivityDraft>;

    /// Merges `next` into `previous`, which has the same coalescing key, subject, actor and ACL
    /// and is less than five minutes older. `None` (the default) keeps both entries, so no field
    /// diff is ever lost. A merge must keep every `from`/`to` pair.
    fn coalesce(&self, previous: &ActivityEntry, next: &ActivityDraft) -> Option<ActivityDraft> {
        let _ = (previous, next);
        None
    }
}

/// Whether a committed entry is new or an existing one another event was merged into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// The entry was inserted.
    Created,
    /// The event was coalesced into an existing entry.
    Updated,
}

/// What the notifier learns about one committed entry (KR8 plan D15).
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityNotice {
    /// The entry id.
    pub id: ActivityEntryId,
    /// The entry's subject reference.
    pub subject_ref: String,
    /// Inserted or merged into.
    pub kind: NoticeKind,
    /// Whether the entry is notable.
    pub notable: bool,
    /// The entry's own visibility snapshot (the producing event's ACL).
    pub acl: AclSnapshot,
    /// The entity id of the subject (`event.subject.id`), which realtime matches against an
    /// agent grant's resource limit (ADR-0012).
    pub subject_id: Uuid,
    /// The entry's other entities (a link's other endpoint, a merge's winner), which a live
    /// notice is judged against as well as the subject.
    pub related_ids: Vec<Uuid>,
}

/// Told after the activity consumer commits entries, so timelines update live (ADR-0005).
pub trait ActivityNotifier: Send + Sync {
    /// New or changed entries were committed.
    fn activity_written(&self, ids: &[ActivityEntryId]);

    /// New or changed entries were committed, with what a live notice needs. The consumer
    /// calls this one; the default forwards the ids to [`activity_written`](Self::activity_written)
    /// so a notifier that only implements that keeps working.
    fn entries_written(&self, notices: &[ActivityNotice]) {
        let ids: Vec<ActivityEntryId> = notices.iter().map(|n| n.id).collect();
        self.activity_written(&ids);
    }
}

/// The default notifier: does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopActivityNotifier;

impl ActivityNotifier for NoopActivityNotifier {
    fn activity_written(&self, _ids: &[ActivityEntryId]) {}
}

fn visibility_from(text: &str) -> Result<Visibility, EventsError> {
    match text {
        "org" => Ok(Visibility::Org),
        "restricted" => Ok(Visibility::Restricted),
        _ => Err(EventsError::Decode {
            feed_seq: 0,
            what: "activity.visibility",
        }),
    }
}

/// Calls the owning module's describer and writes (or merges) the entries. The server's `activity`
/// consumer runs it for all of its modules, a plugin's own one ([`history_consumer`]) for its own.
pub(crate) struct ActivityConsumer;

/// The consumer that writes the history lines of the events of `modules`, for a plugin that runs as
/// its own program. `name` starts with the plugin's module: `tasks.activity`.
#[must_use]
pub fn history_consumer(name: &'static str, modules: Vec<&'static str>) -> ConsumerSpec {
    ConsumerSpec::new(
        name,
        EventFilter::Modules(modules),
        Arc::new(ActivityConsumer),
    )
}

impl EventHandler for ActivityConsumer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let registry = &cx.events().registry;
            // The event of a plugin that is a program of its own: the plugin writes its line.
            if !registry.has_module_of(&event.event_type) {
                return Ok(());
            }
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            let Some(entry) = registry.types.get(event.event_type.as_str()) else {
                return Err(HandlerError::unsupported(
                    "the event type is not registered",
                ));
            };
            if event.event_type == ENTITY_PURGED {
                delete_entries_of(cx, event.subject.id)
                    .await
                    .map_err(|e| HandlerError::from_events_error(&e))?;
                return Ok(());
            }
            if !entry.spec.activity {
                return Ok(());
            }
            let Some(describer) = registry
                .modules
                .iter()
                .find(|m| m.module == entry.module)
                .and_then(|m| m.describer.as_ref())
            else {
                tracing::warn!(
                    event_type = %event.event_type,
                    "an activity type has no describer; no entry written"
                );
                return Ok(());
            };
            let drafts = describer.describe(event);
            if drafts.is_empty() {
                return Ok(());
            }
            let notices = write(cx, event, describer.as_ref(), drafts)
                .await
                .map_err(|e| HandlerError::from_events_error(&e))?;
            if !notices.is_empty() {
                registry.notifier.entries_written(&notices);
            }
            Ok(())
        })
    }
}

/// The purge delete: entries about the entity and entries that list it as related. The
/// containment form lets the GIN index on `related_ids` serve the second branch.
#[doc(hidden)]
pub const ENTRIES_OF_ENTITY_DELETE_SQL: &str =
    "DELETE FROM events.activity WHERE subject_id = $1 OR related_ids @> ARRAY[$1]::uuid[]";

/// Marks a record as gone for good, in a transaction of its own. The lock waits for the lines that
/// are being written about it; after the commit no line that names it is written. `activity_add`
/// takes the same lock shared (`wrapt_foundation_v1._history_key`).
#[doc(hidden)]
pub const CLOSE_HISTORY_SQL: [&str; 2] = [
    "SELECT pg_advisory_xact_lock(hashtextextended('wrapt.history:' || $1::uuid, 0))",
    "INSERT INTO events.activity_purged (entity_id) VALUES ($1) ON CONFLICT DO NOTHING",
];

/// Deletes the entries of a purged entity: those it is the subject of and those that name it as
/// related, and records the purge so that later writes skip it. A redelivery deletes nothing more.
/// Two transactions: a writer may hold a line while it waits for the lock.
async fn delete_entries_of(cx: &HandlerCtx, entity: Uuid) -> Result<(), EventsError> {
    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
    for statement in CLOSE_HISTORY_SQL {
        sqlx::query(statement)
            .bind(entity)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
    sqlx::query(ENTRIES_OF_ENTITY_DELETE_SQL)
        .bind(entity)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Writes the drafts in one transaction; returns the notices for the entries written or changed
/// (none for a redelivery). The notifier is called by the caller, after the commit.
async fn write(
    cx: &HandlerCtx,
    event: &Event,
    describer: &dyn ActivityDescriber,
    drafts: Vec<ActivityDraft>,
) -> Result<Vec<ActivityNotice>, EventsError> {
    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
    let mut lines = Vec::with_capacity(drafts.len());
    let mut said = Vec::with_capacity(drafts.len());
    for draft in drafts {
        let into = match draft.coalesce_key.as_deref() {
            Some(key) => last_entry(&mut tx, event, key)
                .await?
                .and_then(|last| describer.coalesce(&last, &draft).map(|m| (last.id, m))),
            None => None,
        };
        let (into, draft) = match into {
            // Its key and kind stay; the merged draft says the rest.
            Some((id, merged)) => (
                Some(id),
                ActivityDraft {
                    coalesce_key: draft.coalesce_key,
                    ..merged
                },
            ),
            None => (None, draft),
        };
        lines.push(line(&draft, into));
        said.push(draft);
    }
    let rows: Vec<(i32, Uuid, bool)> =
        sqlx::query_as("SELECT line, id, created FROM wrapt_api_v1.activity_add($1, $2)")
            .bind(event.id.as_uuid())
            .bind(Value::Array(lines))
            .fetch_all(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .filter_map(|(line, id, created)| {
            let draft = said.get(usize::try_from(line).ok()?)?;
            Some(ActivityNotice {
                id: ActivityEntryId::from_uuid(id),
                subject_ref: event.subject.reference.to_string(),
                kind: if created {
                    NoticeKind::Created
                } else {
                    NoticeKind::Updated
                },
                notable: draft.notable,
                acl: event.acl.clone(),
                subject_id: event.subject.id,
                related_ids: draft.related_ids.clone(),
            })
        })
        .collect())
}

/// A line as `activity_add` takes it.
fn line(draft: &ActivityDraft, into: Option<ActivityEntryId>) -> Value {
    json!({
        "kind": draft.kind,
        "summary": draft.summary,
        "data": draft.data,
        "related_ids": draft.related_ids,
        "notable": draft.notable,
        "coalesce_key": draft.coalesce_key,
        "into": into.map(|id| id.as_uuid()),
    })
}

/// The newest entry with the draft's key and the event's subject within the window, if it has
/// the same full actor and ACL. It stays locked until `tx` ends.
async fn last_entry(
    tx: &mut Tx,
    event: &Event,
    key: &str,
) -> Result<Option<ActivityEntry>, EventsError> {
    let row = sqlx::query("SELECT * FROM wrapt_api_v1.activity_last($1, $2)")
        .bind(event.id.as_uuid())
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(ActivityEntry {
        id: ActivityEntryId::from_uuid(row.try_get("id")?),
        event_id: EventId::from_uuid(row.try_get("event_id")?),
        occurred_at: row.try_get("occurred_at")?,
        subject_id: row.try_get("subject_id")?,
        subject_ref: row.try_get("subject_ref")?,
        related_ids: row.try_get("related_ids")?,
        actor: serde_json::from_value(row.try_get("actor")?).map_err(|_| EventsError::Decode {
            feed_seq: event.feed_seq,
            what: "activity.actor",
        })?,
        actor_user_id: UserId::from_uuid(row.try_get("actor_user_id")?),
        kind: row.try_get("kind")?,
        data: row.try_get("data")?,
        summary: row.try_get("summary")?,
        notable: row.try_get("notable")?,
        coalesce_key: row.try_get("coalesce_key")?,
        visibility: visibility_from(row.try_get("visibility")?)?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        data_classes: row.try_get("data_classes")?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Plain;
    impl ActivityDescriber for Plain {
        fn describe(&self, _event: &Event) -> Vec<ActivityDraft> {
            Vec::new()
        }
    }

    #[test]
    fn the_draft_builder_sets_each_field() {
        let id = Uuid::from_u128(7);
        let d = ActivityDraft::new("linked", "linked a thing", json!({"kind": "relates"}))
            .related([id])
            .notable()
            .coalesce_key("links:a:relates");
        assert_eq!(d.kind, "linked");
        assert_eq!(d.related_ids, [id]);
        assert!(d.notable);
        assert_eq!(d.coalesce_key.as_deref(), Some("links:a:relates"));
    }

    #[test]
    fn the_default_coalesce_keeps_both_entries() {
        let draft = ActivityDraft::new("k", "s", json!({}));
        let previous = ActivityEntry {
            id: ActivityEntryId::new(),
            event_id: EventId::new(),
            occurred_at: "2026-10-20T13:06:11Z"
                .parse()
                .unwrap_or_else(|_| unreachable!()),
            subject_id: Uuid::nil(),
            subject_ref: "WG-1".into(),
            related_ids: vec![],
            actor: Actor::User {
                user_id: UserId::new(),
            },
            actor_user_id: UserId::new(),
            kind: "k".into(),
            data: json!({}),
            summary: "s".into(),
            notable: false,
            coalesce_key: None,
            visibility: Visibility::Org,
            acl_principals: vec![],
            data_class: None,
            data_classes: vec![],
        };
        assert!(Plain.coalesce(&previous, &draft).is_none());
    }

    #[test]
    fn the_default_entries_written_forwards_the_ids() {
        #[derive(Default)]
        struct Ids(std::sync::Mutex<Vec<ActivityEntryId>>);
        impl ActivityNotifier for Ids {
            fn activity_written(&self, ids: &[ActivityEntryId]) {
                self.0.lock().unwrap().extend_from_slice(ids);
            }
        }
        let a = ActivityEntryId::new();
        let b = ActivityEntryId::new();
        let notice = |id| ActivityNotice {
            id,
            subject_ref: "WG-1".into(),
            kind: NoticeKind::Created,
            notable: false,
            acl: AclSnapshot::org(),
            subject_id: Uuid::nil(),
            related_ids: Vec::new(),
        };
        let ids = Ids::default();
        ids.entries_written(&[notice(a), notice(b)]);
        assert_eq!(*ids.0.lock().unwrap(), [a, b]);
    }

    #[test]
    fn the_noop_notifier_accepts_ids() {
        NoopActivityNotifier.activity_written(&[ActivityEntryId::new()]);
    }
}
