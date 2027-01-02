//! Who asks, and what they may see through the plugin.
//!
//! The plugin hands back a text that Wrapt sealed, so it cannot invent a caller. It can still name
//! anybody for its work without a request (`actor/resolve`), also an administrator who has never
//! heard of it. So a caller counts for one of three things:
//!
//! * **asking**: the person or agent sent the plugin a request themselves, minutes ago at most;
//! * **named**: the plugin, or a job of Wrapt, works for somebody who is not asking;
//! * **the plugin itself**: there is no caller, or it is one of Wrapt's own, or the plugin is
//!   switched off.
//!
//! Nobody sees more through a plugin than the administrator accepted for the plugin, and nobody
//! sees more than they see without it. The plugin itself is never `system`.
//!
//! A caller who came through other plugins has the rights that all of them have in common. Every
//! question asks again whether each of them is still there, on, and allowed to
//! ([`Services::along`]), and so does the renewal of a text, which also asks the session, token or
//! account of whoever it began with. A service account without its token ends at once, since
//! nobody could say later whether it is still good.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use wrapt_core::principal::{
    DataClass, DataClassSet, PolicyMode, Principal, PrincipalKind, ProjectSet, SYSTEM_USER_ID,
    Scope, ScopeLevel, ScopeSet, WritePolicies,
};
use wrapt_core::refs::Prefix;
use wrapt_core::time::Timestamp;
use wrapt_core::{Actor, Ctx, ErrorCode};
use wrapt_identity::PluginAccountSpec;
use wrapt_plugin_link::Caller;
use wrapt_plugin_sdk::manifest::Manifest;

use super::offered::Needs;
use super::{Refused, Services};

/// The most plugins one call goes through. Enough for a plugin that builds on a plugin that builds
/// on another, and plugins that ask each other in a circle come to an end.
pub(super) const MOST_PLUGINS: usize = 4;

/// What an administrator accepted for a plugin.
#[derive(Debug)]
pub(super) struct Accepted {
    pub plugin: String,
    /// The first part of its names, and the module of its records.
    pub module: String,
    /// Of its records.
    pub prefixes: Vec<Prefix>,
    scopes: BTreeSet<String>,
    classes: DataClassSet,
    /// The settings of the plugin's own.
    pub settings: Vec<String>,
    /// The contracts of other plugins it may call.
    pub contracts: BTreeMap<String, u32>,
}

impl Accepted {
    pub(super) fn of(manifest: &Manifest) -> Self {
        let module = manifest.namespace();
        let permissions = &manifest.permissions;
        let mut scopes: BTreeSet<String> = permissions.scopes.iter().cloned().collect();
        // What it stores is its own anyway.
        scopes.insert(format!("{module}:write"));
        let classes = permissions.data_classes.iter();
        let mut classes: DataClassSet = classes.filter_map(|c| c.parse().ok()).collect();
        classes.remove(DataClass::Secrets);
        Self {
            plugin: manifest.plugin.id.clone(),
            module,
            prefixes: manifest
                .key_prefixes()
                .iter()
                .filter_map(|p| Prefix::try_new(p).ok())
                .collect(),
            scopes,
            classes,
            settings: permissions.settings.clone(),
            contracts: manifest.uses.contracts.clone(),
        }
    }

    pub(super) fn allows(&self, needs: Needs) -> Result<(), Refused> {
        let Needs::Scope(scope) = needs else {
            return Ok(());
        };
        let wider = scope.replace(":read", ":write");
        if self.scopes.contains(scope) || self.scopes.contains(&wider) {
            return Ok(());
        }
        Err(Refused::new(
            ErrorCode::Forbidden,
            format!(
                "This needs the permission {scope}, which the plugin's manifest does not ask for."
            ),
        ))
    }

    /// Whether `name`, such as `tasks.assigned`, is one of the plugin's own.
    pub(super) fn owns(&self, name: &str) -> bool {
        name.split_once('.')
            .is_some_and(|(first, _)| first == self.module)
    }

    /// How the plugin's own work is written down.
    fn actor(&self, for_whom: wrapt_core::id::UserId) -> Actor {
        Actor::Integration {
            user_id: for_whom,
            integration: format!("plugin:{}", self.plugin),
        }
    }

    fn module_scopes(&self) -> impl Iterator<Item = Scope> + '_ {
        // `people:read` and its like are no scopes of a principal: they only open paths.
        let scopes = self.scopes.iter().filter_map(|s| s.parse().ok());
        scopes.filter(|s| matches!(s, Scope::Module { .. }))
    }

    fn is_off(&self, module: &str) -> bool {
        module == self.module || module == self.plugin
    }

    /// The scopes that both the plugin and `held` have. Without `held` it is somebody who has
    /// them all.
    fn narrowed(&self, held: Option<&ScopeSet>, classes: DataClassSet) -> ScopeSet {
        in_both(self.module_scopes(), held, classes)
    }
}

pub(super) fn way_ends(way: &[String]) -> Refused {
    let detail = format!(
        "A call goes through {MOST_PLUGINS} plugins at most, and this one came through {}.",
        way.join(", ")
    );
    Refused::new(ErrorCode::Forbidden, detail)
}

/// `scopes` as far as `held` has them too, with the data classes `classes`. Without `held` it is
/// somebody who has them all.
fn in_both(
    scopes: impl Iterator<Item = Scope>,
    held: Option<&ScopeSet>,
    classes: DataClassSet,
) -> ScopeSet {
    let levels = [ScopeLevel::Admin, ScopeLevel::Write, ScopeLevel::Read];
    let both = scopes.filter_map(|scope| {
        let (Scope::Module { module, level }, Some(held)) = (scope, held) else {
            return Some(scope);
        };
        let mut lower = levels.into_iter().filter(|l| *l <= level);
        let level = lower.find(|l| held.grants_module(module, *l))?;
        Some(Scope::Module { module, level })
    });
    let projects = held.into_iter().flat_map(ScopeSet::iter);
    let projects = projects.filter(|s| matches!(s, Scope::Project(_))).copied();
    both.chain(classes.iter().map(Scope::DataClass))
        .chain(projects)
        .collect()
}

/// `now`, without what `before` did not have: a renewed caller gets nothing back that was taken
/// from it on its way, also when a plugin on the way may do more since.
pub(super) fn no_more_than(now: Principal, before: &Principal) -> Principal {
    let classes = now.data_classes.intersection(before.data_classes);
    let scopes = now.scopes.iter().flat_map(ScopeSet::iter).copied();
    let scopes = scopes.filter(|s| matches!(s, Scope::Module { .. }));
    let scopes = in_both(scopes, before.scopes.as_ref(), classes);
    // A caller from before projects were isolated says nothing about them.
    let projects = if before.projects.is_scoped() {
        now.projects.intersect(&before.projects)
    } else {
        now.projects.clone()
    };
    now.with_data_classes(classes)
        .with_scopes(scopes)
        .with_projects(projects)
}

/// Whether this is work of the first plugin on the way itself, which has no credential. Somebody
/// else's service account that came through that plugin can look the same in its principal. But it
/// was not the plugin that acted.
pub(super) fn is_own_work(caller: &Caller) -> bool {
    let who = &*caller.principal;
    let Actor::Integration { integration, .. } = &caller.actor else {
        return false;
    };
    let plugin = integration.strip_prefix("plugin:");
    who.kind == PrincipalKind::ServiceAccount
        && caller.credential.is_none()
        && who.came_through.first() == who.plugin_id.as_ref()
        // What a plugin further on writes for it carries the name of that one.
        && plugin.is_some_and(|id| who.came_through.iter().any(|p| p == id))
}

/// See the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    Asking,
    Named,
    Itself,
}

/// Who asks.
pub(super) struct Asker {
    pub standing: Standing,
    /// The caller with the rights they have through the plugin.
    pub caller: Caller,
    /// The rights of a caller who is asking, without the plugin.
    own: Option<Arc<Principal>>,
}

impl Asker {
    pub(super) async fn of(
        services: &Services,
        accepted: &Accepted,
        caller: Option<Caller>,
        now: Timestamp,
    ) -> Result<Self, Refused> {
        // A plugin that is switched off still runs for a while, to export or erase what it stores.
        // It does that as itself, whoever it names.
        let off = services
            .program(&accepted.plugin)
            .is_some_and(|p| !p.enabled);
        // Wrapt's own work, which the plugin does a part of, counts as the plugin's.
        if off || caller.as_ref().is_none_or(|c| c.principal.is_system()) {
            let principal = services.account_of(accepted).await?;
            let cx = Ctx::system("plugins.asks", services.clock.clone());
            let base = caller.unwrap_or_else(|| Caller::of(&cx));
            return Ok(Self {
                standing: Standing::Itself,
                caller: Caller {
                    principal: Arc::new(principal),
                    actor: accepted.actor(SYSTEM_USER_ID),
                    credential: None,
                    asked_at: None,
                    ..base
                },
                own: None,
            });
        }
        let Some(caller) = caller else {
            return Err(Refused::new(
                ErrorCode::Unauthenticated,
                "There is no caller.",
            ));
        };
        if caller.principal.kind == PrincipalKind::ServiceAccount
            && caller.credential.is_none()
            && !is_own_work(&caller)
        {
            return Err(Refused::new(
                ErrorCode::Forbidden,
                "A service account counts only with its token.",
            ));
        }
        let asking = caller.is_asking(now);
        // The text is some seconds old. The plugins it came through may have been switched off or
        // narrowed since.
        let own = services.along(&caller.principal).await?.ok_or_else(|| {
            let way = caller.principal.came_through.join(", ");
            let detail = format!("The caller came through {way}, and not all of them are on now.");
            Refused::new(ErrorCode::Forbidden, detail)
        })?;
        let own = Arc::new(own);
        let principal = services.through(accepted, &own).await?;
        Ok(Self {
            standing: if asking {
                Standing::Asking
            } else {
                Standing::Named
            },
            caller: Caller {
                principal: Arc::new(principal),
                asked_at: caller.asked_at.filter(|_| asking),
                ..caller
            },
            own: asking.then_some(own),
        })
    }

    /// The context for a service.
    pub(super) fn cx(&self, services: &Services) -> Result<Ctx, Refused> {
        self.cx_as(services, self.caller.principal.clone())
    }

    fn cx_as(&self, services: &Services, principal: Arc<Principal>) -> Result<Ctx, Refused> {
        let caller = Caller {
            principal,
            ..self.caller.clone()
        };
        let cx = caller.ctx(services.clock.clone());
        cx.map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))
    }

    /// The context for titles. Whoever is asking sees the titles they see everywhere in Wrapt, also
    /// of modules that the plugin has no permission for: a list of tasks shows the names of the
    /// notes linked to them. Data classes and projects are limited as always.
    pub(super) fn cx_for_titles(&self, services: &Services) -> Result<Ctx, Refused> {
        self.cx_as(services, self.with_own_scopes())
    }

    fn with_own_scopes(&self) -> Arc<Principal> {
        let mut principal = (*self.caller.principal).clone();
        if let Some(own) = &self.own {
            principal.scopes.clone_from(&own.scopes);
        }
        Arc::new(principal)
    }

    /// The agent that is asking as it reached the plugin, with its own scopes and the way it had
    /// come. If the plugin were on that way, the next question for this agent would be cut to the
    /// plugin again. Its policies are its own here as everywhere, so a change that needs a review
    /// waits for one. Data classes and projects are limited as always.
    fn as_it_came(&self) -> Arc<Principal> {
        let mut principal = (*self.with_own_scopes()).clone();
        if let Some(own) = &self.own {
            principal.came_through.clone_from(&own.came_through);
            principal.plugin_id.clone_from(&own.plugin_id);
        }
        Arc::new(principal)
    }

    /// The projects that exist for the caller. Whoever is asking hears of their own also where the
    /// plugin is off, and then that it is off there.
    pub(super) fn projects(&self) -> &ProjectSet {
        let own = self.own.as_ref().unwrap_or(&self.caller.principal);
        &own.projects
    }

    /// The caller of something that other people will see, such as a proposal: it names the plugin
    /// beside the person, unless an agent is asking right now, whose work it then is. The agent's
    /// proposal comes from its thread or run, which the plugin may have no permission for, and is
    /// applied with the rights it was filed with: so the agent keeps its scopes, as in the call
    /// that reached the plugin.
    pub(super) fn cx_for_writing(
        &self,
        services: &Services,
        accepted: &Accepted,
    ) -> Result<Ctx, Refused> {
        let mut caller = self.caller.clone();
        let asks = self.standing == Standing::Asking;
        if !(asks && matches!(caller.actor, Actor::Agent { .. })) {
            caller.actor = accepted.actor(caller.principal.user_id);
            let mut principal = (*caller.principal).clone();
            if let Some(agent) = &mut principal.agent {
                // What an agent may do without a review is for the agent, not for a plugin that
                // names it. What it may not do at all stays so.
                let denied = agent
                    .policies
                    .iter()
                    .filter(|(_, m)| **m == PolicyMode::Deny);
                agent.policies = denied.fold(WritePolicies::new(), |kept, (scope, mode)| {
                    kept.with(*scope, *mode)
                });
            }
            caller.principal = Arc::new(principal);
        } else {
            caller.principal = self.as_it_came();
        }
        let cx = caller.ctx(services.clock.clone());
        cx.map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))
    }
}

impl Services {
    /// The plugin as a caller of its own.
    pub(super) async fn account_of(&self, accepted: &Accepted) -> Result<Principal, Refused> {
        let spec = PluginAccountSpec {
            plugin_id: accepted.plugin.clone(),
            scopes: accepted.module_scopes().collect(),
            data_classes: accepted.classes.iter().collect(),
            projects: self.projects_of(accepted).await?.unwrap_or_default(),
        };
        let account = self.identity.plugin_accounts().principal_for(&spec).await;
        let account = account.map_err(|error| {
            tracing::error!(%error, "a plugin's own rights cannot be read");
            Refused::new(
                ErrorCode::ServiceUnavailable,
                "The rights of the plugin cannot be read.",
            )
        })?;
        Ok(account.through_plugin(accepted.plugin.clone()))
    }

    /// The projects where the plugin is on; `None` while projects are not isolated.
    async fn projects_of(&self, accepted: &Accepted) -> Result<Option<Vec<uuid::Uuid>>, Refused> {
        let names = [accepted.module.as_str(), accepted.plugin.as_str()];
        self.projects.where_on(&names).await.map_err(|error| {
            tracing::error!(%error, "the projects of a plugin cannot be read");
            Refused::new(
                ErrorCode::ServiceUnavailable,
                "The projects cannot be read.",
            )
        })
    }

    /// `principal` after the way it came, as that is now: every plugin on it is there and on, and
    /// lets through what an administrator accepts for it at this moment. `None`: one is not.
    pub(super) async fn along(&self, principal: &Principal) -> Result<Option<Principal>, Refused> {
        let mut now = principal.clone();
        for id in std::mem::take(&mut now.came_through) {
            let Some(plugin) = self.program(&id).filter(|offer| offer.enabled) else {
                return Ok(None);
            };
            now = self.through(&Accepted::of(&plugin.manifest), &now).await?;
        }
        Ok(Some(now))
    }

    /// `principal` as the plugin may use it: what both may do.
    pub(super) async fn through(
        &self,
        accepted: &Accepted,
        principal: &Principal,
    ) -> Result<Principal, Refused> {
        let through = principal.clone().through_plugin(accepted.plugin.clone());
        if through.came_through.len() > MOST_PLUGINS {
            return Err(way_ends(&principal.came_through));
        }
        let classes = wrapt_authz::effective_classes(principal).intersection(accepted.classes);
        let scopes = accepted.narrowed(principal.scopes.as_ref(), classes);
        let off = |p: &uuid::Uuid| {
            let mut pairs = principal.modules_off.iter();
            pairs.any(|o| o.project == *p && accepted.is_off(&o.module))
        };
        let projects = match &principal.projects {
            ProjectSet::List(ids) => ProjectSet::list(ids.iter().copied().filter(|p| !off(p))),
            // Somebody who reaches everything reaches it as a list when the plugin is off anywhere.
            ProjectSet::All => match self.projects_of(accepted).await? {
                Some(on) => ProjectSet::list(on),
                None => ProjectSet::Unscoped,
            },
            ProjectSet::Unscoped => ProjectSet::Unscoped,
        };
        Ok(through
            .with_data_classes(classes)
            .with_scopes(scopes)
            .with_projects(projects))
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::id::{GrantId, UserId};
    use wrapt_core::principal::{AgentScope, PolicyKey, PrincipalKind, Role};

    use super::*;

    fn maya(scopes: &[&str], classes: &[DataClass], projects: ProjectSet) -> Principal {
        let user = UserId::from_uuid(uuid::Uuid::from_u128(1));
        let all = scopes.iter().map(|s| s.parse().unwrap());
        let all = all.chain(classes.iter().copied().map(Scope::DataClass));
        Principal::new(user, Role::Admin, PrincipalKind::Session)
            .with_scopes(all.collect())
            .with_data_classes(classes.iter().copied().collect())
            .with_projects(projects)
    }

    #[test]
    fn the_proposal_of_an_agent_has_its_scopes_and_policies_and_no_more_projects() {
        let [here, there] = [2, 3].map(uuid::Uuid::from_u128);
        let now: Timestamp = "2027-01-01T12:00:00Z".parse().unwrap();
        let thread = "TH-1".parse().unwrap();
        let mut agent = AgentScope::new(GrantId::new(), thread, now);
        agent.policies = WritePolicies::new().with(PolicyKey::Any, PolicyMode::Review);
        let all = [DataClass::CrmPii, DataClass::Revenue];
        let mut own = maya(
            &["tasks:write", "threads:read"],
            &all,
            ProjectSet::list([here, there]),
        );
        own.kind = PrincipalKind::Agent;
        own.agent = Some(agent);
        // Another plugin asked ours for it.
        let own = own.through_plugin("acme-sync");
        let through = own
            .clone()
            .through_plugin("tasks")
            .with_scopes(
                maya(&["tasks:write"], &[], ProjectSet::Unscoped)
                    .scopes
                    .unwrap(),
            )
            .with_data_classes([DataClass::CrmPii].into_iter().collect())
            .with_projects(ProjectSet::list([here]));
        let clock = wrapt_core::time::ManualClock::new(now);
        let cx = Ctx::system("test", Arc::new(clock));
        let asker = Asker {
            standing: Standing::Asking,
            caller: Caller {
                principal: Arc::new(through.clone()),
                ..Caller::of(&cx)
            },
            own: Some(Arc::new(own.clone())),
        };
        let filed = asker.as_it_came();
        assert_eq!(filed.came_through, ["acme-sync"]);
        assert_eq!(filed.scopes, own.scopes);
        assert_eq!(filed.agent, own.agent);
        assert_eq!(filed.data_classes, through.data_classes);
        assert_eq!(filed.projects, through.projects);
    }

    #[test]
    fn what_was_taken_away_on_the_way_stays_away() {
        let [here, there] = [2, 3].map(uuid::Uuid::from_u128);
        let now = maya(
            &["tasks:write", "notes:read"],
            &[DataClass::CrmPii, DataClass::Revenue],
            ProjectSet::list([here, there]),
        );
        let before = maya(
            &["tasks:read", "crm:read"],
            &[DataClass::CrmPii],
            ProjectSet::list([there]),
        );
        let both = no_more_than(now.clone(), &before);
        let expected = maya(
            &["tasks:read"],
            &[DataClass::CrmPii],
            ProjectSet::list([there]),
        );
        assert_eq!(both, expected);

        // Projects were isolated since: that limit is new and holds.
        let before = Principal {
            projects: ProjectSet::Unscoped,
            ..before
        };
        assert_eq!(no_more_than(now.clone(), &before).projects, now.projects);
        // And the other way round.
        let open = now.clone().with_projects(ProjectSet::Unscoped);
        assert_eq!(no_more_than(open, &now).projects, ProjectSet::Unscoped);
    }
}
