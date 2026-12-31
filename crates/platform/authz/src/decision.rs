//! Actions, resources and the decision order (ADR-0009, plan D3).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::principal::{
    DataClass, DataClassSet, Opener, Principal, PrincipalKind, ProjectScope, ResourceLimit, Role,
    ScopeLevel, scope_sources,
};

/// A base action. Module actions declare one as their base ([`ModuleAction`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// See the content.
    Read,
    /// Add a comment.
    Comment,
    /// Change the entity.
    Write,
    /// Delete the entity.
    Delete,
    /// Change who can see it.
    Share,
    /// Administer the entity or module.
    Admin,
}

impl Action {
    /// Every action, weakest first.
    pub const ALL: &'static [Self] = &[
        Self::Read,
        Self::Comment,
        Self::Write,
        Self::Delete,
        Self::Share,
        Self::Admin,
    ];

    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Comment => "comment",
            Self::Write => "write",
            Self::Delete => "delete",
            Self::Share => "share",
            Self::Admin => "admin",
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The text is not an [`Action`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown action `{0}`")]
pub struct ParseActionError(pub String);

impl FromStr for Action {
    type Err = ParseActionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|a| a.as_str() == s)
            .ok_or_else(|| ParseActionError(s.to_owned()))
    }
}

/// An action a module declares in its `-api` crate: decided by its base action plus the module's
/// own rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModuleAction {
    /// The declaring module.
    pub module: &'static str,
    /// The action's name, e.g. `archive`.
    pub name: &'static str,
    /// The base action it is decided by.
    pub base: Action,
}

/// Who can see an entity exist (`graph.entity.visibility`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Every member of the organisation (guests need an ACL entry).
    Org,
    /// Only the principals in the ACL.
    Restricted,
}

impl Visibility {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Org => "org",
            Self::Restricted => "restricted",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "org" => Some(Self::Org),
            "restricted" => Some(Self::Restricted),
            _ => None,
        }
    }
}

/// The facts about an entity that authorization needs.
///
/// `module` is a plain string on purpose: any module name works (test fixtures use `widgets`);
/// a scope matches only when its [`ModuleName`] equals it, so a scoped principal never reaches a
/// module outside [`MODULES`](wrapt_core::principal::MODULES).
#[derive(Debug, Clone, Copy)]
pub struct Resource<'a> {
    /// The entity id (ADR-0008: the same in the module table and `graph.entity`); a grant's
    /// `resource_limit` is matched against it.
    pub id: Uuid,
    /// The owning module.
    pub module: &'a str,
    /// The entity's visibility.
    pub visibility: Visibility,
    /// The ACL: users and groups named on the entity.
    pub acl_principals: &'a [Uuid],
    /// The data class gating the content, if any.
    pub data_class: Option<DataClass>,
}

/// The module and plugin whose rule a contact follows while its openers are not known.
pub(crate) const CRM: &str = "crm";

/// How much of an entity a viewer may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Visible {
    /// That it exists (a restricted chip is allowed).
    Existence,
    /// Its content.
    Content,
}

/// Why an action is refused although the resource is readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// The token or agent lacks the write scope.
    Scope,
    /// Agents may not delete, share or administer.
    AgentCeiling,
    /// The role is too low.
    Role,
}

/// The answer of [`decide`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Decision {
    /// Go ahead.
    Allow,
    /// Not readable: indistinguishable from missing (404).
    NotFound,
    /// Readable but not allowed (403).
    Forbidden(Reason),
}

/// Whether `p` is the platform's own principal. A System-kind principal of another user is not.
#[must_use]
pub fn is_system(p: &Principal) -> bool {
    p.is_system()
}

/// The agent ceiling applies to agents and to service-tier plugin tokens (PL8 amendment A1).
fn is_agent(p: &Principal) -> bool {
    p.agent.is_some() || p.kind == PrincipalKind::Agent || p.plugin_id.is_some()
}

/// The data classes `p` may see: the held classes, intersected with the scopes' `dc:` classes when
/// scopes are present, minus `secrets` for an agent.
#[must_use]
pub fn effective_classes(p: &Principal) -> DataClassSet {
    let mut set = p.data_classes;
    if let Some(scopes) = &p.scopes {
        set = set.intersection(scopes.data_classes());
    }
    if is_agent(p) {
        set.remove(DataClass::Secrets);
    }
    set
}

/// Whether `p` may read `module` at all: no scopes, or a scope `<module>:read` or higher, or a
/// scope of a module that also opens it (the source term of ADR-0126 section 9: `crm:read`
/// opens `directory`, never the other way round; DR5a).
#[must_use]
pub fn module_readable(p: &Principal, module: &str) -> bool {
    p.scopes
        .as_ref()
        .is_none_or(|s| s.opens_module(module, ScopeLevel::Read))
}

/// Whether `p` may write `module`: no scopes, or a scope `<module>:write` or higher, or the same
/// for a module that also opens it (see [`module_readable`]).
#[must_use]
pub fn module_writable(p: &Principal, module: &str) -> bool {
    p.scopes
        .as_ref()
        .is_none_or(|s| s.opens_module(module, ScopeLevel::Write))
}

/// The resource limit of an agent principal, if its grant has one.
pub(crate) fn resource_limit(p: &Principal) -> Option<&ResourceLimit> {
    p.agent.as_ref().and_then(|a| a.resource_limit.as_ref())
}

fn holds_text_class(p: &Principal, class: &str) -> bool {
    class.is_empty()
        || class
            .parse::<DataClass>()
            .is_ok_and(|c| effective_classes(p).contains(c))
}

/// An administrator in their own browser session: no token, no agent, no plugin. Only they open
/// a contact that no plugin knows any more.
pub(crate) fn is_admin_in_person(p: &Principal) -> bool {
    p.role == Role::Admin && p.kind == PrincipalKind::Session && p.scopes.is_none() && !is_agent(p)
}

/// Whether `p` sees `r`, a contact (a row of module `directory`) with `openers`, at the given
/// level (ADR-0126 section 9). One of the openers has to satisfy everything: its plugin is
/// enabled, `p` may read its module (or holds `directory:read`), the module is on in the contact's
/// project, and for the content `p` holds its class. The row's own class does not count; the
/// limits, the ACL and the project of the row do, as for every other row.
///
/// `openers` is `None` for a row that was not told its openers yet. It follows the CRM's rule
/// ([`can_see`], [`project_visible`]) while the CRM is enabled, and so does every row while
/// [`Principal::sources_off`] is not known.
///
/// [`ModuleTerm::Sourced`](crate::ModuleTerm::Sourced) is the same rule in SQL.
#[must_use]
pub fn contact_visible(
    p: &Principal,
    r: &Resource<'_>,
    openers: Option<&[Opener]>,
    facts: &ProjectFacts,
    level: Visible,
) -> bool {
    contact_opens(p, r, openers, facts, level, |_| true)
}

/// Whether `p` may administer `r`, a contact with `openers`: merge it and undo a merge. An
/// administrator, never an agent, for whom one opener shows the content and whose scopes, if they
/// have any, hold `admin` on the module of that same opener. A contact that no plugin knows has no
/// such module.
#[must_use]
pub fn contact_administrable(
    p: &Principal,
    r: &Resource<'_>,
    openers: Option<&[Opener]>,
    facts: &ProjectFacts,
) -> bool {
    if is_system(p) {
        return true;
    }
    p.role == Role::Admin
        && !is_agent(p)
        && contact_opens(p, r, openers, facts, Visible::Content, |module| {
            !module.is_empty()
                && p.scopes
                    .as_ref()
                    .is_none_or(|s| s.grants_module_named(module, ScopeLevel::Admin))
        })
}

/// Whether the CRM shows `p` the contact `r`: one of its openers is the CRM's and satisfies
/// everything [`contact_visible`] asks for the content. Links to a contact lead to the CRM's page
/// then, and to the contact's own panel otherwise. With openers that are not known, only the
/// CRM opens it.
#[must_use]
pub fn contact_opens_in_crm(
    p: &Principal,
    r: &Resource<'_>,
    openers: Option<&[Opener]>,
    facts: &ProjectFacts,
) -> bool {
    let of_crm: Option<Vec<Opener>> =
        openers.map(|list| list.iter().filter(|o| o.plugin == CRM).cloned().collect());
    contact_visible(p, r, of_crm.as_deref(), facts, Visible::Content)
}

/// [`contact_visible`] with one more condition on the module of the opener.
fn contact_opens(
    p: &Principal,
    r: &Resource<'_>,
    openers: Option<&[Opener]>,
    facts: &ProjectFacts,
    level: Visible,
    module_ok: impl Fn(&str) -> bool,
) -> bool {
    if is_system(p) {
        return true;
    }
    let (Some(off), Some(openers)) = (&p.sources_off, openers) else {
        let crm_on = p
            .sources_off
            .as_ref()
            .is_none_or(|off| !off.iter().any(|plugin| plugin == CRM));
        return crm_on
            && can_see(p, r, level)
            && project_visible(p, r.module, facts)
            && module_ok(CRM);
    };
    let listed = r.acl_principals.iter().any(|a| p.principal_ids.contains(a));
    let in_project = !p.projects.is_scoped()
        || match facts.project {
            None => !facts.scope.is_per_project(),
            Some(id) => p.projects.contains(id),
        };
    let row = resource_limit(p).is_none_or(|l| l.allows(r.module, r.id))
        && ((r.visibility == Visibility::Org && p.role != Role::Guest) || listed)
        && in_project;
    row && openers.iter().any(|o| {
        let enabled = if o.plugin.is_empty() {
            is_admin_in_person(p)
        } else {
            !off.contains(&o.plugin)
        };
        let readable = p.scopes.as_ref().is_none_or(|s| {
            s.grants_module_named(r.module, ScopeLevel::Read)
                || s.grants_module_named(&o.module, ScopeLevel::Read)
        });
        let on = !p.projects.is_scoped()
            || !p.modules_off.iter().any(|m| {
                Some(m.project) == facts.project && (m.module == o.module || m.module == r.module)
            });
        let class = level == Visible::Existence || holds_text_class(p, &o.class);
        enabled && readable && on && class && module_ok(&o.module)
    })
}

/// Whether `p` sees `r` at the given level. Being in the ACL never bypasses a data class.
///
/// An agent whose grant has a `resource_limit` sees, in every module the limit names, only the
/// listed entities (existence and content); other modules are governed by scopes alone.
#[must_use]
pub fn can_see(p: &Principal, r: &Resource<'_>, level: Visible) -> bool {
    if is_system(p) {
        return true;
    }
    let listed = r.acl_principals.iter().any(|a| p.principal_ids.contains(a));
    let exists = module_readable(p, r.module)
        && resource_limit(p).is_none_or(|l| l.allows(r.module, r.id))
        && ((r.visibility == Visibility::Org && p.role != Role::Guest) || listed);
    match level {
        Visible::Existence => exists,
        Visible::Content => {
            exists
                && r.data_class
                    .is_none_or(|c| effective_classes(p).contains(c))
        }
    }
}

fn has_write_scope(p: &Principal, action: Action, module: &str) -> bool {
    let Some(scopes) = &p.scopes else {
        return true;
    };
    let (module, level) = match action {
        Action::Read => return true,
        Action::Comment => ("comments", ScopeLevel::Write),
        Action::Write | Action::Delete | Action::Share => (module, ScopeLevel::Write),
        Action::Admin => (module, ScopeLevel::Admin),
    };
    scopes.opens_module(module, level)
}

/// Decides whether `p` may do `action` to `r`, in this order: system allows; not readable is
/// `NotFound`; a missing write scope, the agent ceiling, then the role are `Forbidden`.
#[must_use]
pub fn decide(p: &Principal, action: Action, r: &Resource<'_>) -> Decision {
    if is_system(p) {
        return Decision::Allow;
    }
    if !can_see(p, r, Visible::Content) {
        return Decision::NotFound;
    }
    if !has_write_scope(p, action, r.module) {
        return Decision::Forbidden(Reason::Scope);
    }
    let high = matches!(action, Action::Delete | Action::Share | Action::Admin);
    if is_agent(p) && high {
        return Decision::Forbidden(Reason::AgentCeiling);
    }
    if (p.role == Role::Guest && high) || (p.role == Role::Member && action == Action::Admin) {
        return Decision::Forbidden(Reason::Role);
    }
    Decision::Allow
}

pub(crate) fn agent_like(p: &Principal) -> bool {
    is_agent(p)
}

/// The project facts about a resource that [`decide_in_project`] needs (ADR-0112). `Resource`
/// itself is unchanged, so every existing caller of [`decide`] compiles as before; a caller that
/// adopted projects passes these next to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectFacts {
    /// The project the resource belongs to; `None` for a row with no project.
    pub project: Option<Uuid>,
    /// The owning module's declared scope: only `Optional` rows may have no project.
    pub scope: ProjectScope,
    /// The project is archived: its data is read-only.
    pub archived: bool,
    /// The caller is a project `admin` of `project` (the registry's `projects.member.role`).
    pub project_admin: bool,
    /// A thread or loop run that already started in `project`: its own writes, comments, deletes
    /// and shares are not refused by an archived project (ADR-0112). Creating a new run stays
    /// refused by the caller with 409 `project.archived`.
    pub started_run: bool,
}

impl ProjectFacts {
    /// A resource of `project` in a `PerProject` module, not archived, caller not a project admin.
    #[must_use]
    pub const fn in_project(project: Uuid) -> Self {
        Self {
            project: Some(project),
            scope: ProjectScope::PerProject,
            archived: false,
            project_admin: false,
            started_run: false,
        }
    }
}

/// The answer of [`decide_in_project`]: [`Decision`] plus the conflict of an archived project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectDecision {
    /// Go ahead.
    Allow,
    /// Not readable, not in a project the caller reaches, or the module is off there (404).
    NotFound,
    /// Readable but not allowed (403).
    Forbidden(Reason),
    /// The project is archived and read-only (409 `project.archived`).
    Conflict,
}

impl From<Decision> for ProjectDecision {
    fn from(d: Decision) -> Self {
        match d {
            Decision::Allow => Self::Allow,
            Decision::NotFound => Self::NotFound,
            Decision::Forbidden(r) => Self::Forbidden(r),
        }
    }
}

/// Whether `p` reaches the resource's project and the resource's module is on there. Always true
/// while isolation is off (`ProjectSet::Unscoped`) and for the system principal.
#[must_use]
pub fn project_visible(p: &Principal, module: &str, facts: &ProjectFacts) -> bool {
    if is_system(p) || !p.projects.is_scoped() {
        return true;
    }
    match facts.project {
        None => !facts.scope.is_per_project(),
        Some(id) => {
            p.projects.contains(id)
                && !p.modules_off.iter().any(|o| {
                    o.project == id
                        && (o.module == module
                            || scope_sources(module).contains(&o.module.as_str()))
                })
        }
    }
}

/// [`decide`] with the project rules of ADR-0112, in this order: system allows; not readable, not
/// a member of the project, a `PerProject` row with no project, or the module off in the project
/// is `NotFound`; then the existing scope, agent-ceiling and role rules; a project `admin` (not a
/// guest or an agent) may do [`Action::Admin`] like a workspace admin; an archived project
/// refuses `Write`, `Comment`, `Delete` and `Share` with `Conflict`, except on a run that already
/// started there ([`ProjectFacts::started_run`]).
///
/// While isolation is off (`ProjectSet::Unscoped`) this is exactly [`decide`].
#[must_use]
pub fn decide_in_project(
    p: &Principal,
    action: Action,
    r: &Resource<'_>,
    facts: &ProjectFacts,
) -> ProjectDecision {
    if is_system(p) {
        return ProjectDecision::Allow;
    }
    if !p.projects.is_scoped() {
        return decide(p, action, r).into();
    }
    if !project_visible(p, r.module, facts) {
        return ProjectDecision::NotFound;
    }
    let mut decision = decide(p, action, r);
    if decision == Decision::Forbidden(Reason::Role)
        && action == Action::Admin
        && facts.project_admin
        && p.role == Role::Member
    {
        decision = Decision::Allow;
    }
    if decision == Decision::Allow
        && facts.archived
        && !facts.started_run
        && matches!(
            action,
            Action::Write | Action::Comment | Action::Delete | Action::Share
        )
    {
        return ProjectDecision::Conflict;
    }
    decision.into()
}
