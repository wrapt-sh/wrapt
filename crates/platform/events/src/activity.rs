//! Activity (ADR-0006, plan D10): what a describer returns for an event, the stored entry, the
//! hook that tells realtime about new entries, and the platform consumer `activity` that writes
//! and coalesces entries.

use futures_core::future::BoxFuture;
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_db::Tx;

use crate::SCHEMA;
use crate::consumer::{EventHandler, HandlerCtx, HandlerError};
use crate::dedupe::dedupe;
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

const fn visibility_str(v: Visibility) -> &'static str {
    match v {
        Visibility::Org => "org",
        Visibility::Restricted => "restricted",
    }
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

/// Whether a stored class set equals the event's, as sets (both are written in canonical order,
/// but the comparison does not depend on it).
fn same_class_names(stored: &[String], want: &[String]) -> bool {
    let mut a = stored.to_vec();
    let mut b = want.to_vec();
    a.sort_unstable();
    a.dedup();
    b.sort_unstable();
    b.dedup();
    a == b
}

fn sorted(ids: &[Uuid]) -> Vec<Uuid> {
    let mut v = ids.to_vec();
    v.sort_unstable();
    v.dedup();
    v
}

/// `activity`: calls the owning module's describer and writes (or merges) the entries.
pub(crate) struct ActivityConsumer;

impl EventHandler for ActivityConsumer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            let registry = &cx.events().registry;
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

/// Deletes the entries of a purged entity: those it is the subject of and those that name it as
/// related, and records the purge so that later writes skip it. A redelivery deletes nothing more.
async fn delete_entries_of(cx: &HandlerCtx, entity: Uuid) -> Result<(), EventsError> {
    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
    sqlx::query(
        "INSERT INTO events.activity_purged (entity_id) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(entity)
    .execute(&mut *tx)
    .await?;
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
    let actor = serde_json::to_value(&event.actor).map_err(|e| EventsError::Serialize {
        event_type: event.event_type.clone(),
        message: e.to_string(),
    })?;
    let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
    if !dedupe(&mut tx, CONSUMER, event.id).await? {
        tx.commit().await?;
        return Ok(Vec::new());
    }
    let mut written = Vec::new();
    for draft in drafts {
        // A purged entity's entries stay deleted: a parked event replayed after the purge must
        // not write them again.
        let mut named: Vec<Uuid> = draft.related_ids.clone();
        named.push(event.subject.id);
        let purged: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM events.activity_purged WHERE entity_id = ANY($1))",
        )
        .bind(&named)
        .fetch_one(&mut *tx)
        .await?;
        if purged {
            continue;
        }
        let merged = match draft.coalesce_key.as_deref() {
            Some(key) => try_coalesce(&mut tx, event, &actor, describer, key, &draft).await?,
            None => None,
        };
        let (id, kind, notable, related_ids) = if let Some((id, merged)) = merged {
            update_entry(&mut tx, id, event, &merged).await?;
            (id, NoticeKind::Updated, merged.notable, merged.related_ids)
        } else {
            let id = insert_entry(&mut tx, event, &actor, &draft).await?;
            (id, NoticeKind::Created, draft.notable, draft.related_ids)
        };
        written.push(ActivityNotice {
            id,
            subject_ref: event.subject.reference.to_string(),
            kind,
            notable,
            acl: event.acl.clone(),
            subject_id: event.subject.id,
            related_ids,
        });
    }
    tx.commit().await?;
    Ok(written)
}

/// The newest entry with the draft's key and the event's subject within the window, if it has
/// the same full actor and ACL and the describer merges it with `draft`.
async fn try_coalesce(
    tx: &mut Tx,
    event: &Event,
    actor: &Value,
    describer: &dyn ActivityDescriber,
    key: &str,
    draft: &ActivityDraft,
) -> Result<Option<(ActivityEntryId, ActivityDraft)>, EventsError> {
    let row = sqlx::query!(
        r#"SELECT id, event_id, occurred_at, subject_id, subject_ref, related_ids, actor,
                  actor_user_id, kind, data, summary, notable, coalesce_key, visibility,
                  acl_principals, data_class, data_classes
           FROM events.activity
           WHERE subject_id = $1 AND coalesce_key = $2
             AND occurred_at <= $3 AND occurred_at > $3 - interval '5 minutes'
           ORDER BY occurred_at DESC, id DESC
           LIMIT 1
           FOR UPDATE"#,
        event.subject.id,
        key,
        event.occurred_at,
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let previous_actor: Actor =
        serde_json::from_value(row.actor.clone()).map_err(|_| EventsError::Decode {
            feed_seq: event.feed_seq,
            what: "activity.actor",
        })?;
    let visibility = visibility_from(&row.visibility)?;
    let same_acl = visibility == event.acl.visibility
        && sorted(&row.acl_principals) == sorted(&event.acl.principals)
        && row.data_class == event.acl.data_class
        && same_class_names(&row.data_classes, &event.acl.class_names());
    if &row.actor != actor || !same_acl {
        return Ok(None);
    }
    let previous = ActivityEntry {
        id: ActivityEntryId::from_uuid(row.id),
        event_id: EventId::from_uuid(row.event_id),
        occurred_at: row.occurred_at,
        subject_id: row.subject_id,
        subject_ref: row.subject_ref,
        related_ids: row.related_ids,
        actor: previous_actor,
        actor_user_id: UserId::from_uuid(row.actor_user_id),
        kind: row.kind,
        data: row.data,
        summary: row.summary,
        notable: row.notable,
        coalesce_key: row.coalesce_key,
        visibility,
        acl_principals: row.acl_principals,
        data_class: row.data_class,
        data_classes: row.data_classes,
    };
    Ok(describer
        .coalesce(&previous, draft)
        .map(|merged| (previous.id, merged)))
}

async fn update_entry(
    tx: &mut Tx,
    id: ActivityEntryId,
    event: &Event,
    merged: &ActivityDraft,
) -> Result<(), EventsError> {
    sqlx::query!(
        "UPDATE events.activity SET data = $2, summary = $3, notable = $4, related_ids = $5, \
         occurred_at = $6, event_id = $7 WHERE id = $1",
        id.as_uuid(),
        merged.data,
        merged.summary,
        merged.notable,
        &merged.related_ids,
        event.occurred_at,
        event.id.as_uuid(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_entry(
    tx: &mut Tx,
    event: &Event,
    actor: &Value,
    draft: &ActivityDraft,
) -> Result<ActivityEntryId, EventsError> {
    let id = ActivityEntryId::new();
    // a link event's conjunction names several projects: a reader must reach all of them
    // (plan decision 14b); a single-project or project-less entry stores none
    let acl_projects = (!event.acl.also_projects.is_empty()).then(|| event.acl.projects());
    sqlx::query!(
        "INSERT INTO events.activity (id, event_id, occurred_at, subject_id, subject_ref, \
         related_ids, actor, actor_user_id, kind, data, summary, notable, coalesce_key, \
         visibility, acl_principals, data_class, data_classes, project_id, acl_projects) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)",
        id.as_uuid(),
        event.id.as_uuid(),
        event.occurred_at,
        event.subject.id,
        event.subject.reference.to_string(),
        &draft.related_ids,
        actor,
        event.actor.user_id().as_uuid(),
        draft.kind,
        draft.data,
        draft.summary,
        draft.notable,
        draft.coalesce_key,
        visibility_str(event.acl.visibility),
        &event.acl.principals,
        event.acl.data_class,
        &event.acl.class_names(),
        event.acl.project_id,
        acl_projects.as_deref(),
    )
    .execute(&mut **tx)
    .await?;
    Ok(id)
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
