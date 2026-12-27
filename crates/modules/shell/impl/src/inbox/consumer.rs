//! The `inbox.items` consumer (plan D5): runs the describers of an event, delivers the drafts
//! (occurrence first, so a replay changes nothing) and resolves condition items whose
//! `resolve_on` names the event.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_shell_api::{EventView, InboxDraft, ShellError};

use super::model::internal;
use super::repo;
use super::service::{
    Occurrence, Prepared, Step, deliver_one, emit_resolved, group_key, principals, subject_id,
    validate,
};
use crate::{LateDeps, ShellDeps, ShellRegistry};

/// The consumer's name.
pub const INBOX_ITEMS: &str = "inbox.items";

/// The consumers the Inbox registers: `inbox.items`, listening for every event type some
/// describer or `resolve_on` names. Empty when the registry names none.
#[must_use]
pub fn inbox_consumers(late: LateDeps, registry: &ShellRegistry) -> Vec<ConsumerSpec> {
    let types = registry.event_types();
    if types.is_empty() {
        return Vec::new();
    }
    vec![ConsumerSpec::new(
        INBOX_ITEMS,
        EventFilter::Types(types),
        Arc::new(InboxItems { late }),
    )]
}

struct InboxItems {
    late: LateDeps,
}

impl EventHandler for InboxItems {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(HandlerError::retryable("the shell is not wired yet"));
            };
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            if is_test(event) {
                return Ok(());
            }
            handle(deps, cx, event).await.map_err(handler_error)
        })
    }
}

/// Test runs never reach the Inbox (ADR-0090): events with the facet `test = true`.
fn is_test(event: &Event) -> bool {
    event
        .facets
        .as_ref()
        .and_then(|f| f.get("test"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

fn handler_error(error: ShellError) -> HandlerError {
    match error {
        ShellError::Unavailable(m) | ShellError::Internal(m) => HandlerError::retryable(m),
        other => HandlerError::permanent(other.to_string()),
    }
}

fn view(event: &Event) -> EventView {
    EventView {
        event_type: event.event_type.clone(),
        schema_version: i16::try_from(event.schema_version).unwrap_or(i16::MAX),
        occurred_at: event.occurred_at,
        actor: event.actor.clone(),
        subject_ref: event.subject.reference.clone(),
        subject_id: event.subject.id,
        subject_version: event.subject.version,
        payload: event.payload.clone(),
        facets: event.facets.clone(),
    }
}

async fn handle(deps: &ShellDeps, cx: &HandlerCtx, event: &Event) -> Result<(), ShellError> {
    let resolving: Vec<String> = deps
        .registry
        .resolved_by(&event.event_type)
        .map(|s| s.id.to_owned())
        .collect();
    let describers: Vec<_> = deps.registry.describers_for(&event.event_type).collect();
    if resolving.is_empty() && describers.is_empty() {
        return Ok(());
    }
    // Describers are pure: run them, validate what they return and look the recipients up
    // before the transaction opens.
    let view = view(event);
    let mut drafts: Vec<(InboxDraft, wrapt_shell_api::InboxTypeSpec)> = Vec::new();
    for describer in describers {
        for draft in describer.describe(&view) {
            if draft.test {
                continue;
            }
            let spec = validate(deps, &draft)?;
            drafts.push((draft, spec));
        }
    }
    let users: Vec<UserId> = drafts
        .iter()
        .flat_map(|(d, _)| d.recipients.iter().copied())
        .collect();
    let principals = principals(deps, &users).await?;

    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx.ctx())
        .await
        .map_err(internal)?;
    if !dedupe(&mut tx, INBOX_ITEMS, event.id)
        .await
        .map_err(internal)?
    {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    }
    if !resolving.is_empty() {
        let items = repo::resolve_by_subject(
            &mut tx,
            &resolving,
            &event.subject.reference.to_string(),
            &event.event_type,
            event.occurred_at,
        )
        .await
        .map_err(internal)?;
        emit_resolved(deps, &mut tx, &items, &event.event_type).await?;
    }
    let occ = Occurrence {
        id: event.id.as_uuid(),
        source_event_id: Some(event.id.as_uuid()),
        actor: &event.actor,
        now: event.occurred_at,
    };
    let system = Principal::system();
    for (draft, spec) in drafts {
        let (subject_ref, subject_id) = match &draft.subject_ref {
            Some(reference) => {
                // The event's own subject is trusted to be a graph entity, except an external
                // reference: an integrations connection is one that is not.
                let external = matches!(reference, wrapt_core::refs::Ref::External(_));
                let known = (!external).then_some((&event.subject.reference, event.subject.id));
                match subject_id(deps, &mut tx, &system, reference, known).await {
                    Ok(id) => (Some(reference.to_string()), Some(id)),
                    // An external subject that is not a graph entity and is the event's own:
                    // the item keeps the reference, which `resolve_on` matches, and has no
                    // entity id and no ACL to check (its describer names the recipients).
                    Err(ShellError::Invalid(_))
                        if external
                            && reference.to_string() == event.subject.reference.to_string() =>
                    {
                        (Some(reference.to_string()), None)
                    }
                    Err(ShellError::Invalid(_)) => {
                        tracing::warn!(
                            event_type = %event.event_type,
                            type_id = spec.id,
                            "a describer named a subject that does not exist; no item"
                        );
                        continue;
                    }
                    Err(other) => return Err(other),
                }
            }
            None => (None, None),
        };
        let prep = Prepared {
            group_key: group_key(&spec, &draft.group_vars),
            draft: &draft,
            spec,
            subject_ref,
            subject_id,
            // an explicit project wins; otherwise the event's (ADR-0112, PJ1b decision 9)
            project_id: draft.project_id.or(event.acl.project_id),
        };
        let mut recipients = draft.recipients.clone();
        recipients.sort();
        recipients.dedup();
        for recipient in recipients {
            let principal = principals.get(&recipient).and_then(Option::as_ref);
            let step = deliver_one(deps, &mut tx, &occ, &prep, recipient, principal).await?;
            if step == Step::Skipped {
                tracing::debug!("an inbox occurrence was already processed");
            }
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(())
}
