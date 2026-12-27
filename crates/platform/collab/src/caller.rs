//! The caller of a queued request (lifted from the Notes `ops` module).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{AgentScope, DataClass, Principal, PrincipalKind, Role, ScopeSet};

use crate::error::CollabError;

/// Who asks: the actor of the request and the principal whose rights apply.
///
/// The principal travels through the `doc_request` row as JSON, an agent's grant scope
/// (toolsets, write policies, resource limit, sandbox, expiry) included, so the leader re-runs
/// the same authorization the caller's process would. The row is written and read only by the runtime; the leader re-checks the caller's role and the document's access in its own transaction.
#[derive(Debug, Clone)]
pub struct Caller {
    actor: Actor,
    principal: Principal,
}

#[derive(Serialize, Deserialize)]
struct CallerWire {
    actor: Actor,
    user_id: UserId,
    role: Role,
    kind: PrincipalKind,
    principal_ids: Vec<Uuid>,
    data_classes: Vec<DataClass>,
    scopes: Option<ScopeSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentScope>,
}

impl Caller {
    /// A caller.
    #[must_use]
    pub fn new(actor: Actor, principal: Principal) -> Self {
        Self { actor, principal }
    }

    /// The actor.
    #[must_use]
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    /// The principal.
    #[must_use]
    pub fn principal(&self) -> &Principal {
        &self.principal
    }

    /// The JSON stored in `doc_request.caller`.
    ///
    /// # Errors
    /// [`CollabError::Hook`] when the caller cannot be serialized.
    pub fn to_json(&self) -> Result<Value, CollabError> {
        let wire = CallerWire {
            actor: self.actor.clone(),
            user_id: self.principal.user_id,
            role: self.principal.role,
            kind: self.principal.kind,
            principal_ids: self.principal.principal_ids.clone(),
            data_classes: self.principal.data_classes.iter().collect(),
            scopes: self.principal.scopes.clone(),
            agent: self.principal.agent.clone(),
        };
        serde_json::to_value(wire).map_err(|e| CollabError::Hook(e.to_string()))
    }

    /// Reads the JSON of `doc_request.caller`.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let wire: CallerWire = serde_json::from_value(value.clone()).ok()?;
        let mut principal = Principal::new(wire.user_id, wire.role, wire.kind);
        principal.principal_ids = wire.principal_ids;
        principal.data_classes = wire.data_classes.into_iter().collect();
        principal.scopes = wire.scopes;
        principal.agent = wire.agent;
        Some(Self {
            actor: wire.actor,
            principal,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_caller_round_trips_through_json() {
        let user = UserId::new();
        let mut principal = Principal::new(user, Role::Member, PrincipalKind::Pat);
        principal.principal_ids.push(Uuid::now_v7());
        principal.data_classes = [DataClass::Revenue].into_iter().collect();
        let caller = Caller::new(Actor::User { user_id: user }, principal.clone());
        let back = Caller::from_json(&caller.to_json().unwrap()).unwrap();
        assert_eq!(back.principal(), &principal);
        assert_eq!(back.actor(), caller.actor());
    }

    #[test]
    fn an_agent_caller_round_trips_with_its_grant_scope() {
        use wrapt_core::agent::{PolicyKey, PolicyMode, WritePolicies};
        use wrapt_core::id::GrantId;
        use wrapt_core::principal::{Scope, ScopeLevel};
        use wrapt_core::time::Timestamp;
        let user = UserId::new();
        let write: Scope = "notes:write".parse().unwrap();
        let mut principal = Principal::new(user, Role::Member, PrincipalKind::Agent);
        principal.scopes = Some([write, "notes:read".parse().unwrap()].into_iter().collect());
        principal.agent = Some(
            AgentScope::new(
                GrantId::new(),
                "TH-7".parse().unwrap(),
                Timestamp::from_microsecond(1_900_000_000_000_000).unwrap(),
            )
            .with_toolsets(["core"])
            .with_policies(WritePolicies::new().with(PolicyKey::Scope(write), PolicyMode::Review))
            .with_sandbox("sbx-1"),
        );
        assert!(matches!(
            write,
            Scope::Module {
                level: ScopeLevel::Write,
                ..
            }
        ));
        let caller = Caller::new(Actor::User { user_id: user }, principal.clone());
        let back = Caller::from_json(&caller.to_json().unwrap()).unwrap();
        assert_eq!(back.principal(), &principal);
    }

    #[test]
    fn unreadable_caller_json_is_none() {
        assert!(Caller::from_json(&serde_json::json!({"nonsense": 1})).is_none());
        assert!(Caller::from_json(&Value::Null).is_none());
    }
}
