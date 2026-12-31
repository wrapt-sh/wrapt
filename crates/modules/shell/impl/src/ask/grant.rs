//! The per-turn worker grant (ADR-0129 decision 2): issued by the person's own session, for the
//! person, in an identity transaction of its own; rebuilt into the agent's `Ctx` before every step;
//! revoked when the turn ends.

use std::collections::BTreeSet;

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::effective_classes;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{DataClass, Principal, SYSTEM_USER_ID, Scope};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_identity::{Binding, IdentityError, NewAgentGrant};
use wrapt_jobs::ActorRejection;
use wrapt_mcp_api::Toolset;
use wrapt_plugins_api::ModuleProbe;

use super::route::ASK_CLASSES;
use super::{AskDeps, AskError};

/// The toolsets every Ask grant lists besides the modules': the core tools and the shell's own.
const SHELL_TOOLSETS: [&str; 4] = ["core", "inbox", "review", "comments"];

/// The scopes the core and shell tools need (`search.query`, `links.list`, the Inbox, the review
/// queue and comments).
const CORE_SCOPES: [&str; 5] = [
    "search:read",
    "links:read",
    "inbox:read",
    "review:read",
    "comments:read",
];

/// The subject of an Ask's grants: `ask:<uuid>`, an external ref (ADR-0008).
pub(crate) fn subject(ask: Uuid) -> Result<Ref, AskError> {
    ExternalRef::new(AgentKind::ASK_NAMESPACE, &ask.to_string())
        .map(Ref::External)
        .map_err(AskError::internal)
}

/// Whether module `m` is switched off in `project` for `principal` (ADR-0112).
fn off_in(principal: &Principal, project: Uuid, m: &str) -> bool {
    principal
        .modules_off
        .iter()
        .any(|off| off.project == project && off.module == m)
}

/// The toolsets of a turn's grant: `core`, `inbox`, `review`, `comments`, and every other
/// first-party read toolset whose module is on in the project; never `internet`, a write toolset
/// or a plugin toolset. The exact tool list names each as `toolset:<id>`, which admits only its read tools.
/// `modules` leaves out what this server does not have or an administrator has disabled.
pub(crate) fn toolsets(
    principal: &Principal,
    project: Uuid,
    modules: &dyn ModuleProbe,
) -> Vec<String> {
    let mut out: BTreeSet<String> = SHELL_TOOLSETS.iter().map(|t| (*t).to_owned()).collect();
    for id in wrapt_core::agent::TOOLSET_IDS {
        let Some(toolset) = Toolset::parse(id) else {
            continue;
        };
        // Only read toolsets: a write toolset (and `campaigns-partners`, which holds only
        // writes) would admit nothing through the exact list anyway.
        if toolset.is_write() || *id == "campaigns-partners" {
            continue;
        }
        match toolset.module() {
            None | Some("internet") => {}
            Some(m) if off_in(principal, project, m) || !modules.enabled(m) => {}
            Some(_) => {
                out.insert((*id).to_owned());
            }
        }
    }
    out.remove("internet");
    out.into_iter().collect()
}

/// The scopes of a turn's grant: the core and shell read scopes, and `<module>:read` for each
/// module of [`toolsets`] whose read scope the person holds.
pub(crate) fn scopes(principal: &Principal, toolsets: &[String]) -> Vec<Scope> {
    let mut wanted: BTreeSet<String> = CORE_SCOPES.iter().map(|s| (*s).to_owned()).collect();
    for id in toolsets {
        if let Some(m) = Toolset::parse(id).and_then(Toolset::module) {
            wanted.insert(format!("{m}:read"));
        }
    }
    wanted
        .into_iter()
        .filter_map(|s| s.parse::<Scope>().ok())
        .filter(|scope| match (&principal.scopes, scope) {
            (None, _) => true,
            (Some(held), Scope::Module { module, level }) => held.grants_module(*module, *level),
            (Some(_), _) => false,
        })
        .collect()
}

/// The classes of a turn: the person's own effective classes within the route's four.
pub(crate) fn classes(principal: &Principal) -> Vec<DataClass> {
    let held = effective_classes(principal);
    ASK_CLASSES
        .iter()
        .copied()
        .filter(|c| held.contains(*c))
        .collect()
}

/// What a refused issue means for the caller.
fn refused(error: IdentityError) -> AskError {
    match error {
        IdentityError::Conflict(_) => AskError::Forbidden(Some("agents_frozen")),
        IdentityError::OnboardingRequired => AskError::Forbidden(Some("onboarding_required")),
        IdentityError::Forbidden(_) | IdentityError::NotFound => AskError::Forbidden(None),
        other => AskError::internal(other),
    }
}

/// Issues the grant of one turn as the person's session `session`, in an identity transaction of
/// its own. `expires_at` is the turn's wall clock plus the grace.
pub(crate) async fn issue(
    deps: &AskDeps,
    session: &Ctx,
    ask: Uuid,
    project: Uuid,
    expires_at: Timestamp,
) -> Result<(GrantId, Vec<DataClass>), AskError> {
    let principal = session.principal();
    let toolsets = toolsets(principal, project, deps.shell.modules.as_ref());
    let tools: Vec<String> = toolsets.iter().map(|t| format!("toolset:{t}")).collect();
    let classes = classes(principal);
    let new = NewAgentGrant {
        on_behalf_of: principal.user_id,
        subject: subject(ask)?,
        scopes: scopes(principal, &toolsets),
        data_classes: classes.clone(),
        resource_limit: None,
        toolsets,
        tools: Some(tools),
        policies: json!({"*": {"mode": "deny"}}),
        binding: Binding::Worker,
        sandbox_id: None,
        expires_at,
        project_id: Some(project),
    };
    let identity = &deps.shell.identity;
    let mut tx = Tx::begin(&deps.shell.db, wrapt_identity::SCHEMA, session).await?;
    match identity.agent_grants().issue(&mut tx, session, new).await {
        Ok(grant) => {
            tx.commit().await?;
            Ok((grant.id, classes))
        }
        Err(error) => {
            let _ = tx.rollback().await;
            Err(refused(error))
        }
    }
}

/// Revokes a turn's grant; a revoked or missing grant is fine. Failures are logged: the grant
/// expires within 180 s anyway.
pub(crate) async fn revoke(deps: &AskDeps, grant: GrantId, reason: &str) {
    let cx = system(deps, None);
    if let Err(error) = deps
        .shell
        .identity
        .agent_grants()
        .revoke(&cx, grant, reason)
        .await
        && !matches!(error, IdentityError::NotFound)
    {
        tracing::warn!(%error, "ask: the turn's grant could not be revoked");
    }
}

/// The platform's context for a turn, with the turn's own deadline.
pub(crate) fn system(deps: &AskDeps, deadline: Option<Timestamp>) -> Ctx {
    let builder = Ctx::builder(
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "shell.ask".to_owned(),
        },
        Principal::system(),
        deps.shell.clock.clone(),
    );
    match deadline {
        Some(at) => builder.deadline(at),
        None => builder,
    }
    .build()
    .unwrap_or_else(|_| Ctx::system("shell.ask", deps.shell.clock.clone()))
}

/// Why the agent's context could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lost {
    /// The grant is revoked, expired or frozen, or the person became inactive.
    Access,
    /// The check itself failed (a database error).
    Unavailable,
}

/// The agent's context, rebuilt from the live grant (never cached): `system` carries the turn's
/// deadline, which the context keeps.
pub(crate) async fn agent_cx(deps: &AskDeps, system: &Ctx, grant: GrantId) -> Result<Ctx, Lost> {
    deps.shell
        .identity
        .worker_context(system, grant)
        .await
        .map_err(|rejection| match rejection {
            ActorRejection::GrantRevoked | ActorRejection::Inactive => Lost::Access,
            ActorRejection::Unavailable(_) => Lost::Unavailable,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{ModuleOff, PrincipalKind, Role};

    fn person() -> Principal {
        Principal::new(
            UserId::from_uuid(Uuid::from_u128(7)),
            Role::Member,
            PrincipalKind::Session,
        )
    }

    #[test]
    fn the_toolsets_are_the_read_side_of_every_first_party_module_never_internet() {
        let project = Uuid::from_u128(1);
        let mut p = person();
        p.modules_off = vec![ModuleOff {
            module: "crm".to_owned(),
            project,
        }];
        let got = toolsets(&p, project, &Without(&[]));
        for t in ["core", "inbox", "review", "comments", "tasks", "meetings"] {
            assert!(got.contains(&t.to_owned()), "{t} in {got:?}");
        }
        assert!(!got.iter().any(|t| t == "internet"), "{got:?}");
        assert!(!got.iter().any(|t| t.starts_with("crm")), "{got:?}");
        assert!(!got.iter().any(|t| t.ends_with("-write")), "{got:?}");
        assert!(!got.contains(&"campaigns-partners".to_owned()), "{got:?}");
        // Another project's switch does not matter.
        let other = toolsets(&p, Uuid::from_u128(2), &Without(&[]));
        assert!(other.contains(&"crm".to_owned()));
        let s: Vec<String> = scopes(&p, &got).iter().map(ToString::to_string).collect();
        assert!(s.contains(&"tasks:read".to_owned()) && s.contains(&"search:read".to_owned()));
        assert!(!s.iter().any(|s| s.ends_with(":write")), "{s:?}");
        assert!(!s.iter().any(|s| s.starts_with("internet")), "{s:?}");
    }

    /// The modules but these are on.
    struct Without(&'static [&'static str]);

    impl ModuleProbe for Without {
        fn enabled(&self, module: &str) -> bool {
            !self.0.contains(&module)
        }
    }

    #[test]
    fn a_plugin_that_is_not_there_is_in_no_grant() {
        let project = Uuid::from_u128(1);
        let got = toolsets(&person(), project, &Without(&["tasks", "crm"]));
        for t in ["tasks", "crm"] {
            assert!(!got.contains(&t.to_owned()), "{got:?}");
        }
        assert!(got.contains(&"threads".to_owned()), "{got:?}");
        let s: Vec<String> = scopes(&person(), &got)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(!s.iter().any(|s| s.starts_with("tasks:")), "{s:?}");
    }

    #[test]
    fn the_classes_are_the_persons_within_the_four_never_secrets() {
        use wrapt_core::principal::DataClassSet;
        let p = person().with_data_classes(
            [DataClass::Revenue, DataClass::Secrets]
                .into_iter()
                .collect::<DataClassSet>(),
        );
        assert_eq!(classes(&p), [DataClass::Revenue]);
        assert!(classes(&person()).is_empty());
    }

    #[test]
    fn the_subject_is_an_ask_ref() {
        let ask = Uuid::from_u128(42);
        let r = subject(ask).unwrap();
        assert_eq!(AgentKind::of_subject(&r), AgentKind::Ask);
        assert_eq!(r.to_string(), format!("ask:{ask}"));
    }
}
