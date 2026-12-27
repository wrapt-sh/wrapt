//! Producer identity is stable across credentials and provider metadata.
use super::*;
use wrapt_core::Actor;

fn same_producer(a: &Actor, b: &Actor) -> bool {
    match (a, b) {
        (Actor::User { user_id: a }, Actor::User { user_id: b }) => a == b,
        (Actor::Agent { agent: a, .. }, Actor::Agent { agent: b, .. }) => {
            a.reference == b.reference
        }
        (Actor::Integration { integration: a, .. }, Actor::Integration { integration: b, .. }) => {
            a == b
        }
        (Actor::System { component: a, .. }, Actor::System { component: b, .. }) => a == b,
        _ => false,
    }
}

/// Admins can act as a producer. Ordinary user creators are producers only for suggestions.
pub(super) fn is_producer(cx: &Ctx, row: &TaskRow) -> Result<bool, TasksError> {
    if cx.principal().role == Role::Admin {
        return Ok(true);
    }
    is_actual_producer(cx, row)
}

/// The caller is the row's own producer. Administrative permission does not count, so an
/// administrator's ordinary edit is a person's edit (TSK-FR-25, ADR-0030 decision 3).
pub(super) fn is_actual_producer(cx: &Ctx, row: &TaskRow) -> Result<bool, TasksError> {
    let actor = if let Some(suggestion) = &row.suggestion {
        suggestion
            .get("suggested_by")
            .cloned()
            .ok_or_else(|| unavailable("producer"))?
    } else {
        row.created_via.clone()
    };
    let actor: Actor = serde_json::from_value(actor).map_err(unavailable)?;
    if row.suggestion.is_none()
        && !matches!(actor, Actor::System { .. } | Actor::Integration { .. })
    {
        return Ok(false);
    }
    Ok(same_producer(cx.actor(), &actor))
}

pub(crate) fn person_edited(cx: &Ctx, row: &mut TaskRow) -> Result<(), TasksError> {
    if cx.actor().kind() == ActorKind::User
        && !is_actual_producer(cx, row)?
        && let Some(s) = row.suggestion.as_mut().and_then(Value::as_object_mut)
    {
        s.insert("edited_by_person".into(), json!(true));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use wrapt_core::Actor;

    #[test]
    fn producer_identity_uses_user_run_integration_or_component() {
        let uid = wrapt_core::id::UserId::new();
        let user = Actor::User { user_id: uid };
        assert!(same_producer(&user, &user));
        assert!(!same_producer(
            &user,
            &Actor::User {
                user_id: wrapt_core::id::UserId::new()
            }
        ));
        let system = Actor::System {
            user_id: uid,
            component: "meetings".into(),
        };
        assert!(same_producer(&system, &system));
        assert!(!same_producer(
            &system,
            &Actor::System {
                user_id: uid,
                component: "loops".into()
            }
        ));
        let integration = Actor::Integration {
            user_id: uid,
            integration: "fictional-calendar".into(),
        };
        assert!(same_producer(&integration, &integration));
        assert!(!same_producer(
            &integration,
            &Actor::Integration {
                user_id: uid,
                integration: "fictional-crm".into()
            }
        ));
        assert!(!same_producer(&user, &system));
        assert!(!same_producer(&integration, &system));
        let info = wrapt_core::actor::AgentInfo {
            kind: wrapt_core::actor::AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: wrapt_core::id::GrantId::new(),
            provider: "codex".into(),
        };
        let agent = Actor::Agent {
            user_id: uid,
            agent: info.clone(),
        };
        let mut other = info.clone();
        other.grant_id = wrapt_core::id::GrantId::new();
        other.provider = "fictional-provider".into();
        assert!(same_producer(
            &agent,
            &Actor::Agent {
                user_id: uid,
                agent: other.clone()
            }
        ));
        other.reference = "TH-2".parse().unwrap();
        assert!(!same_producer(
            &agent,
            &Actor::Agent {
                user_id: uid,
                agent: other
            }
        ));
        assert!(!same_producer(&agent, &user));
    }
}
