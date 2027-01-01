//! The items that the plugin's events put into people's Inboxes.
//!
//! The server does this for its own events with one cursor. A plugin reads the events with a cursor
//! of its own, so one that is stopped delays nobody else's items. It asks its describers what an
//! event means and hands that to Wrapt in one call, which does nothing twice for the same event.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_shell_api::{
    EventView, InboxDescriber, InboxDraft, InboxEvent, InboxService, InboxTypeSpec, ShellError,
};

/// The describers by the type of event.
pub(crate) type Describers = Vec<(&'static str, Arc<dyn InboxDescriber>)>;

struct Items {
    types: Vec<InboxTypeSpec>,
    describers: Describers,
    inbox: Arc<dyn InboxService>,
}

/// The consumers of the events that make or end an item: one for the plugin's own events, which
/// are read in their newest version, and one for those of others.
pub(crate) fn consumers(
    module: &str,
    types: &[InboxTypeSpec],
    describers: Describers,
    inbox: Arc<dyn InboxService>,
) -> Vec<ConsumerSpec> {
    let ending = types.iter().flat_map(|t| t.resolve_on).copied();
    let events = describers.iter().map(|(event, _)| *event).chain(ending);
    let prefix = format!("{module}.");
    let (own, others): (BTreeSet<&str>, BTreeSet<&str>) =
        events.partition(|event| event.starts_with(&prefix));
    let items = Arc::new(Items {
        types: types.to_vec(),
        describers,
        inbox,
    });
    [("inbox", own), ("inbox_of_others", others)]
        .into_iter()
        .filter(|(_, events)| !events.is_empty())
        .map(|(name, events)| {
            let filter = EventFilter::Types(events.into_iter().collect());
            ConsumerSpec::new(format!("{module}.{name}").leak(), filter, items.clone())
        })
        .collect()
}

impl EventHandler for Items {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let (drafts, ends) = self.of(event);
            if drafts.is_empty() && ends.is_empty() {
                return Ok(());
            }
            let about = InboxEvent {
                id: event.id.as_uuid(),
                event_type: event.event_type.clone(),
                occurred_at: event.occurred_at,
                actor: event.actor.clone(),
                subject_ref: event.subject.reference.clone(),
            };
            let done = self.inbox.on_event(cx.ctx(), about, drafts, ends).await;
            done.map(drop).map_err(|error| match error {
                ShellError::Unavailable(why) | ShellError::Internal(why) => {
                    HandlerError::retryable(why)
                }
                other => HandlerError::permanent(other.to_string()),
            })
        })
    }
}

impl Items {
    /// The items `event` makes, and the types whose items about its record it ends.
    fn of(&self, event: &Event) -> (Vec<InboxDraft>, Vec<String>) {
        let facets = event.facets.as_ref();
        if facets.is_some_and(|f| f.get("test") == Some(&true.into())) {
            return (Vec::new(), Vec::new());
        }
        let view = EventView {
            event_type: event.event_type.clone(),
            schema_version: i16::try_from(event.schema_version).unwrap_or(i16::MAX),
            occurred_at: event.occurred_at,
            actor: event.actor.clone(),
            subject_ref: event.subject.reference.clone(),
            subject_id: event.subject.id,
            subject_version: event.subject.version,
            payload: event.payload.clone(),
            facets: event.facets.clone(),
        };
        let asked = self.describers.iter();
        let asked = asked.filter(|(event, _)| *event == view.event_type);
        let drafts = asked.flat_map(|(_, describer)| describer.describe(&view));
        let drafts = drafts.filter(|d| !d.test && !d.recipients.is_empty());
        let drafts = drafts.map(|d| InboxDraft {
            project_id: d.project_id.or(event.acl.project_id),
            ..d
        });
        let ends = self.types.iter();
        let ends = ends.filter(|t| t.resolve_on.contains(&&*event.event_type));
        (drafts.collect(), ends.map(|t| t.id.to_owned()).collect())
    }
}
