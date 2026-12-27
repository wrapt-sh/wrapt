//! The C8 proposal handler of the event registry: kind `product.event_definition` (plan DT6 I1,
//! PRD-07 PA-FR-12). An agent's `product.propose_event` files a proposal; a person approves it
//! and the definition is created **as the approving user** through [`RegistryService`], which
//! refuses agent contexts: the handler never writes the tables and never holds the agent's
//! authority. The kind is always reviewed (`PolicyFloor::Review`), so the shell never applies it
//! under an agent's own policy.
//!
//! Applying and reverting run under the module's operation ledger (`analytics.apply_ledger`, ADR-0090
//! "Exactly once", DT6b review finding 3): the proposal's row is locked first in the transaction
//! that writes the change, a recorded result is returned unchanged, a generation that `settle`
//! fenced is refused, and the result is recorded with the change. `settle` locks the same row and
//! returns the recorded result, or raises the fence and commits it before answering
//! `NotApplied`, so a stalled attempt cannot commit after the reconciler abandoned it and a
//! revert whose response was lost is replayed instead of meeting the moved version. Reverting
//! deprecates the definition, at the version the apply recorded.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use wrapt_analytics_api::{
    AnalyticsError, DeprecateEvent, EventDefinitionView, NewEventDefinition, RegistryService,
    is_reserved_event, valid_event_name,
};
use wrapt_authz::Visibility;
use wrapt_core::{Ctx, ErrorCode, FieldError, HasErrorCode, Timestamp, Version};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField, Operation,
    ProposalAcl, ProposalClass, ProposalId, ProposalView, RevertCall, Reverted, SettleError,
    Settled, Validated,
};

use crate::apply_ledger::{self, LedgerSlot, Ledgered};
use crate::catalog::may_write;
use crate::mcp::LateProductTools;
use crate::registry::check_properties;
use crate::service::Service;
use wrapt_analytics_api::MetricSource;

/// A new event definition proposed by an agent.
pub const EVENT_DEFINITION_KIND: &str = "product.event_definition";

/// A new event definition proposed through `web.define_event`. The shell takes a proposal's module
/// from its kind, so a `web-write` grant needs a kind of its own; it is applied, reverted and
/// reviewed exactly like [`EVENT_DEFINITION_KIND`].
pub const WEB_EVENT_DEFINITION_KIND: &str = "web.event_definition";

/// The module's proposal handlers over the late service cell.
#[must_use]
pub fn apply_handlers(late: &LateProductTools) -> Vec<Arc<dyn ApplyHandler>> {
    [EVENT_DEFINITION_KIND, WEB_EVENT_DEFINITION_KIND]
        .into_iter()
        .map(|kind| {
            Arc::new(Handler {
                late: late.clone(),
                kind,
            }) as Arc<dyn ApplyHandler>
        })
        .collect()
}

struct Handler {
    late: LateProductTools,
    kind: &'static str,
}

fn refused(code: ErrorCode, message: impl Into<String>) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn unknown() -> ApplyError {
    ApplyError::Unknown("the registry could not confirm the operation".into())
}

/// A service failure as a handler error: the certain ones refuse, a store failure is unknown.
fn from_analytics(error: &AnalyticsError) -> ApplyError {
    match error {
        AnalyticsError::VersionConflict { current } => ApplyError::Stale {
            current: json!({"version": current}),
        },
        AnalyticsError::Invalid(fields) => refused(
            ErrorCode::ValidationFailed,
            fields
                .iter()
                .map(|f| format!("{}: {}", f.pointer, f.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        AnalyticsError::Internal | AnalyticsError::Unavailable | AnalyticsError::Busy { .. } => {
            unknown()
        }
        AnalyticsError::AgentWriteUnavailable => refused(
            ErrorCode::Forbidden,
            "the registry is changed by a person, not by an agent's context",
        ),
        other => refused(other.error_code(), other.to_string()),
    }
}

impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late.service().cloned().ok_or_else(unknown)
    }

    /// The proposed definition with the reviewer's edits (a shallow patch of its fields) on top.
    fn definition(
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<NewEventDefinition, ApplyError> {
        let mut merged: Map<String, Value> =
            view.payload.as_object().cloned().ok_or_else(|| {
                refused(ErrorCode::ValidationFailed, "the payload must be an object")
            })?;
        if let Some(edits) = edits.or(view.edits.as_ref()) {
            let edits = edits.as_object().ok_or_else(|| {
                refused(
                    ErrorCode::ValidationFailed,
                    "reviewer edits must be a field patch",
                )
            })?;
            if edits.keys().any(|k| k == "namespace" || k == "name") {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "a reviewer cannot rename a proposed event; reject it and propose again",
                ));
            }
            merged.extend(edits.clone());
        }
        serde_json::from_value(Value::Object(merged)).map_err(|_| {
            refused(
                ErrorCode::ValidationFailed,
                "the event definition proposal is invalid",
            )
        })
    }

    /// Naming and property rules, before any store is touched.
    fn check(definition: &NewEventDefinition) -> Result<(), ApplyError> {
        let mut errors: Vec<FieldError> = Vec::new();
        if definition.namespace.is_empty() || definition.namespace.len() > 100 {
            errors.push(FieldError::new(
                "/namespace",
                "invalid",
                "the namespace is 1 to 100 characters",
            ));
        }
        if !valid_event_name(&definition.name) || is_reserved_event(&definition.name) {
            errors.push(FieldError::new(
                "/name",
                "invalid_event_name",
                "an event name is snake_case with at least two words and is not reserved",
            ));
        }
        check_properties(&definition.properties, &mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(from_analytics(&AnalyticsError::Invalid(errors)))
        }
    }

    fn may_write(cx: &Ctx) -> bool {
        may_write(cx, MetricSource::Product) || may_write(cx, MetricSource::Web)
    }
}

fn same(existing: &EventDefinitionView, wanted: &NewEventDefinition) -> bool {
    existing.description == wanted.description
        && existing.source == wanted.source
        && existing.properties == wanted.properties
}

fn applied(view: &EventDefinitionView, at: wrapt_core::Timestamp) -> Applied {
    Applied {
        version: Some(view.version),
        created_ref: crate::registry::definition_entity(view.id)
            .ok()
            .map(wrapt_core::refs::Ref::External),
        created_id: Some(view.id),
        at,
        inverse: json!({"namespace": view.namespace, "name": view.name}),
    }
}

fn inverse_of(applied: &Applied) -> Result<(String, String), ApplyError> {
    let text = |key: &str| {
        applied
            .inverse
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "no definition was recorded"))
    };
    Ok((text("namespace")?, text("name")?))
}

fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}

fn slot(id: ProposalId, op: &'static str, n: Attempt) -> LedgerSlot {
    LedgerSlot {
        proposal: id.as_uuid(),
        op,
        attempt: attempt(n),
    }
}

/// The definition and commit time a ledger row recorded (`registry::record_result`).
fn recorded(value: &Value) -> Result<(EventDefinitionView, Timestamp), ApplyError> {
    let view = serde_json::from_value(value.get("view").cloned().unwrap_or(Value::Null));
    let at = serde_json::from_value(value.get("at").cloned().unwrap_or(Value::Null));
    match (view, at) {
        (Ok(view), Ok(at)) => Ok((view, at)),
        _ => Err(unknown()),
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityCreate
    }

    /// A definition lands in the project that owns its namespace (the project of the property that
    /// uses it), authorized as a direct create (ADR-0112, Projects FU2); a namespace no property
    /// owns, or a caller with isolation off, leaves the choice to the shell.
    async fn destination_project(
        &self,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Option<uuid::Uuid>, ApplyError> {
        if !Service::scoped(cx) {
            return Ok(None);
        }
        let s = self.service()?;
        let definition = Self::definition(view, None)?;
        let mut tx = s.begin(cx).await.map_err(|e| from_analytics(&e))?;
        let project = crate::project::namespace_project(&mut tx, &definition.namespace).await;
        let allowed = match &project {
            Ok(Some(_)) => {
                s.authorize_namespace(
                    cx,
                    &mut tx,
                    crate::project::WEB,
                    wrapt_authz::Action::Write,
                    &definition.namespace,
                )
                .await
            }
            _ => Ok(()),
        };
        let _ = tx.rollback().await;
        allowed.map_err(|e| from_analytics(&e))?;
        project.map_err(|e| from_analytics(&e))
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_analytics(&e))?;
        if !Self::may_write(cx) {
            return Err(refused(
                ErrorCode::Forbidden,
                "writing the registry needs the `product:write` scope",
            ));
        }
        let definition = Self::definition(view, edits)?;
        Self::check(&definition)?;
        match RegistryService::get_definition(&s, cx, &definition.namespace, &definition.name).await
        {
            Ok(_) => {
                return Err(refused(
                    ErrorCode::Conflict,
                    "this event is already defined in the namespace",
                ));
            }
            Err(AnalyticsError::NotFound) => {}
            Err(other) => return Err(from_analytics(&other)),
        }
        Ok(Validated {
            version: None,
            fields: vec![
                "namespace".into(),
                "name".into(),
                "description".into(),
                "source".into(),
                "properties".into(),
            ],
            field_classes: Vec::new(),
            current: Map::new(),
            // Applied only by a person: the registry refuses an agent's own context.
            policy_floor: Some(wrapt_shell_api::PolicyFloor::Review),
            acl: Some(ProposalAcl {
                visibility: Visibility::Org,
                acl_principals: Vec::new(),
                data_class: None,
            }),
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_analytics(&e))?;
        let definition = Self::definition(call.view, call.edits)?;
        Self::check(&definition)?;
        let slot = slot(call.view.id, "apply", call.attempt);
        // `cx` is the approving user's: the registry authorizes and records them.
        match s
            .create_definition_ledgered(cx, definition.clone(), Some(&slot))
            .await
        {
            Ok(Ledgered::Done(created)) => Ok(applied(&created, cx.now())),
            Ok(Ledgered::Replayed(value)) => {
                let (view, at) = recorded(&value)?;
                Ok(applied(&view, at))
            }
            Ok(Ledgered::Fenced) => Err(ApplyError::Fenced),
            Err(AnalyticsError::Conflict(message)) => {
                // The definition exists without this proposal's ledger result (a person made it
                // meanwhile): the same content is the same outcome, another one a conflict.
                match RegistryService::get_definition(
                    &s,
                    cx,
                    &definition.namespace,
                    &definition.name,
                )
                .await
                {
                    Ok(existing) if same(&existing, &definition) => {
                        Ok(applied(&existing, cx.now()))
                    }
                    Ok(_) => Err(refused(ErrorCode::Conflict, message)),
                    Err(other) => Err(from_analytics(&other)),
                }
            }
            Err(other) => Err(from_analytics(&other)),
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_analytics(&e))?;
        let (namespace, name) = inverse_of(call.applied)?;
        let expected: Version = call
            .applied
            .version
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "no version was recorded"))?;
        let slot = slot(call.view.id, "revert", call.attempt);
        match s
            .deprecate_definition_ledgered(
                cx,
                &namespace,
                &name,
                DeprecateEvent::default(),
                expected,
                Some(&slot),
            )
            .await
        {
            Ok(Ledgered::Done(_)) => Ok(Reverted {
                version: None,
                at: cx.now(),
            }),
            Ok(Ledgered::Replayed(value)) => {
                let (_, at) = recorded(&value)?;
                Ok(Reverted { version: None, at })
            }
            Ok(Ledgered::Fenced) => Err(ApplyError::Fenced),
            // Moved since the apply: the definition is no longer ours to undo.
            Err(AnalyticsError::VersionConflict { current }) => Err(ApplyError::Conflict {
                current: json!({"version": current}),
            }),
            Err(other) => Err(from_analytics(&other)),
        }
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = || SettleError("event registry settlement unavailable".into());
        let s = self.service().map_err(|_| err())?;
        let cx = Ctx::system("analytics.apply", s.deps.clock.clone());
        let mut tx = s.begin_write(&cx).await.map_err(|_| err())?;
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = apply_ledger::lock(&mut tx, proposal_id.as_uuid(), name)
            .await
            .map_err(|_| err())?;
        if let Some(value) = value {
            let (view, at) = recorded(&value).map_err(|_| err())?;
            return Ok(match op {
                Operation::Apply => Settled::Applied(applied(&view, at)),
                Operation::Revert => Settled::Reverted(Reverted { version: None, at }),
            });
        }
        apply_ledger::fence(&mut tx, proposal_id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err())?;
        tx.commit().await.map_err(|_| err())?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let _ = cx;
        let effective = Self::definition(view, view.edits.as_ref())?;
        let field = |label: &str, value: Value, ty: &str| DiffField {
            label: label.into(),
            value,
            value_type: ty.into(),
        };
        let properties: Vec<String> = effective
            .properties
            .iter()
            .map(|p| {
                format!(
                    "{}: {}{}",
                    p.name,
                    p.value_type.as_str(),
                    if p.required { " (required)" } else { "" }
                )
            })
            .collect();
        let mut fields = vec![
            field("Namespace", json!(effective.namespace), "text"),
            field("Event", json!(effective.name), "text"),
            field("Source", json!(effective.source.as_str()), "text"),
        ];
        if !effective.description.is_empty() {
            fields.push(field("Description", json!(effective.description), "text"));
        }
        if let Some(task) = &effective.task {
            fields.push(field("Task", json!(task), "text"));
        }
        if !properties.is_empty() {
            fields.push(field("Properties", json!(properties), "list"));
        }
        Ok(DiffDoc::EntityCreate {
            entity_kind: "event definition".into(),
            fields,
        })
    }
}
