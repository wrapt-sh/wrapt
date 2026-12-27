//! Who may ask, whether Ask is available, and the read checks (ADR-0129 decisions 1, 5 and 9).

use std::collections::BTreeSet;

use serde::Serialize;
use utoipa::ToSchema;
use wrapt_ai_api::{AiService, RouteStatus};
use wrapt_authz::{Decision, Reason, effective_classes};
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_db::Tx;

use super::route::ASK_ROUTE;
use super::store::AskRow;
use super::{AskDeps, AskError, sources};

/// Whether the person may use Ask here (`Bootstrap.ask`, PRD-00 SHL-FR-148).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct AskAvailability {
    /// Whether the Ask mode, ⌘J and the ⌘K row are shown.
    pub available: bool,
    /// Why not: `guest`, `not_a_session`, `not_configured` or `disabled`; `null` when available.
    #[schema(required = true)]
    pub reason: Option<String>,
}

/// The authorization rule of the ask routes: members and admins through a browser session only.
/// A guest, a personal access token, an agent and a plugin token are refused (`403`).
#[must_use]
pub fn ask_decision(p: &Principal) -> Decision {
    let session = p.kind == PrincipalKind::Session && p.agent.is_none() && p.plugin_id.is_none();
    if !session {
        return Decision::Forbidden(Reason::Scope);
    }
    if p.role == Role::Guest {
        return Decision::Forbidden(Reason::Role);
    }
    Decision::Allow
}

/// Whether `principal` may ask now, given the `shell.ask` route's status (ADR-0129 decision 9).
#[must_use]
pub fn ask_availability(principal: &Principal, ai: &dyn AiService) -> AskAvailability {
    let reason = match ask_decision(principal) {
        Decision::Forbidden(Reason::Role) => Some("guest"),
        Decision::Forbidden(_) | Decision::NotFound => Some("not_a_session"),
        Decision::Allow => match ai.route_status(ASK_ROUTE.id) {
            RouteStatus::Ready => None,
            RouteStatus::NotConfigured => Some("not_configured"),
            RouteStatus::Disabled => Some("disabled"),
        },
    };
    AskAvailability {
        available: reason.is_none(),
        reason: reason.map(str::to_owned),
    }
}

/// Refuses any caller but a member's or an admin's browser session (`403`).
pub(crate) fn require_asker(cx: &Ctx) -> Result<(), AskError> {
    if cx.actor().kind() == ActorKind::Agent {
        return Err(AskError::Forbidden(None));
    }
    match ask_decision(cx.principal()) {
        Decision::Allow => Ok(()),
        _ => Err(AskError::Forbidden(None)),
    }
}

/// Refuses a new turn while the route cannot answer (`503`).
pub(crate) fn require_route(deps: &AskDeps) -> Result<(), AskError> {
    match deps.ai.route_status(ASK_ROUTE.id) {
        RouteStatus::Ready => Ok(()),
        RouteStatus::NotConfigured => Err(AskError::Unavailable("not_configured")),
        RouteStatus::Disabled => Err(AskError::Unavailable("disabled")),
    }
}

/// The classes in `names`, ignoring unknown text.
pub(crate) fn parse_classes(names: &[String]) -> Vec<DataClass> {
    names.iter().filter_map(|c| c.parse().ok()).collect()
}

/// Whether `viewer` may no longer read the answers of `ask` (ADR-0129 decision 5, "Every read
/// re-checks access"): the project is out of reach, a class the transcript has seen is no longer
/// held, or a source is no longer visible.
pub(crate) async fn withheld(
    deps: &AskDeps,
    tx: &mut Tx,
    viewer: &Principal,
    ask: &AskRow,
) -> Result<bool, AskError> {
    if !viewer.projects.contains(ask.project_id) {
        return Ok(true);
    }
    let held = effective_classes(viewer);
    if parse_classes(&ask.classes_seen)
        .iter()
        .any(|c| !held.contains(*c))
    {
        return Ok(true);
    }
    let visible = sources::all_visible(&deps.shell.graph, tx, viewer, &ask.sources).await?;
    Ok(!visible)
}

/// The context refs of a new turn: each must resolve for the person, within the ask's project.
/// An unknown and an invisible ref get the same `422` at `/context/<i>`.
pub(crate) async fn check_context(
    deps: &AskDeps,
    tx: &mut Tx,
    viewer: &Principal,
    project: uuid::Uuid,
    context: &[String],
) -> Result<Vec<String>, AskError> {
    use wrapt_core::FieldError;
    use wrapt_core::refs::Ref;
    use wrapt_graph::ResolveState;
    let mut errors = Vec::new();
    let mut parsed = Vec::new();
    for (i, text) in context.iter().enumerate() {
        match text.trim().parse::<Ref>() {
            Ok(r) => parsed.push((i, r)),
            Err(_) => errors.push(FieldError::new(
                format!("/context/{i}"),
                "invalid_ref",
                "not a reference",
            )),
        }
    }
    let refs: Vec<Ref> = parsed.iter().map(|(_, r)| r.clone()).collect();
    let resolved = if refs.is_empty() {
        Vec::new()
    } else {
        deps.shell.graph.resolve(tx, viewer, &refs).await?
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for ((i, _), res) in parsed.iter().zip(resolved) {
        let full = matches!(
            res.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        );
        let in_project = res.project_id.is_none_or(|p| p == project);
        if full && in_project {
            let key = sources::canonical(&res.reference);
            if seen.insert(key.clone()) {
                out.push(key);
            }
        } else {
            errors.push(FieldError::new(
                format!("/context/{i}"),
                "unavailable",
                "this reference is not available in the project",
            ));
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(AskError::Invalid(errors))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::id::UserId;

    fn p(role: Role, kind: PrincipalKind) -> Principal {
        Principal::new(UserId::from_uuid(uuid::Uuid::from_u128(3)), role, kind)
    }

    #[test]
    fn only_member_and_admin_sessions_may_ask() {
        assert_eq!(
            ask_decision(&p(Role::Member, PrincipalKind::Session)),
            Decision::Allow
        );
        assert_eq!(
            ask_decision(&p(Role::Admin, PrincipalKind::Session)),
            Decision::Allow
        );
        assert!(matches!(
            ask_decision(&p(Role::Guest, PrincipalKind::Session)),
            Decision::Forbidden(Reason::Role)
        ));
        for kind in [
            PrincipalKind::Pat,
            PrincipalKind::Agent,
            PrincipalKind::ServiceAccount,
            PrincipalKind::Ticket,
        ] {
            assert!(matches!(
                ask_decision(&p(Role::Member, kind)),
                Decision::Forbidden(_)
            ));
        }
        let plugin = p(Role::Member, PrincipalKind::Session).with_plugin("acme-sync");
        assert!(matches!(ask_decision(&plugin), Decision::Forbidden(_)));
    }
}
