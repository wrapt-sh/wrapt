//! Who performed an action (ADR-0006 envelope, ADR-0009).
//!
//! Every actor names an accountable user (`user_id`): integration and system actors carry the
//! system user's id, so `Actor::user_id()` always yields the value for `created_by`. Actors are
//! persisted and exchanged, so unknown fields are ignored on input.

use serde::{Deserialize, Serialize};

use crate::id::{GrantId, UserId};
use crate::refs::Ref;

/// Which kind of actor performed an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorKind {
    /// A person.
    User,
    /// An AI agent acting for a user.
    Agent,
    /// An external integration.
    Integration,
    /// The platform itself.
    System,
}

impl ActorKind {
    /// The `type` string used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Integration => "integration",
            Self::System => "system",
        }
    }
}

/// What kind of agent run acted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    /// An interactive thread (`TH-`).
    Thread,
    /// A run of a loop (`L-3/run-42`).
    LoopRun,
    /// A turn of Home's Ask (`ask:<uuid>`, ADR-0129): a person's question answered on the server
    /// with read-only tools under a short-lived worker grant.
    Ask,
}

impl AgentKind {
    /// The namespace of an Ask subject (`ask:<uuid>`, an external ref, ADR-0008).
    pub const ASK_NAMESPACE: &'static str = "ask";

    /// The kind of the agent whose grant names `subject`: `TH-` is a thread, an `ask:` external
    /// ref is an Ask turn (ADR-0129), anything else a loop run.
    #[must_use]
    pub fn of_subject(subject: &Ref) -> Self {
        match subject {
            Ref::External(e) if e.namespace() == Self::ASK_NAMESPACE => Self::Ask,
            _ if subject.to_string().starts_with("TH-") => Self::Thread,
            _ => Self::LoopRun,
        }
    }

    /// The wire string, e.g. `loop_run`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::LoopRun => "loop_run",
            Self::Ask => "ask",
        }
    }
}

/// Details of an agent actor.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct AgentInfo {
    /// Thread or loop run.
    pub kind: AgentKind,
    /// The thread or loop-run reference, e.g. `TH-1`.
    #[serde(rename = "ref")]
    #[cfg_attr(feature = "utoipa", schema(rename = "ref"))]
    pub reference: Ref,
    /// The grant the agent acts under.
    pub grant_id: GrantId,
    /// The model provider, e.g. `claude_code`.
    pub provider: String,
}

/// The actor of a command or event.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Actor {
    /// A person.
    User {
        /// The person.
        user_id: UserId,
    },
    /// An agent, on behalf of `user_id`.
    Agent {
        /// The accountable user.
        user_id: UserId,
        /// Which agent run.
        agent: AgentInfo,
    },
    /// An integration or a plugin. It works for itself, or a plugin for a person.
    Integration {
        /// That person, or the system user.
        user_id: UserId,
        /// Integration name, e.g. `github`.
        integration: String,
    },
    /// A platform component, recorded under the system user.
    System {
        /// The system user.
        user_id: UserId,
        /// Component name, e.g. `outbox_publisher`.
        component: String,
    },
}

impl Actor {
    /// The accountable user (the value for `created_by`).
    #[must_use]
    pub const fn user_id(&self) -> UserId {
        match self {
            Self::User { user_id }
            | Self::Agent { user_id, .. }
            | Self::Integration { user_id, .. }
            | Self::System { user_id, .. } => *user_id,
        }
    }

    /// The kind of actor.
    #[must_use]
    pub const fn kind(&self) -> ActorKind {
        match self {
            Self::User { .. } => ActorKind::User,
            Self::Agent { .. } => ActorKind::Agent,
            Self::Integration { .. } => ActorKind::Integration,
            Self::System { .. } => ActorKind::System,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn uid() -> UserId {
        UserId::new()
    }

    #[test]
    fn user_json() {
        let u = uid();
        let a = Actor::User { user_id: u };
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            json!({"type":"user","user_id":u})
        );
        assert_eq!(a.kind(), ActorKind::User);
        assert_eq!(a.user_id(), u);
    }

    #[test]
    fn agent_json_matches_adr_0006() {
        let u = uid();
        let g = GrantId::new();
        let v = json!({
            "type": "agent",
            "user_id": u,
            "agent": { "kind": "thread", "ref": "TH-1", "grant_id": g, "provider": "claude_code" }
        });
        let a: Actor = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(a.kind(), ActorKind::Agent);
        assert_eq!(a.user_id(), u);
        match &a {
            Actor::Agent { agent, .. } => {
                assert_eq!(agent.kind, AgentKind::Thread);
                assert_eq!(agent.reference.to_string(), "TH-1");
                assert_eq!(agent.grant_id, g);
                assert_eq!(agent.provider, "claude_code");
            }
            _ => panic!("expected agent"),
        }
        assert_eq!(serde_json::to_value(&a).unwrap(), v);
    }

    #[test]
    fn ask_agent_round_trips_and_is_chosen_for_the_ask_namespace() {
        let v = json!({
            "type": "agent", "user_id": uid(),
            "agent": { "kind": "ask", "ref": "ask:0192f000-0000-7000-8000-00000000a001",
                       "grant_id": GrantId::new(), "provider": "unknown" }
        });
        let a: Actor = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&a).unwrap(), v);
        let of = |s: &str| AgentKind::of_subject(&s.parse::<Ref>().unwrap());
        assert_eq!(
            of("ask:0192f000-0000-7000-8000-00000000a001"),
            AgentKind::Ask
        );
        assert_eq!(of("TH-4"), AgentKind::Thread);
        assert_eq!(of("L-3/run-42"), AgentKind::LoopRun);
        // Another namespace is not an Ask.
        assert_eq!(of("stripe:cus_1"), AgentKind::LoopRun);
        assert_eq!(AgentKind::Ask.as_str(), "ask");
    }

    #[test]
    fn loop_run_agent() {
        let v = json!({
            "type": "agent", "user_id": uid(),
            "agent": { "kind": "loop_run", "ref": "L-3/run-42", "grant_id": GrantId::new(), "provider": "codex" }
        });
        let a: Actor = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&a).unwrap(), v);
    }

    #[test]
    fn integration_and_system_json() {
        let u = uid();
        let i = Actor::Integration {
            user_id: u,
            integration: "github".into(),
        };
        assert_eq!(
            serde_json::to_value(&i).unwrap(),
            json!({"type":"integration","user_id":u,"integration":"github"})
        );
        assert_eq!(i.kind(), ActorKind::Integration);
        assert_eq!(i.user_id(), u);
        let s = Actor::System {
            user_id: u,
            component: "outbox_publisher".into(),
        };
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            json!({"type":"system","user_id":u,"component":"outbox_publisher"})
        );
        assert_eq!(s.kind(), ActorKind::System);
        assert_eq!(s.user_id(), u);
        for a in [&i, &s] {
            let back: Actor = serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
            assert_eq!(&back, a);
        }
    }

    #[test]
    fn unknown_type_is_rejected() {
        let v = json!({"type":"robot","user_id":uid()});
        assert!(serde_json::from_value::<Actor>(v).is_err());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let u = uid();
        let v = json!({"type":"user","user_id":u,"future_field":{"x":1}});
        let a: Actor = serde_json::from_value(v).unwrap();
        assert_eq!(a, Actor::User { user_id: u });
    }

    #[test]
    fn missing_user_id_is_rejected() {
        assert!(serde_json::from_value::<Actor>(json!({"type":"system","component":"x"})).is_err());
    }

    #[test]
    fn kind_strings() {
        assert_eq!(ActorKind::User.as_str(), "user");
        assert_eq!(ActorKind::Agent.as_str(), "agent");
        assert_eq!(ActorKind::Integration.as_str(), "integration");
        assert_eq!(ActorKind::System.as_str(), "system");
    }
}
