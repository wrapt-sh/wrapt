//! Proposals (C8): storage, submission, projected reads and human review.
mod acl;
mod activity;
mod attempt;
pub(crate) mod decide;
pub(crate) mod destination;
mod expire;
pub(crate) mod guards;
pub(crate) mod inbox;
pub(crate) mod project;
mod project_backfill;
pub(crate) mod read;
mod reconcile;
pub(crate) mod repo;
mod source;
mod submit;
#[allow(dead_code)]
pub(crate) mod transitions;

use crate::ShellDeps;
pub use acl::{REVIEW_ACL, review_acl_consumer};
pub(crate) use activity::ReviewActivity;
use async_trait::async_trait;
pub use expire::{expire_job, expire_schedule};
pub use project_backfill::{
    PROPOSAL_PROJECT_BACKFILL_KIND, ProposalProjectBackfill,
    project_backfill_job as proposal_project_backfill_job,
    project_backfill_schedule as proposal_project_backfill_schedule,
};
pub use reconcile::{reconcile_job, reconcile_schedule};
pub use source::review_registry_source;
use std::sync::Arc;
use wrapt_authz::{Action, Decision, Resource, decide};
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::principal::{Principal, PrincipalKind, ScopeLevel};
use wrapt_core::refs::{HumanKey, Prefix};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_graph::{Acl, ModuleGraph, PrefixSpec};
use wrapt_shell_api::*;

const PC: PrefixSpec = PrefixSpec {
    prefix: Prefix::new("PC"),
    module: "review",
    entity_type: "proposal",
    children: &[],
    autodetect: true,
    route: "/review/{key}",
    previous_owner: None,
};
/// The PC graph registration, on the shell schema and review authorization module.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: crate::SCHEMA,
        module: "review",
        prefixes: &[PC],
        namespaces: &[],
        link_kinds: &[],
    }
}
/// The proposal service other modules call before their own write transaction.
#[must_use]
pub fn proposal_service(deps: ShellDeps) -> Arc<dyn ProposalService> {
    deps.registry.bind_review_db(&deps.db);
    Arc::new(Store { deps })
}
#[derive(Clone)]
pub(crate) struct Store {
    pub(crate) deps: ShellDeps,
}
#[async_trait]
impl ProposalService for Store {
    async fn submit(&self, cx: &Ctx, draft: ProposalDraft) -> Result<Submitted, ShellError> {
        submit::submit(&self.deps, cx, draft).await
    }
    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        submit::gate(&self.deps, cx, draft).await
    }

    async fn get(&self, cx: &Ctx, key: &HumanKey) -> Result<Proposal, ShellError> {
        read::get(&self.deps, cx, &key.to_string())
            .await
            .map(|(p, _)| p)
    }
}
pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().agent.is_some()
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
}
pub(crate) fn source(cx: &Ctx, draft: Option<&str>) -> Result<String, ShellError> {
    match cx.actor() {
        Actor::Agent { agent, .. } => {
            let source = agent.reference.to_string();
            if draft.is_some_and(|s| s != source) {
                return Err(ShellError::Invalid(
                    "source_ref must match the credential".into(),
                ));
            }
            Ok(source)
        }
        // A service-tier plugin token (PL8): its proposals carry its own source, so it can
        // withdraw its own and nothing else.
        Actor::Integration { integration, .. } if integration.starts_with("plugin:") => {
            if draft.is_some_and(|s| s != integration) {
                return Err(ShellError::Invalid(
                    "source_ref must match the credential".into(),
                ));
            }
            Ok(integration.clone())
        }
        Actor::System { .. } => Ok(draft.unwrap_or("user").into()),
        _ => Ok("user".into()),
    }
}
pub(crate) fn require_write(p: &Principal) -> Result<(), ShellError> {
    if p.is_system() {
        return Ok(());
    }
    if let Some(scopes) = &p.scopes
        && !scopes.grants_module(
            "review".parse().map_err(crate::inbox::internal)?,
            ScopeLevel::Write,
        )
    {
        return Err(ShellError::Forbidden);
    }
    if (p.kind == PrincipalKind::Agent || p.agent.is_some()) && p.scopes.is_none() {
        return Err(ShellError::Forbidden);
    }
    Ok(())
}
pub(crate) fn require_target_write(
    p: &Principal,
    id: uuid::Uuid,
    module: &str,
    acl: &Acl,
) -> Result<(), ShellError> {
    match decide(
        p,
        Action::Write,
        &Resource {
            id,
            module,
            visibility: acl.visibility,
            acl_principals: &acl.principals,
            data_class: acl.data_class,
        },
    ) {
        Decision::Allow => Ok(()),
        Decision::NotFound => Err(ShellError::NotFound),
        Decision::Forbidden(_) => Err(ShellError::Forbidden),
    }
}
pub(crate) fn apply_error(error: ApplyError) -> ShellError {
    match error {
        ApplyError::Refused {
            code: ErrorCode::Forbidden,
            ..
        } => ShellError::Forbidden,
        ApplyError::Refused {
            code: ErrorCode::NotFound,
            ..
        } => ShellError::NotFound,
        ApplyError::Refused {
            code: ErrorCode::ProjectRequired,
            ..
        } => ShellError::ProjectRequired,
        ApplyError::Refused {
            code: ErrorCode::ProjectModuleDisabled,
            ..
        } => ShellError::ProjectModuleDisabled,
        ApplyError::Refused {
            code: ErrorCode::ProjectArchived,
            ..
        } => ShellError::ProjectArchived,
        ApplyError::Refused { message, .. } => ShellError::Invalid(message),
        ApplyError::Stale { current } => ShellError::Stale { current },
        ApplyError::Conflict { current } => ShellError::RevertConflict { current },
        ApplyError::Declined { message, .. } => ShellError::Conflict(message),
        ApplyError::Unsupported | ApplyError::Fenced => {
            ShellError::Conflict("handler refused the operation".into())
        }
        ApplyError::Unknown(message) => ShellError::Internal(message),
    }
}
