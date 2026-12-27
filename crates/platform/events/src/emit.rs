//! `emit` and `emit_platform` (plan D5): one outbox row in the caller's transaction.

use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;
use wrapt_db::{Schema, Tx};

use crate::envelope::{AclSnapshot, EventId, Subject};
use crate::error::EventsError;
use crate::registry::{Emitter, Events};

/// The largest serialised payload, in bytes (ADR-0006: 64 KB).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// The largest serialised facets object, in bytes (ADR-0006: 1 KB).
pub const MAX_FACETS_BYTES: usize = 1024;

/// What a module hands to [`Events::emit`]. The id, time, module, actor, correlation id and
/// schema version are filled in by `emit`.
#[derive(Debug, Clone, PartialEq)]
pub struct EventDraft {
    /// `module.entity.verb`.
    pub event_type: String,
    /// What the event is about.
    pub subject: Subject,
    /// The payload: a JSON object of at most 64 KB.
    pub payload: Value,
    /// Optional flat routing attributes (scalars only, at most 1 KB).
    pub facets: Option<Map<String, Value>>,
    /// The subject's visibility snapshot.
    pub acl: AclSnapshot,
    /// The event or command that caused this one.
    pub causation_id: Option<Uuid>,
    /// The request's `Idempotency-Key`.
    pub client_key: Option<String>,
    /// The W3C trace context of the writing request.
    pub traceparent: Option<String>,
}

impl EventDraft {
    /// A draft with `payload` serialised to JSON and no facets, causation, client key or trace.
    ///
    /// # Errors
    /// [`EventsError::Serialize`] when `payload` cannot be serialised. Whether the result is an
    /// object is checked by `emit`.
    pub fn new(
        event_type: &str,
        subject: Subject,
        payload: &impl Serialize,
        acl: AclSnapshot,
    ) -> Result<Self, EventsError> {
        let payload = serde_json::to_value(payload).map_err(|e| EventsError::Serialize {
            event_type: event_type.to_owned(),
            message: e.to_string(),
        })?;
        Ok(Self {
            event_type: event_type.to_owned(),
            subject,
            payload,
            facets: None,
            acl,
            causation_id: None,
            client_key: None,
            traceparent: None,
        })
    }

    /// Sets the facets.
    #[must_use]
    pub fn facets(mut self, facets: Map<String, Value>) -> Self {
        self.facets = Some(facets);
        self
    }

    /// Sets the causing event or command.
    #[must_use]
    pub const fn causation_id(mut self, id: Uuid) -> Self {
        self.causation_id = Some(id);
        self
    }

    /// Stamps the event with the subject's project (ADR-0112): the snapshot's `project_id`, which
    /// realtime and the activity feed filter on. `None` leaves it unstamped, exactly as before.
    #[must_use]
    pub fn in_project(mut self, project: Option<Uuid>) -> Self {
        self.acl = self.acl.in_project(project);
        self
    }

    /// Sets the request's idempotency key.
    #[must_use]
    pub fn client_key(mut self, key: impl Into<String>) -> Self {
        self.client_key = Some(key.into());
        self
    }

    /// Sets the W3C trace context.
    #[must_use]
    pub fn traceparent(mut self, traceparent: impl Into<String>) -> Self {
        self.traceparent = Some(traceparent.into());
        self
    }
}

/// A validated draft with the columns `emit` fills in.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub(crate) id: EventId,
    pub(crate) event_type: String,
    pub(crate) schema_version: i16,
    pub(crate) module: &'static str,
    pub(crate) actor: Value,
    pub(crate) subject_ref: String,
    pub(crate) subject_id: Uuid,
    pub(crate) subject_version: Option<i64>,
    pub(crate) payload: Value,
    pub(crate) acl: Value,
    pub(crate) causation_id: Option<Uuid>,
    pub(crate) facets: Option<Value>,
    pub(crate) client_key: Option<String>,
    pub(crate) traceparent: Option<String>,
    pub(crate) correlation_id: Uuid,
}

impl Events {
    /// Writes `draft` to the outbox in `tx`, the module's own transaction: the event commits or
    /// rolls back with the change it describes. The row is `module.entity.verb` at the type's
    /// newest version, with the actor and correlation id of the `Tx` and the database's time.
    ///
    /// # Errors
    /// [`EventsError::UnknownType`] for an unregistered type; [`EventsError::NotOwner`] when
    /// `tx` is not a transaction of the owning module's schema; [`EventsError::PlatformEvent`]
    /// for a type that platform crates emit; [`EventsError::NoActor`]; the payload and facet
    /// limit errors; a database error.
    #[tracing::instrument(skip_all, fields(event_type = %draft.event_type))]
    pub async fn emit(&self, tx: &mut Tx, draft: EventDraft) -> Result<EventId, EventsError> {
        self.write(tx, None, draft, Emitter::Module).await
    }

    /// Writes `drafts` to the outbox in `tx` with one statement, in order: the rows and the
    /// returned ids follow the order of `drafts`, and the ids are generated in that order, as
    /// repeated [`emit`](Self::emit) calls would. Every draft is checked as `emit` checks it
    /// before anything is written, so one invalid draft fails the whole call with no row
    /// written. An empty `drafts` writes nothing and sends no statement.
    ///
    /// # Errors
    /// As for [`emit`](Self::emit), for the first invalid draft; a database error.
    #[tracing::instrument(skip_all, fields(drafts = drafts.len()))]
    pub async fn emit_many(
        &self,
        tx: &mut Tx,
        drafts: Vec<EventDraft>,
    ) -> Result<Vec<EventId>, EventsError> {
        self.write_many(tx, drafts, Emitter::Module).await
    }

    /// As [`emit_many`](Self::emit_many) for types registered with [`Emitter::Platform`], as
    /// [`emit_platform`](Self::emit_platform) is to `emit`. Modules must not call it.
    ///
    /// # Errors
    /// As for `emit_platform`, for the first invalid draft; a database error.
    #[tracing::instrument(skip_all, fields(drafts = drafts.len()))]
    pub async fn emit_platform_many(
        &self,
        tx: &mut Tx,
        drafts: Vec<EventDraft>,
    ) -> Result<Vec<EventId>, EventsError> {
        self.write_many(tx, drafts, Emitter::Platform).await
    }

    async fn write_many(
        &self,
        tx: &mut Tx,
        drafts: Vec<EventDraft>,
        via: Emitter,
    ) -> Result<Vec<EventId>, EventsError> {
        if drafts.is_empty() {
            return Ok(Vec::new());
        }
        let mut rows = Vec::with_capacity(drafts.len());
        for draft in drafts {
            rows.push(self.prepare(tx.schema(), tx.actor(), tx.correlation_id(), draft, via)?);
        }
        let ids: Vec<EventId> = rows.iter().map(|p| p.id).collect();
        let col = |f: fn(&Prepared) -> Uuid| rows.iter().map(f).collect::<Vec<_>>();
        sqlx::query(
            "INSERT INTO events.outbox (id, type, schema_version, module, actor, subject_ref, \
             subject_id, subject_version, payload, acl, causation_id, facets, client_key, \
             traceparent, correlation_id) \
             SELECT t.id, t.type, t.schema_version, t.module, t.actor, t.subject_ref, \
             t.subject_id, t.subject_version, t.payload, t.acl, t.causation_id, t.facets, \
             t.client_key, t.traceparent, t.correlation_id FROM UNNEST($1::uuid[], $2::text[], $3::int2[], $4::text[], $5::jsonb[], \
             $6::text[], $7::uuid[], $8::int8[], $9::jsonb[], $10::jsonb[], $11::uuid[], \
             $12::jsonb[], $13::text[], $14::text[], $15::uuid[]) \
             WITH ORDINALITY AS t(id, type, schema_version, module, actor, subject_ref, \
             subject_id, subject_version, payload, acl, causation_id, facets, client_key, \
             traceparent, correlation_id, ord) ORDER BY ord",
        )
        .bind(rows.iter().map(|p| p.id.as_uuid()).collect::<Vec<_>>())
        .bind(
            rows.iter()
                .map(|p| p.event_type.clone())
                .collect::<Vec<_>>(),
        )
        .bind(rows.iter().map(|p| p.schema_version).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.module.to_owned()).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.actor.clone()).collect::<Vec<_>>())
        .bind(
            rows.iter()
                .map(|p| p.subject_ref.clone())
                .collect::<Vec<_>>(),
        )
        .bind(col(|p| p.subject_id))
        .bind(rows.iter().map(|p| p.subject_version).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.payload.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.acl.clone()).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.causation_id).collect::<Vec<_>>())
        .bind(rows.iter().map(|p| p.facets.clone()).collect::<Vec<_>>())
        .bind(
            rows.iter()
                .map(|p| p.client_key.clone())
                .collect::<Vec<_>>(),
        )
        .bind(
            rows.iter()
                .map(|p| p.traceparent.clone())
                .collect::<Vec<_>>(),
        )
        .bind(col(|p| p.correlation_id))
        .execute(&mut **tx)
        .await?;
        Ok(ids)
    }

    /// As [`emit`](Self::emit) for types registered with [`Emitter::Platform`] (graph, identity):
    /// platform functions run inside the calling module's transaction, so the owner check is
    /// replaced by the platform flag. Modules must not call it.
    ///
    /// # Errors
    /// As for `emit`, with [`EventsError::ModuleEvent`] for a module's type instead of
    /// `PlatformEvent` and no ownership check.
    #[tracing::instrument(skip_all, fields(event_type = %draft.event_type))]
    pub async fn emit_platform(
        &self,
        tx: &mut Tx,
        draft: EventDraft,
    ) -> Result<EventId, EventsError> {
        self.write(tx, None, draft, Emitter::Platform).await
    }

    /// As [`Events::emit_platform`], writing `actor` instead of the transaction's actor. The
    /// transaction's correlation id is kept. For platform crates and the composition root only,
    /// where a write runs in a system context but the change belongs to a named actor (the
    /// counterpart of `audit::record_as`).
    ///
    /// # Errors
    /// As for [`Events::emit_platform`].
    #[tracing::instrument(skip_all, fields(event_type = %draft.event_type))]
    pub async fn emit_platform_as(
        &self,
        tx: &mut Tx,
        actor: &Actor,
        draft: EventDraft,
    ) -> Result<EventId, EventsError> {
        self.write(tx, Some(actor), draft, Emitter::Platform).await
    }

    async fn write(
        &self,
        tx: &mut Tx,
        actor: Option<&Actor>,
        draft: EventDraft,
        via: Emitter,
    ) -> Result<EventId, EventsError> {
        let p = self.prepare(
            tx.schema(),
            actor.or_else(|| tx.actor()),
            tx.correlation_id(),
            draft,
            via,
        )?;
        sqlx::query!(
            "INSERT INTO events.outbox (id, type, schema_version, module, actor, subject_ref, \
             subject_id, subject_version, payload, acl, causation_id, facets, client_key, \
             traceparent, correlation_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
            p.id.as_uuid(),
            p.event_type,
            p.schema_version,
            p.module,
            p.actor,
            p.subject_ref,
            p.subject_id,
            p.subject_version,
            p.payload,
            p.acl,
            p.causation_id,
            p.facets,
            p.client_key,
            p.traceparent,
            p.correlation_id,
        )
        .execute(&mut **tx)
        .await?;
        Ok(p.id)
    }

    /// Every check of plan D5, without the database.
    pub(crate) fn prepare(
        &self,
        tx_schema: &Schema,
        actor: Option<&Actor>,
        correlation_id: Option<CorrelationId>,
        draft: EventDraft,
        via: Emitter,
    ) -> Result<Prepared, EventsError> {
        let entry = self
            .registry
            .types
            .get(draft.event_type.as_str())
            .ok_or_else(|| EventsError::UnknownType(draft.event_type.clone()))?;
        match (via, entry.emitter) {
            (Emitter::Module, Emitter::Platform) => {
                return Err(EventsError::PlatformEvent(draft.event_type));
            }
            (Emitter::Platform, Emitter::Module) => {
                return Err(EventsError::ModuleEvent(draft.event_type));
            }
            (Emitter::Module, Emitter::Module) => {
                if &entry.schema != tx_schema {
                    return Err(EventsError::NotOwner {
                        event_type: draft.event_type,
                        schema: tx_schema.name().to_owned(),
                    });
                }
            }
            (Emitter::Platform, Emitter::Platform) => {}
        }
        let (Some(actor), Some(correlation_id)) = (actor, correlation_id) else {
            return Err(EventsError::NoActor);
        };
        check_payload(&draft.event_type, &draft.payload)?;
        if let Some(facets) = &draft.facets {
            check_facets(&draft.event_type, facets)?;
        }
        let to_value = |what: &str, v: Result<Value, serde_json::Error>| {
            v.map_err(|e| EventsError::Serialize {
                event_type: draft.event_type.clone(),
                message: format!("{what}: {e}"),
            })
        };
        let actor = to_value("actor", serde_json::to_value(actor))?;
        let acl = to_value("acl", serde_json::to_value(&draft.acl))?;
        Ok(Prepared {
            id: EventId::new(),
            schema_version: i16::try_from(entry.newest()).unwrap_or(i16::MAX),
            module: entry.module,
            actor,
            subject_ref: draft.subject.reference.to_string(),
            subject_id: draft.subject.id,
            subject_version: draft.subject.version.map(wrapt_core::Version::get),
            payload: draft.payload,
            acl,
            causation_id: draft.causation_id,
            facets: draft.facets.map(Value::Object),
            client_key: draft.client_key,
            traceparent: draft.traceparent,
            correlation_id: correlation_id.as_uuid(),
            event_type: draft.event_type,
        })
    }
}

fn check_payload(event_type: &str, payload: &Value) -> Result<(), EventsError> {
    if !payload.is_object() {
        return Err(EventsError::PayloadNotObject(event_type.to_owned()));
    }
    let bytes = serialised_len(payload);
    if bytes > MAX_PAYLOAD_BYTES {
        return Err(EventsError::PayloadTooLarge {
            event_type: event_type.to_owned(),
            bytes,
            max: MAX_PAYLOAD_BYTES,
        });
    }
    Ok(())
}

fn check_facets(event_type: &str, facets: &Map<String, Value>) -> Result<(), EventsError> {
    if let Some((key, _)) = facets
        .iter()
        .find(|(_, v)| matches!(v, Value::Array(_) | Value::Object(_)))
    {
        return Err(EventsError::FacetsInvalid {
            event_type: event_type.to_owned(),
            problem: format!("key `{key}` is not a scalar"),
        });
    }
    let bytes = facets_len(facets);
    if bytes > MAX_FACETS_BYTES {
        return Err(EventsError::FacetsTooLarge {
            event_type: event_type.to_owned(),
            bytes,
            max: MAX_FACETS_BYTES,
        });
    }
    Ok(())
}

fn serialised_len(v: &Value) -> usize {
    serde_json::to_vec(v).map_or(usize::MAX, |b| b.len())
}

fn facets_len(m: &Map<String, Value>) -> usize {
    serde_json::to_vec(m).map_or(usize::MAX, |b| b.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{EventSpec, ModuleEvents};
    use schemars::JsonSchema;
    use serde_json::json;
    use wrapt_core::id::UserId;
    use wrapt_core::refs::Ref;

    #[derive(JsonSchema, Serialize)]
    struct P {
        title: String,
    }

    fn events() -> Events {
        let m = |name: &'static str, schema: &'static str, emitter, t: &'static str| ModuleEvents {
            schema: Schema::parse(schema).unwrap_or_else(|_| unreachable!()),
            module: name,
            emitter,
            events: vec![EventSpec::new(t).version::<P>(1)],
            describer: None,
        };
        Events::builder()
            .module(m(
                "widgets",
                "widgets",
                Emitter::Module,
                "widgets.widget.created",
            ))
            .module(m(
                "fxplat",
                "fxplat",
                Emitter::Platform,
                "fxplat.thing.happened",
            ))
            .build()
            .unwrap()
    }

    fn subject() -> Subject {
        Subject {
            reference: "WG-1".parse::<Ref>().unwrap(),
            id: Uuid::from_u128(1),
            version: None,
        }
    }

    fn draft(t: &str) -> EventDraft {
        EventDraft::new(t, subject(), &P { title: "x".into() }, AclSnapshot::org()).unwrap()
    }

    fn actor() -> Actor {
        Actor::User {
            user_id: UserId::new(),
        }
    }

    fn prep(
        e: &Events,
        schema: &str,
        d: EventDraft,
        via: Emitter,
    ) -> Result<Prepared, EventsError> {
        e.prepare(
            &Schema::parse(schema).unwrap(),
            Some(&actor()),
            Some(CorrelationId::new()),
            d,
            via,
        )
    }

    #[test]
    fn a_valid_draft_prepares_with_the_registry_columns() {
        let p = prep(
            &events(),
            "widgets",
            draft("widgets.widget.created"),
            Emitter::Module,
        )
        .unwrap();
        assert_eq!(p.module, "widgets");
        assert_eq!(p.schema_version, 1);
        assert_eq!(p.subject_ref, "WG-1");
        assert_eq!(p.payload, json!({"title": "x"}));
        assert_eq!(p.acl["visibility"], "org");
    }

    #[test]
    fn unknown_types_and_wrong_owners_are_refused() {
        let e = events();
        assert!(matches!(
            prep(&e, "widgets", draft("widgets.widget.gone"), Emitter::Module),
            Err(EventsError::UnknownType(t)) if t == "widgets.widget.gone"
        ));
        assert!(matches!(
            prep(
                &e,
                "gadgets",
                draft("widgets.widget.created"),
                Emitter::Module
            ),
            Err(EventsError::NotOwner { .. })
        ));
    }

    #[test]
    fn platform_and_module_types_use_their_own_entry_point() {
        let e = events();
        assert!(matches!(
            prep(
                &e,
                "widgets",
                draft("fxplat.thing.happened"),
                Emitter::Module
            ),
            Err(EventsError::PlatformEvent(_))
        ));
        assert!(matches!(
            prep(
                &e,
                "widgets",
                draft("widgets.widget.created"),
                Emitter::Platform
            ),
            Err(EventsError::ModuleEvent(_))
        ));
        // A platform type is emitted from any module's transaction.
        assert!(
            prep(
                &e,
                "gadgets",
                draft("fxplat.thing.happened"),
                Emitter::Platform
            )
            .is_ok()
        );
    }

    #[test]
    fn a_transaction_without_an_actor_is_refused() {
        let e = events();
        let s = Schema::new("widgets");
        let d = || draft("widgets.widget.created");
        assert!(matches!(
            e.prepare(&s, None, Some(CorrelationId::new()), d(), Emitter::Module),
            Err(EventsError::NoActor)
        ));
        assert!(matches!(
            e.prepare(&s, Some(&actor()), None, d(), Emitter::Module),
            Err(EventsError::NoActor)
        ));
    }

    fn with_payload(v: Value) -> EventDraft {
        let mut d = draft("widgets.widget.created");
        d.payload = v;
        d
    }

    #[test]
    fn the_payload_must_be_an_object_of_at_most_64_kb() {
        let e = events();
        let run = |v| prep(&e, "widgets", with_payload(v), Emitter::Module);
        assert!(matches!(
            run(json!([1])),
            Err(EventsError::PayloadNotObject(_))
        ));
        assert!(matches!(
            run(json!("s")),
            Err(EventsError::PayloadNotObject(_))
        ));
        // `{"a":"…"}` is 8 bytes of framing around the string.
        let at_limit = json!({"a": "x".repeat(MAX_PAYLOAD_BYTES - 8)});
        assert_eq!(serialised_len(&at_limit), MAX_PAYLOAD_BYTES);
        assert!(run(at_limit).is_ok());
        let over = json!({"a": "x".repeat(MAX_PAYLOAD_BYTES - 7)});
        let err = run(over).unwrap_err();
        assert!(
            matches!(err, EventsError::PayloadTooLarge { bytes, max, .. } if bytes == MAX_PAYLOAD_BYTES + 1 && max == MAX_PAYLOAD_BYTES)
        );
        assert!(!err.to_string().contains("xxxx"));
    }

    fn with_facets(v: &Value) -> EventDraft {
        let mut d = draft("widgets.widget.created");
        d.facets = v.as_object().cloned();
        d
    }

    #[test]
    fn facets_are_a_flat_object_of_scalars_of_at_most_1_kb() {
        let e = events();
        let run = |v| prep(&e, "widgets", with_facets(&v), Emitter::Module);
        assert!(run(json!({"status": "doing", "n": 3, "ok": true, "none": null})).is_ok());
        for nested in [json!({"a": {"b": 1}}), json!({"a": [1]})] {
            let err = run(nested).unwrap_err();
            assert!(
                matches!(&err, EventsError::FacetsInvalid { problem, .. } if problem.contains("`a`")),
                "{err}"
            );
        }
        // `{"a":"…"}` is 8 bytes of framing.
        let at_limit = json!({"a": "x".repeat(MAX_FACETS_BYTES - 8)});
        assert!(run(at_limit).is_ok());
        let over = json!({"a": "x".repeat(MAX_FACETS_BYTES - 7)});
        assert!(matches!(run(over), Err(EventsError::FacetsTooLarge { .. })));
    }

    #[test]
    fn setters_fill_the_optional_columns() {
        let id = Uuid::from_u128(9);
        let d = draft("widgets.widget.created")
            .causation_id(id)
            .client_key("k")
            .traceparent("00-a-b-01")
            .facets(json!({"s": 1}).as_object().cloned().unwrap_or_default());
        let p = prep(&events(), "widgets", d, Emitter::Module).unwrap();
        assert_eq!(p.causation_id, Some(id));
        assert_eq!(p.client_key.as_deref(), Some("k"));
        assert_eq!(p.traceparent.as_deref(), Some("00-a-b-01"));
        assert_eq!(p.facets, Some(json!({"s": 1})));
    }
}
