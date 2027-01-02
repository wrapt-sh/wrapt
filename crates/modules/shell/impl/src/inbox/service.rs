//! Producing items (plan D5 to D7): validation, recipients and the read rule at creation,
//! dedupe, the noise limit and the `inbox.item.created` event, shared by the consumer and
//! [`InboxService::raise`].

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{EventId, dedupe};
use wrapt_graph::ResolveState;
use wrapt_shell_api::events::{INBOX_ITEM_CREATED, INBOX_ITEM_RESOLVED};
use wrapt_shell_api::events::{InboxItemCreatedV1, InboxItemResolvedV1};
use wrapt_shell_api::{
    InboxDraft, InboxEvent, InboxItemId, InboxService, InboxTypeSpec, RaiseKind, RaiseOutcome,
    Raised, ShellError,
};

use super::model::{ItemRow, internal};
use super::{limits, repo};
use crate::ShellDeps;
use crate::events::{ItemFacts, emit_item_event};

/// The longest body of an item, in bytes (ADR-0090: 2 KB).
pub(crate) const MAX_BODY_BYTES: usize = 2048;
/// The longest title of an item, in characters.
pub(crate) const MAX_TITLE_CHARS: usize = 300;

/// The Inbox service other modules call.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    pub(crate) deps: ShellDeps,
}

/// Checks a draft against the registry and the limits; returns its type's spec.
pub(crate) fn validate(deps: &ShellDeps, draft: &InboxDraft) -> Result<InboxTypeSpec, ShellError> {
    let spec = deps
        .registry
        .spec(&draft.type_id)
        .ok_or_else(|| ShellError::UnknownType(draft.type_id.clone()))?;
    if draft.test {
        return Err(ShellError::Invalid(
            "a test draft never reaches the Inbox".to_owned(),
        ));
    }
    let title = draft.title.chars().count();
    if title == 0 || title > MAX_TITLE_CHARS {
        return Err(ShellError::Invalid(format!(
            "the title must have 1 to {MAX_TITLE_CHARS} characters"
        )));
    }
    if draft.body_md.len() > MAX_BODY_BYTES {
        return Err(ShellError::Invalid(format!(
            "the body is longer than {MAX_BODY_BYTES} bytes"
        )));
    }
    Ok(spec)
}

/// The group key of an item: the type's template with `{name}` replaced by the draft's values
/// (`_` for a missing one).
pub(crate) fn group_key(spec: &InboxTypeSpec, vars: &BTreeMap<String, String>) -> Option<String> {
    let template = spec.group_key?;
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                out.push_str(vars.get(&after[..close]).map_or("_", String::as_str));
                rest = &after[close + 1..];
            }
            None => {
                out.push_str(&rest[open..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    Some(out)
}

/// A validated draft with everything resolved that the storage needs.
#[derive(Debug)]
pub(crate) struct Prepared<'a> {
    pub draft: &'a InboxDraft,
    pub spec: InboxTypeSpec,
    pub subject_ref: Option<String>,
    pub subject_id: Option<Uuid>,
    pub group_key: Option<String>,
    /// The project the item is stored in: the draft's, else the producing event's.
    pub project_id: Option<Uuid>,
}

/// The id of the graph entity `reference` names, as `viewer` can see it. `known` is a reference
/// whose id the caller already holds (the event's subject).
///
/// # Errors
/// [`ShellError::Invalid`] when the entity is unknown, deleted, or not readable by `viewer`
/// (these are not told apart).
pub(crate) async fn subject_id(
    deps: &ShellDeps,
    tx: &mut Tx,
    viewer: &Principal,
    reference: &Ref,
    known: Option<(&Ref, Uuid)>,
) -> Result<Uuid, ShellError> {
    if let Some((r, id)) = known
        && r.to_string() == reference.to_string()
    {
        return Ok(id);
    }
    let missing = || ShellError::Invalid("the subject does not exist or cannot be read".to_owned());
    let resolution = deps
        .graph
        .resolve_one(tx, viewer, reference)
        .await
        .map_err(internal)?;
    match (resolution.state, resolution.id) {
        (ResolveState::Active | ResolveState::Archived | ResolveState::Merged, Some(id)) => Ok(id),
        _ => Err(missing()),
    }
}

/// What was done for one recipient of one draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// The occurrence was processed before (a replay): nothing changed.
    Skipped,
    /// The recipient cannot receive the item (unknown, inactive, cannot read the subject).
    Dropped,
    /// The item that now carries the notice.
    Raised(Raised),
}

/// What an occurrence is made of: the event (or a fresh id for `raise`) and who produced it.
#[derive(Debug)]
pub(crate) struct Occurrence<'a> {
    pub id: Uuid,
    pub source_event_id: Option<Uuid>,
    pub actor: &'a Actor,
    pub now: Timestamp,
}

/// The principals of `users` as sessions; `None` for an unknown or inactive user.
pub(crate) async fn principals(
    deps: &ShellDeps,
    users: &[UserId],
) -> Result<HashMap<UserId, Option<Principal>>, ShellError> {
    let mut out = HashMap::new();
    for user in users {
        if out.contains_key(user) {
            continue;
        }
        let principal = deps
            .identity
            .principal_for(*user, PrincipalKind::Session)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "identity lookup failed");
                ShellError::Unavailable("identity".to_owned())
            })?;
        out.insert(*user, principal);
    }
    Ok(out)
}

/// Delivers one draft to one recipient in `tx` (plan D5 to D7): the occurrence first, then the
/// recipient and read checks, the dedupe update, the noise limit and the insert.
pub(crate) async fn deliver_one(
    deps: &ShellDeps,
    tx: &mut Tx,
    occ: &Occurrence<'_>,
    prep: &Prepared<'_>,
    recipient: UserId,
    principal: Option<&Principal>,
) -> Result<Step, ShellError> {
    let type_id = prep.spec.id;
    // An unknown or inactive user gets no occurrence row: the row references the user, and an
    // unknown id could not be stored.
    let Some(principal) = principal else {
        return Ok(Step::Dropped);
    };
    let fresh = repo::insert_occurrence(
        tx,
        occ.id,
        recipient.as_uuid(),
        type_id,
        prep.subject_id,
        occ.now,
    )
    .await
    .map_err(internal)?;
    if !fresh {
        return Ok(Step::Skipped);
    }
    if let Some(subject) = prep.subject_id {
        let readable = deps
            .graph
            .entity_acl(tx, principal, &[subject])
            .await
            .map_err(internal)?;
        if !readable.contains_key(&subject) {
            return Ok(Step::Dropped);
        }
    }
    let draft = prep.draft;
    let kind_and_id = 'placed: {
        if let Some(key) = draft.dedupe_key.as_deref()
            && let Some(existing) = repo::lock_by_dedupe(tx, recipient.as_uuid(), type_id, key)
                .await
                .map_err(internal)?
        {
            repo::update_for_dedupe(
                tx,
                existing,
                &draft.title,
                &draft.body_md,
                draft.due_at,
                occ.now,
            )
            .await
            .map_err(internal)?;
            break 'placed (RaiseKind::Updated, existing);
        }
        if let Some(target) = limits::fold_target(deps, tx, occ, recipient, prep).await? {
            break 'placed (RaiseKind::Folded, target);
        }
        let id = Uuid::now_v7();
        let inserted = insert(deps, tx, occ, recipient, prep, id).await?;
        match inserted {
            Some(id) => (RaiseKind::Created, id),
            None => {
                // a concurrent producer created the item with this dedupe key first: update it
                let key = draft.dedupe_key.as_deref().unwrap_or_default();
                let existing = repo::lock_by_dedupe(tx, recipient.as_uuid(), type_id, key)
                    .await
                    .map_err(internal)?
                    .ok_or_else(|| internal("the dedupe conflict left no item"))?;
                repo::update_for_dedupe(
                    tx,
                    existing,
                    &draft.title,
                    &draft.body_md,
                    draft.due_at,
                    occ.now,
                )
                .await
                .map_err(internal)?;
                (RaiseKind::Updated, existing)
            }
        }
    };
    let (kind, item_id) = kind_and_id;
    repo::link_occurrence(
        tx,
        occ.id,
        recipient.as_uuid(),
        type_id,
        item_id,
        kind == RaiseKind::Folded,
    )
    .await
    .map_err(internal)?;
    Ok(Step::Raised(Raised {
        recipient_id: recipient,
        item_id: InboxItemId::from_uuid(item_id),
        kind,
    }))
}

/// Inserts the item of a draft and emits `inbox.item.created`. `None`: its dedupe key is taken.
async fn insert(
    deps: &ShellDeps,
    tx: &mut Tx,
    occ: &Occurrence<'_>,
    recipient: UserId,
    prep: &Prepared<'_>,
    id: Uuid,
) -> Result<Option<Uuid>, ShellError> {
    let draft = prep.draft;
    let actor = serde_json::to_value(occ.actor).map_err(internal)?;
    let item = repo::NewItem {
        id,
        recipient_id: recipient.as_uuid(),
        type_id: prep.spec.id,
        class: prep.spec.class.as_str(),
        severity: prep.spec.severity.as_str(),
        subject_ref: prep.subject_ref.as_deref(),
        subject_id: prep.subject_id,
        source_ref: draft.source_ref.as_deref(),
        source_event_id: occ.source_event_id,
        actor: &actor,
        title: &draft.title,
        body_md: &draft.body_md,
        group_key: prep.group_key.as_deref(),
        dedupe_key: draft.dedupe_key.as_deref(),
        primary_action: draft.primary_action.as_str(),
        lifecycle: prep.spec.lifecycle.as_str(),
        due_at: draft.due_at,
        overflow: false,
        project_id: prep.project_id,
        now: occ.now,
    };
    created(deps, tx, recipient, &prep.spec, &item).await
}

/// Inserts `item` and emits its creation event.
pub(crate) async fn created(
    deps: &ShellDeps,
    tx: &mut Tx,
    recipient: UserId,
    spec: &InboxTypeSpec,
    item: &repo::NewItem<'_>,
) -> Result<Option<Uuid>, ShellError> {
    let Some(id) = repo::insert_item(tx, item).await.map_err(internal)? else {
        return Ok(None);
    };
    emit_item_event(
        &deps.events,
        tx,
        INBOX_ITEM_CREATED,
        &ItemFacts {
            id,
            recipient,
            type_id: spec.id,
            class: spec.class,
        },
        &InboxItemCreatedV1 {
            id: InboxItemId::from_uuid(id),
            recipient_id: recipient,
            type_id: spec.id.to_owned(),
            class: spec.class,
            severity: spec.severity,
            group_key: item.group_key.map(str::to_owned),
        },
    )
    .await
    .map_err(internal)?;
    Ok(Some(id))
}

/// Emits `inbox.item.resolved` for each resolved item.
pub(crate) async fn emit_resolved(
    deps: &ShellDeps,
    tx: &mut Tx,
    items: &[ItemRow],
    reason: &str,
) -> Result<(), ShellError> {
    for item in items {
        let class = item.class()?;
        let recipient = UserId::from_uuid(item.recipient_id);
        emit_item_event(
            &deps.events,
            tx,
            INBOX_ITEM_RESOLVED,
            &ItemFacts {
                id: item.id,
                recipient,
                type_id: &item.type_id,
                class,
            },
            &InboxItemResolvedV1 {
                id: InboxItemId::from_uuid(item.id),
                recipient_id: recipient,
                type_id: item.type_id.clone(),
                class,
                reason: reason.to_owned(),
            },
        )
        .await
        .map_err(internal)?;
    }
    Ok(())
}

/// Raises items in an existing transaction; an unavailable subject drops its recipients.
pub(crate) async fn raise_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    draft: InboxDraft,
) -> Result<RaiseOutcome, ShellError> {
    raise_with_known_subject(deps, tx, cx, draft, None, Occasion::New).await
}

/// Internal producers may already hold an authoritative subject id (a durable review intent).
/// This skips producer authorization; delivery still checks every recipient's current access.
pub(crate) async fn raise_known_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    draft: InboxDraft,
    subject: Uuid,
) -> Result<RaiseOutcome, ShellError> {
    raise_with_known_subject(deps, tx, cx, draft, Some(subject), Occasion::New).await
}

/// Why something is raised, which decides what a repeat does.
#[derive(Debug, Clone, Copy)]
enum Occasion<'a> {
    /// A call: every one counts.
    New,
    /// A call with a name: a repeat changes nothing and answers the same.
    Named(Uuid),
    /// An event: its repeat changes nothing and answers that nobody got an item.
    Event(&'a InboxEvent),
}

async fn raise_with_known_subject(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    draft: InboxDraft,
    known: Option<Uuid>,
    occasion: Occasion<'_>,
) -> Result<RaiseOutcome, ShellError> {
    let spec = validate(deps, &draft)?;
    if draft.recipients.is_empty() {
        return Err(ShellError::Invalid("the draft has no recipient".to_owned()));
    }
    let mut recipients = draft.recipients.clone();
    recipients.sort();
    recipients.dedup();
    let principals = principals(deps, &recipients).await?;
    let (subject_ref, subject_id) = match &draft.subject_ref {
        Some(reference) => {
            let id = match subject_id(
                deps,
                tx,
                cx.principal(),
                reference,
                known.map(|id| (reference, id)),
            )
            .await
            {
                Ok(id) => id,
                Err(ShellError::Invalid(_)) => {
                    return Ok(RaiseOutcome {
                        raised: Vec::new(),
                        dropped: recipients,
                    });
                }
                Err(error) => return Err(error),
            };
            (Some(reference.to_string()), Some(id))
        }
        None => (None, None),
    };
    let prep = Prepared {
        group_key: group_key(&spec, &draft.group_vars),
        draft: &draft,
        spec,
        subject_ref,
        subject_id,
        project_id: draft.project_id,
    };
    let occ = match occasion {
        Occasion::Event(event) => Occurrence {
            id: event.id,
            source_event_id: Some(event.id),
            actor: &event.actor,
            now: event.occurred_at.min(cx.now()),
        },
        Occasion::New | Occasion::Named(_) => Occurrence {
            id: match occasion {
                Occasion::Named(id) => id,
                _ => Uuid::now_v7(),
            },
            source_event_id: None,
            actor: cx.actor(),
            now: cx.now(),
        },
    };
    let mut outcome = RaiseOutcome::default();
    for recipient in recipients {
        let principal = principals.get(&recipient).and_then(Option::as_ref);
        match deliver_one(deps, tx, &occ, &prep, recipient, principal).await? {
            Step::Raised(raised) => outcome.raised.push(raised),
            Step::Skipped if matches!(occasion, Occasion::Named(_)) => {
                let done = repo::done(tx, occ.id, recipient.as_uuid(), prep.spec.id);
                let done = done.await.map_err(internal)?;
                match done.item_id {
                    Some(item_id) => outcome.raised.push(Raised {
                        recipient_id: recipient,
                        item_id: InboxItemId::from_uuid(item_id),
                        kind: match done {
                            repo::Done { folded: true, .. } => RaiseKind::Folded,
                            repo::Done { created: true, .. } => RaiseKind::Created,
                            _ => RaiseKind::Updated,
                        },
                    }),
                    None => outcome.dropped.push(recipient),
                }
            }
            Step::Dropped | Step::Skipped => outcome.dropped.push(recipient),
        }
    }
    Ok(outcome)
}

/// Resolves exactly one proposal occurrence's key in the caller's transaction.
pub(crate) async fn resolve_in(
    deps: &ShellDeps,
    tx: &mut Tx,
    type_id: &str,
    dedupe_key: &str,
) -> Result<u32, ShellError> {
    if deps.registry.spec(type_id).is_none() {
        return Err(ShellError::UnknownType(type_id.to_owned()));
    }
    let items = repo::resolve_by_key(tx, type_id, dedupe_key, "resolved", deps.clock.now())
        .await
        .map_err(internal)?;
    emit_resolved(deps, tx, &items, "resolved").await?;
    Ok(u32::try_from(items.len()).unwrap_or(u32::MAX))
}

impl Store {
    async fn put(
        &self,
        cx: &Ctx,
        draft: InboxDraft,
        occasion: Occasion<'_>,
    ) -> Result<RaiseOutcome, ShellError> {
        validate(&self.deps, &draft)?;
        let mut tx = Tx::begin(&self.deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        // Preserve the public producer's invalid-subject error. Transactional system producers
        // use raise_in directly and may safely drop a deleted subject instead.
        if let Some(reference) = &draft.subject_ref {
            subject_id(&self.deps, &mut tx, cx.principal(), reference, None).await?;
        }
        let outcome =
            raise_with_known_subject(&self.deps, &mut tx, cx, draft, None, occasion).await?;
        tx.commit().await.map_err(internal)?;
        Ok(outcome)
    }
}

#[async_trait]
impl InboxService for Store {
    async fn raise(&self, cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        self.put(cx, draft, Occasion::New).await
    }

    async fn raise_once(
        &self,
        cx: &Ctx,
        occurrence: Uuid,
        draft: InboxDraft,
    ) -> Result<RaiseOutcome, ShellError> {
        self.put(cx, draft, Occasion::Named(occurrence)).await
    }

    async fn resolve(&self, cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        let mut tx = Tx::begin(&self.deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let count = resolve_in(&self.deps, &mut tx, type_id, dedupe_key).await?;
        tx.commit().await.map_err(internal)?;
        Ok(count)
    }
    async fn on_event(
        &self,
        cx: &Ctx,
        event: InboxEvent,
        drafts: Vec<InboxDraft>,
        ends: Vec<String>,
    ) -> Result<RaiseOutcome, ShellError> {
        let deps = &self.deps;
        if let Some(unknown) = ends.iter().find(|id| deps.registry.spec(id).is_none()) {
            return Err(ShellError::UnknownType(unknown.clone()));
        }
        for draft in &drafts {
            validate(deps, draft)?;
        }
        let Some(a_type) = drafts.iter().map(|d| &d.type_id).chain(&ends).next() else {
            return Ok(RaiseOutcome::default());
        };
        // Once for each plugin, which is the first part of its types: several may read an event.
        let module = a_type.split('.').next().unwrap_or_default();
        let reader = format!("{}:{module}", super::consumer::INBOX_ITEMS);
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let new = dedupe(&mut tx, &reader, EventId::from_uuid(event.id));
        if !new.await.map_err(internal)? {
            return Ok(RaiseOutcome::default());
        }
        if !ends.is_empty() {
            let items = repo::resolve_by_subject(
                &mut tx,
                &ends,
                &event.subject_ref.to_string(),
                &event.event_type,
                event.occurred_at.min(cx.now()),
            )
            .await
            .map_err(internal)?;
            emit_resolved(deps, &mut tx, &items, &event.event_type).await?;
        }
        let mut all = RaiseOutcome::default();
        for draft in drafts.into_iter().filter(|d| !d.recipients.is_empty()) {
            let one =
                raise_with_known_subject(deps, &mut tx, cx, draft, None, Occasion::Event(&event))
                    .await?;
            all.raised.extend(one.raised);
            all.dropped.extend(one.dropped);
        }
        tx.commit().await.map_err(internal)?;
        Ok(all)
    }
}

/// The service as a trait object.
pub(crate) fn service(deps: ShellDeps) -> Arc<dyn InboxService> {
    Arc::new(Store { deps })
}
