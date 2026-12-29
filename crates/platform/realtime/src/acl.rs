//! Per-message visibility (KR8 plan D9, D15): which principal may see which feed item or
//! activity notice.
//!
//! Every queued frame keeps the [`VisInputs`] it was judged with, so D9's purge and D11's
//! recheck can judge it again against a newer ACL or a different principal without a lookup.
//!
//! A contact (a person or an organization, module `directory`) is judged by what opens it
//! (ADR-0126 section 9): the snapshot has one term per contact the message is about, each with its
//! own project and openers, and all of them must admit the reader. A contact without a term
//! follows the CRM's rule.

use uuid::Uuid;
use wrapt_authz::{
    ProjectFacts, Resource, Visible, can_see, contact_visible, holds_classes, is_system,
};
use wrapt_core::principal::Principal;
use wrapt_events::{AclSnapshot, Visibility as EventVisibility};
use wrapt_graph::sql::WORKSPACE_LEVEL_MODULES;

/// The module of people and organizations.
const DIRECTORY: &str = "directory";

/// One entity a message names besides its subject: the module that owns it and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// The owning module; `""` when unknown, which no scoped principal can read.
    pub module: &'static str,
    /// The entity id, which an agent grant's resource limit is matched against.
    pub id: Uuid,
}

/// Everything the visibility rule needs about one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisInputs {
    /// The ACL snapshot of the event (or of the activity entry).
    pub acl: AclSnapshot,
    /// The module that owns the subject; `""` when no module registered its prefix, which no
    /// scoped principal can read.
    pub module: &'static str,
    /// For link and merge items: the module that owns the other endpoint (the winner of a
    /// merge). The conjunction snapshot of such an item covers both endpoints' visibility,
    /// principals and data class but not their modules, so the second module is checked
    /// here (ADR-0008 "read on both"). `Some("")` means "an endpoint was expected but is
    /// unknown": unreadable for scoped principals.
    pub other_module: Option<&'static str>,
    /// The entity id of the subject, which an agent grant's resource limit is matched against
    /// (ADR-0012). `None` means unknown: a resource-limited agent cannot see the message.
    pub id: Option<Uuid>,
    /// The entity id of the other endpoint, with the same meaning as [`id`](Self::id). Only
    /// consulted when [`other_module`](Self::other_module) is set.
    pub other_id: Option<Uuid>,
    /// The other entities the message names (an activity notice's related entities), each
    /// checked like the other endpoint: its own module and resource limit.
    pub related: Vec<Endpoint>,
    /// A registry event (`projects.*`): it has no owning module, so module scopes do not apply;
    /// who may see it is decided by the project rule (membership) and the ACL alone, as for the
    /// `project:<slug>` topic.
    pub registry: bool,
}

impl VisInputs {
    /// Inputs for an item about one entity.
    #[must_use]
    pub const fn new(acl: AclSnapshot, module: &'static str) -> Self {
        Self {
            acl,
            module,
            other_module: None,
            id: None,
            other_id: None,
            related: Vec::new(),
            registry: false,
        }
    }

    /// Whether the snapshot says what opens the contact `id`.
    fn has_term(&self, id: Option<Uuid>) -> bool {
        id.is_some_and(|id| self.acl.contacts.iter().any(|term| term.id == id))
    }

    /// Marks the message as a registry event: judged by project membership, not module scopes.
    #[must_use]
    pub const fn as_registry(mut self) -> Self {
        self.registry = true;
        self
    }

    /// Adds the entities the message names besides its subject.
    #[must_use]
    pub fn with_related(mut self, related: impl IntoIterator<Item = Endpoint>) -> Self {
        self.related.extend(related);
        self
    }

    /// Adds the entity id of the subject.
    #[must_use]
    pub const fn with_id(mut self, id: Uuid) -> Self {
        self.id = Some(id);
        self
    }

    /// Adds the entity id of the other endpoint (`None` when it could not be read).
    #[must_use]
    pub const fn with_other_id(mut self, id: Option<Uuid>) -> Self {
        self.other_id = id;
        self
    }

    /// Adds the module of the other endpoint.
    #[must_use]
    pub fn with_other_module(mut self, module: &'static str) -> Self {
        self.other_module = Some(module);
        self
    }
}

/// Whether `principal` may see a message with these inputs at `level`.
///
/// The ACL snapshot goes through [`wrapt_authz::can_see`] with the subject's module and
/// entity id (so an agent grant's resource limit applies exactly as it does for REST); an
/// unknown data class hides the message from everyone except the system principal; when the
/// message has another endpoint, the same rule must hold for that endpoint's module and id
/// (the snapshot of such an item is already the conjunction of both endpoints'). A contact goes
/// through [`wrapt_authz::contact_visible`] with its own term instead.
///
/// An unknown entity id fails closed: a principal whose grant has a resource limit cannot see
/// the message.
#[must_use]
pub fn can_see_inputs(principal: &Principal, inputs: &VisInputs, level: Visible) -> bool {
    if !project_allows(principal, inputs) {
        return false;
    }
    // every class the message requires (`data_class` and `data_classes`); an unknown name hides it
    // from everyone but the system principal
    let (Ok(all), Ok(besides_contacts)) = (
        inputs.acl.required_classes(),
        inputs.acl.classes_besides_contacts(),
    ) else {
        return is_system(principal);
    };
    // the class of a contact's own row does not count where its openers decide; until the
    // plugins that are off are known, the CRM's rule does, which asks it
    let classes = if principal.sources_off.is_some() {
        besides_contacts
    } else {
        all
    };
    if level == Visible::Content && !holds_classes(principal, classes) {
        return false;
    }
    // the resource keeps the primary class, so `can_see` applies exactly as it does for REST
    let data_class = classes.iter().next();
    let visibility = match inputs.acl.visibility {
        EventVisibility::Org => wrapt_authz::Visibility::Org,
        EventVisibility::Restricted => wrapt_authz::Visibility::Restricted,
    };
    // a registry event has no module a token's scopes could name
    let unscoped;
    let principal = if inputs.registry && principal.scopes.is_some() {
        let mut copy = principal.clone();
        copy.scopes = None;
        unscoped = copy;
        &unscoped
    } else {
        principal
    };
    let limited = principal
        .agent
        .as_ref()
        .is_some_and(|agent| agent.resource_limit.is_some());
    let resource = |id: Option<Uuid>, module| Resource {
        id: id.unwrap_or_else(Uuid::nil),
        module,
        visibility,
        acl_principals: &inputs.acl.principals,
        data_class,
    };
    let endpoint = |module: &'static str, id: Option<Uuid>| {
        if limited && id.is_none() && !is_system(principal) {
            return false;
        }
        if module == DIRECTORY {
            if inputs.has_term(id) {
                // judged with the terms
                return true;
            }
            if !is_system(principal) && crm_is_off(principal) {
                return false;
            }
        }
        can_see(principal, &resource(id, module), level)
    };
    inputs.acl.contacts.iter().all(|term| {
        let facts = ProjectFacts {
            project: term.project,
            ..ProjectFacts::in_project(Uuid::nil())
        };
        let contact = resource(Some(term.id), DIRECTORY);
        contact_visible(principal, &contact, Some(&term.openers), &facts, level)
    }) && endpoint(inputs.module, inputs.id)
        && inputs
            .other_module
            .is_none_or(|module| endpoint(module, inputs.other_id))
        && inputs
            .related
            .iter()
            .all(|e| endpoint(e.module, Some(e.id)))
}

/// The project rule of ADR-0112 for one message (plan decisions 5 and 14b): while the principal is
/// scoped (isolation on, never for the system principal) it must reach the snapshot's project and
/// every other project of a conjunction, and the module of a single-project message must be on in
/// that project. A snapshot without a project is visible only when every module it names is
/// workspace-level (a per-project module's unstamped message is invisible, as its SQL row is); an
/// unscoped principal is never restricted.
fn project_allows(principal: &Principal, inputs: &VisInputs) -> bool {
    if is_system(principal) || !principal.projects.is_scoped() {
        return true;
    }
    let projects = inputs.acl.projects();
    let audience = inputs.acl.audience();
    if projects.is_empty() && audience.any_of.is_empty() {
        // no project stamp: only a workspace-level message (every module it names is one of
        // `WORKSPACE_LEVEL_MODULES`) stays visible; a per-project module's row with no project is
        // invisible once isolation is on, as in SQL (ADR-0112 "Authorization")
        return involved_modules(inputs).all(|m| WORKSPACE_LEVEL_MODULES.contains(&m));
    }
    // PJ4S: the home project or any project the subject is shared with, and every other project of
    // a conjunction (`also_projects`)
    if !audience.allows(|p| principal.projects.contains(p)) {
        return false;
    }
    if principal.modules_off.is_empty() {
        return true;
    }
    // A conjunction spans several projects and the snapshot does not say which endpoint sits in
    // which project, so the rule is conservative: a module switched off in any of the message's
    // projects hides every message that names that module.
    let off_in = |projects: &[Uuid]| {
        involved_modules(inputs).any(|module| {
            principal.modules_off.iter().any(|o| {
                wrapt_core::principal::module_switched_off_by(module, &o.module)
                    && projects.contains(&o.project)
            })
        })
    };
    // reached through the home project: the module must be on in every project of the message
    let home = inputs.acl.project_id;
    if home.is_some_and(|h| principal.projects.contains(h)) && !off_in(&projects) {
        return true;
    }
    // reached through a project the subject is shared with: the module must be on there (and in
    // the conjunction's other projects); the home project's own switch does not matter
    inputs
        .acl
        .shared_projects
        .iter()
        .filter(|s| principal.projects.contains(**s))
        .any(|s| {
            let mut ps = inputs.acl.also_projects.clone();
            ps.push(*s);
            !off_in(&ps)
        })
}

/// The modules a message names: its subject's, the other endpoint's and the related entities'. A
/// contact with a term is left out: which modules open it, and where they are off, is the term's.
fn involved_modules(inputs: &VisInputs) -> impl Iterator<Item = &'static str> + '_ {
    std::iter::once((inputs.module, inputs.id))
        .chain(inputs.other_module.map(|m| (m, inputs.other_id)))
        .chain(inputs.related.iter().map(|e| (e.module, Some(e.id))))
        .filter(|(module, id)| *module != DIRECTORY || !inputs.has_term(*id))
        .map(|(module, _)| module)
}

/// Whether the CRM is known to be off, which closes a contact whose openers are not known.
fn crm_is_off(p: &Principal) -> bool {
    p.sources_off
        .as_ref()
        .is_some_and(|off| off.iter().any(|plugin| plugin == "crm"))
}

/// [`can_see_inputs`] at [`Visible::Content`]: what a `change` frame or an activity `notify`
/// needs.
#[must_use]
pub fn can_see_content(principal: &Principal, inputs: &VisInputs) -> bool {
    can_see_inputs(principal, inputs, Visible::Content)
}

#[cfg(test)]
pub(crate) mod testing {
    //! Stub principals for the unit tests.

    use wrapt_core::id::{GrantId, UserId};
    use wrapt_core::principal::{
        AgentScope, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit, Role,
        Scope, ScopeLevel, ScopeSet,
    };

    use crate::feed::testing::id_of;
    use crate::registry::fixtures::{GADGETS, WIDGETS};

    pub(crate) fn member(user: UserId) -> Principal {
        Principal::new(user, Role::Member, PrincipalKind::Session)
    }

    pub(crate) fn guest(user: UserId) -> Principal {
        Principal::new(user, Role::Guest, PrincipalKind::Session)
    }

    /// A personal access token that reads the widgets' module only.
    pub(crate) fn widgets_token(user: UserId) -> Principal {
        let scopes: ScopeSet = [Scope::Module {
            module: WIDGETS.parse().expect("a module name scopes can use"),
            level: ScopeLevel::Read,
        }]
        .into_iter()
        .collect();
        Principal::new(user, Role::Member, PrincipalKind::Pat).with_scopes(scopes)
    }

    /// An agent principal reading the widgets' and gadgets' modules whose grant is limited to
    /// the listed entities: each `(module, ref)` names an entity by the id the test builders
    /// give the ref ([`id_of`](crate::feed::testing::id_of)).
    pub(crate) fn limited_agent(user: UserId, entities: &[(&str, &str)]) -> Principal {
        let scopes: ScopeSet = [WIDGETS, GADGETS]
            .into_iter()
            .map(|m| Scope::Module {
                module: m.parse().expect("a module name scopes can use"),
                level: ScopeLevel::Read,
            })
            .collect();
        let limit = ResourceLimit::new(entities.iter().map(|(module, reference)| LimitedEntity {
            module: (*module).to_owned(),
            id: id_of(reference),
            reference: reference.parse().expect("a ref"),
        }));
        let scope = AgentScope::new(
            GrantId::new(),
            "TH-1".parse().expect("a ref"),
            "2026-10-24T10:00:00Z".parse().expect("a timestamp"),
        )
        .with_resource_limit(limit);
        Principal::new(user, Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes)
            .with_agent(scope)
    }

    pub(crate) fn with_classes(p: Principal, classes: DataClassSet) -> Principal {
        p.with_data_classes(classes)
    }
}

#[cfg(test)]
mod tests {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{DataClass, DataClassSet};

    use super::testing::*;
    use super::*;
    use crate::registry::fixtures::{GADGETS, WIDGETS};

    fn org() -> VisInputs {
        VisInputs::new(AclSnapshot::org(), WIDGETS)
    }

    #[test]
    fn org_restricted_and_guests() {
        let u = UserId::new();
        let m = member(u);
        let g = guest(UserId::new());
        assert!(can_see_content(&m, &org()));
        assert!(
            !can_see_content(&g, &org()),
            "an org item is not for guests"
        );
        let listed = VisInputs::new(AclSnapshot::restricted(vec![u.as_uuid()]), WIDGETS);
        assert!(can_see_content(&m, &listed));
        assert!(!can_see_content(&member(UserId::new()), &listed));
        assert!(can_see_content(
            &guest(UserId::new()).with_groups([u.as_uuid()]),
            &listed
        ));
    }

    #[test]
    fn data_classes_and_unknown_classes() {
        let classed = |c: &str| {
            VisInputs::new(
                AclSnapshot {
                    project_id: None,
                    also_projects: Vec::new(),
                    shared_projects: Vec::new(),
                    contacts: Vec::new(),
                    data_class: Some(c.to_owned()),
                    ..AclSnapshot::org()
                },
                WIDGETS,
            )
        };
        let m = member(UserId::new());
        assert!(!can_see_content(&m, &classed("revenue")));
        let holder = with_classes(
            member(UserId::new()),
            [DataClass::Revenue].into_iter().collect::<DataClassSet>(),
        );
        assert!(can_see_content(&holder, &classed("revenue")));
        let all = with_classes(member(UserId::new()), DataClassSet::ALL);
        assert!(!can_see_content(&all, &classed("no-such-class")));
        assert!(can_see_content(
            &Principal::system(),
            &classed("no-such-class")
        ));
    }

    #[test]
    fn existence_ignores_the_data_class_content_does_not() {
        let v = VisInputs::new(
            AclSnapshot {
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                data_class: Some("revenue".to_owned()),
                ..AclSnapshot::org()
            },
            WIDGETS,
        );
        let m = member(UserId::new());
        assert!(can_see_inputs(&m, &v, Visible::Existence));
        assert!(!can_see_inputs(&m, &v, Visible::Content));
    }

    fn classed(primary: &str, set: &[&str]) -> VisInputs {
        VisInputs::new(
            AclSnapshot {
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                data_class: Some(primary.to_owned()),
                data_classes: set.iter().map(|c| (*c).to_owned()).collect(),
                ..AclSnapshot::org()
            },
            WIDGETS,
        )
    }

    #[test]
    fn content_needs_every_class_of_the_set_and_existence_none() {
        let both = classed("revenue", &["revenue", "crm.pii"]);
        let held = |classes: &[DataClass]| {
            with_classes(member(UserId::new()), classes.iter().copied().collect())
        };
        assert!(!can_see_content(&held(&[DataClass::Revenue]), &both));
        assert!(!can_see_content(&held(&[DataClass::CrmPii]), &both));
        assert!(!can_see_content(&held(&[]), &both));
        assert!(can_see_content(
            &held(&[DataClass::Revenue, DataClass::CrmPii]),
            &both
        ));
        assert!(can_see_content(&Principal::system(), &both));
        // existence needs no class
        assert!(can_see_inputs(&held(&[]), &both, Visible::Existence));
        // a token narrowed by `dc:` scopes holds only those classes
        let all = DataClassSet::ALL;
        let narrowed = |dc: &[DataClass]| {
            use wrapt_core::principal::{Scope, ScopeSet};
            with_classes(widgets_token(UserId::new()), all).with_scopes(
                [Scope::Module {
                    module: WIDGETS.parse().unwrap(),
                    level: wrapt_core::principal::ScopeLevel::Read,
                }]
                .into_iter()
                .chain(dc.iter().copied().map(Scope::DataClass))
                .collect::<ScopeSet>(),
            )
        };
        assert!(!can_see_content(&narrowed(&[DataClass::Revenue]), &both));
        assert!(can_see_content(
            &narrowed(&[DataClass::Revenue, DataClass::CrmPii]),
            &both
        ));
    }

    #[test]
    fn a_set_with_an_unknown_class_is_for_the_system_only() {
        let odd = classed("revenue", &["revenue", "no-such-class"]);
        let all = with_classes(member(UserId::new()), DataClassSet::ALL);
        assert!(!can_see_content(&all, &odd));
        assert!(can_see_content(&Principal::system(), &odd));
        // a set without the primary is read as the union
        let set_only = VisInputs::new(
            AclSnapshot {
                project_id: None,
                also_projects: Vec::new(),
                shared_projects: Vec::new(),
                contacts: Vec::new(),
                data_classes: vec!["crm.pii".to_owned()],
                ..AclSnapshot::org()
            },
            WIDGETS,
        );
        let revenue_only = with_classes(
            member(UserId::new()),
            [DataClass::Revenue].into_iter().collect(),
        );
        assert!(!can_see_content(&revenue_only, &set_only));
    }

    #[test]
    fn a_shared_subject_reaches_home_or_target_members_and_also_projects_stay_a_conjunction() {
        use wrapt_core::principal::{ModuleOff, ProjectSet};
        let (home, target, other, third) = (
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        );
        let scoped = |ids: &[Uuid]| {
            member(UserId::new()).with_projects(ProjectSet::list(ids.iter().copied()))
        };
        let shared = |also: Vec<Uuid>| {
            let mut a = AclSnapshot::org()
                .in_project(Some(home))
                .shared_with([target]);
            a.also_projects = also;
            VisInputs::new(a, WIDGETS)
        };
        let v = shared(Vec::new());
        assert!(can_see_content(&scoped(&[home]), &v), "home-only member");
        assert!(
            can_see_content(&scoped(&[target]), &v),
            "target-only member"
        );
        assert!(can_see_content(&scoped(&[home, target]), &v));
        assert!(!can_see_content(&scoped(&[other]), &v), "non-member");
        // also_projects is still a conjunction
        let c = shared(vec![third]);
        assert!(!can_see_content(&scoped(&[home]), &c));
        assert!(!can_see_content(&scoped(&[target]), &c));
        assert!(can_see_content(&scoped(&[target, third]), &c));
        assert!(can_see_content(&scoped(&[home, third]), &c));
        // the module switched off in the target hides the message there only
        let off = |p: Uuid| ModuleOff {
            module: WIDGETS.to_owned(),
            project: p,
        };
        assert!(!can_see_content(
            &scoped(&[target]).with_modules_off([off(target)]),
            &v
        ));
        assert!(can_see_content(
            &scoped(&[home, target]).with_modules_off([off(target)]),
            &v
        ));
        assert!(can_see_content(
            &scoped(&[target]).with_modules_off([off(home)]),
            &v
        ));
        // without sharing nothing changed
        let plain = VisInputs::new(AclSnapshot::org().in_project(Some(home)), WIDGETS);
        assert!(!can_see_content(&scoped(&[target]), &plain));
    }

    #[test]
    fn scopes_cover_both_endpoints() {
        let t = widgets_token(UserId::new());
        assert!(can_see_content(&t, &org()));
        assert!(!can_see_content(
            &t,
            &VisInputs::new(AclSnapshot::org(), GADGETS)
        ));
        assert!(
            !can_see_content(&t, &VisInputs::new(AclSnapshot::org(), "")),
            "an unknown module is unreadable for a scoped principal"
        );
        assert!(can_see_content(&t, &org().with_other_module(WIDGETS)));
        assert!(!can_see_content(&t, &org().with_other_module(GADGETS)));
        assert!(!can_see_content(&t, &org().with_other_module("")));
        let m = member(UserId::new());
        assert!(can_see_content(&m, &org().with_other_module(GADGETS)));
        assert!(can_see_content(&m, &org().with_other_module("")));
        assert!(can_see_content(
            &Principal::system(),
            &org().with_other_module(GADGETS)
        ));
    }

    mod contacts {
        use wrapt_core::principal::{ModuleOff, Opener, ProjectSet, Scope, ScopeLevel, ScopeSet};

        use super::*;

        const DIRECTORY: &str = "directory";
        const HOME: Uuid = Uuid::from_u128(0xa);
        const OTHER: Uuid = Uuid::from_u128(0xb);

        fn snapshot(id: u128, project: Uuid, openers: &[&str]) -> AclSnapshot {
            AclSnapshot::org().in_project(Some(project)).about_contact(
                Uuid::from_u128(id),
                Some(openers.iter().map(|o| Opener::from(*o)).collect()),
            )
        }

        /// A change of the contact `id`.
        fn change(id: u128, project: Uuid, openers: &[&str]) -> VisInputs {
            VisInputs::new(snapshot(id, project, openers), DIRECTORY).with_id(Uuid::from_u128(id))
        }

        const CRM: &[&str] = &["crm/crm/"];
        const WEB: &[&str] = &["web-analytics/web/crm.pii"];
        const BOTH: &[&str] = &["crm/crm/", "web-analytics/web/crm.pii"];

        /// A member who holds `crm.pii`, with the plugins that are off.
        fn person(off: &[&str]) -> Principal {
            with_classes(
                member(UserId::new()),
                [DataClass::CrmPii].into_iter().collect(),
            )
            .with_sources_off(off.iter().map(|p| (*p).to_owned()))
        }

        fn token(modules: &[&str]) -> Principal {
            person(&[]).with_scopes(
                modules
                    .iter()
                    .map(|m| Scope::Module {
                        module: m.parse().unwrap(),
                        level: ScopeLevel::Read,
                    })
                    .chain([Scope::DataClass(DataClass::CrmPii)])
                    .collect::<ScopeSet>(),
            )
        }

        fn sees(p: &Principal) -> [bool; 3] {
            [CRM, WEB, BOTH].map(|o| can_see_content(p, &change(1, HOME, o)))
        }

        /// The cells of a frame about one contact: the CRM's, Web's, and one both know.
        #[test]
        fn a_frame_about_a_contact_opens_through_the_plugins_that_know_it() {
            assert_eq!(sees(&person(&[])), [true, true, true]);
            assert_eq!(sees(&person(&["crm"])), [false, true, true]);
            assert_eq!(sees(&person(&["web-analytics"])), [true, false, true]);
            assert_eq!(sees(&token(&["crm"])), [true, false, true]);
            assert_eq!(sees(&token(&["web"])), [false, true, true]);
            assert_eq!(sees(&token(&["tasks"])), [false, false, false]);
            assert!(can_see_content(&Principal::system(), &change(1, HOME, &[])));
            let classless = member(UserId::new()).with_sources_off([]);
            assert_eq!(sees(&classless), [true, false, true]);
            assert!(can_see_inputs(
                &classless,
                &change(1, HOME, WEB),
                Visible::Existence
            ));
            // a module that is off in the contact's project closes what it opened
            let off = |module: &str| {
                person(&[])
                    .with_projects(ProjectSet::list([HOME, OTHER]))
                    .with_modules_off([ModuleOff {
                        module: module.to_owned(),
                        project: HOME,
                    }])
            };
            assert_eq!(sees(&off("crm")), [false, true, true]);
            assert_eq!(sees(&off("web")), [true, false, true]);
            assert_eq!(sees(&off(DIRECTORY)), [false, false, false]);
        }

        /// The snapshot of a contact whose own row has the class `analytics.pii`, and that
        /// Meetings knows under `crm.pii`.
        fn classed() -> AclSnapshot {
            let openers = [
                "meetings/meetings/crm.pii",
                "web-analytics/web/analytics.pii",
            ];
            AclSnapshot {
                data_class: Some("analytics.pii".to_owned()),
                ..AclSnapshot::org()
            }
            .in_project(Some(HOME))
            .about_contact(Uuid::from_u128(1), Some(openers.map(Opener::from).to_vec()))
        }

        /// The class of the row does not count for whoever an opener admits, as in every read;
        /// what a linked entity needs itself counts, also when it is the same class.
        #[test]
        fn the_class_of_a_contacts_row_is_not_asked_of_an_openers_reader() {
            let contact =
                |acl: AclSnapshot| VisInputs::new(acl, DIRECTORY).with_id(Uuid::from_u128(1));
            let link = |class: Option<&str>| {
                let task = AclSnapshot {
                    data_class: class.map(str::to_owned),
                    ..AclSnapshot::org()
                };
                contact(AclSnapshot::conjunction(
                    &classed(),
                    &task.in_project(Some(HOME)),
                ))
                .with_other_module(WIDGETS)
                .with_other_id(Some(Uuid::from_u128(9)))
            };
            let both = with_classes(
                person(&[]),
                [DataClass::CrmPii, DataClass::AnalyticsPii]
                    .into_iter()
                    .collect(),
            );
            let neither = with_classes(person(&[]), DataClassSet::empty());
            for (frame, by_crm_pii, by_both) in [
                (contact(classed()), true, true),
                (link(None), true, true),
                (link(Some("analytics.pii")), false, true),
                (link(Some("revenue")), false, false),
            ] {
                assert_eq!(
                    can_see_content(&person(&[]), &frame),
                    by_crm_pii,
                    "{frame:?}"
                );
                assert_eq!(can_see_content(&both, &frame), by_both, "{frame:?}");
                assert!(!can_see_content(&neither, &frame), "{frame:?}");
            }
            // An event of an older process does not say whose class it is.
            let old = AclSnapshot {
                besides_contacts: None,
                ..classed()
            };
            assert!(!can_see_content(&person(&[]), &contact(old.clone())));
            assert!(can_see_content(&both, &contact(old)));
            // Until this process knows which plugins are on, the CRM's rule holds: with the class
            // of the row, also when it is not the first of the snapshot.
            let mut early = person(&[]);
            early.sources_off = None;
            for frame in [contact(classed()), link(Some("crm.pii"))] {
                assert!(!can_see_content(&early, &frame), "{frame:?}");
            }
        }

        /// A link, a merge or a notification about two contacts, each in its own project.
        #[test]
        fn a_frame_about_two_contacts_needs_both() {
            let acl = AclSnapshot::conjunction(&snapshot(1, HOME, CRM), &snapshot(2, OTHER, WEB));
            let of = |id| Uuid::from_u128(id);
            let frames = [
                VisInputs::new(acl.clone(), DIRECTORY)
                    .with_id(of(1))
                    .with_other_module(DIRECTORY)
                    .with_other_id(Some(of(2))),
                VisInputs::new(acl.clone(), DIRECTORY)
                    .with_id(of(1))
                    .with_related([Endpoint {
                        module: DIRECTORY,
                        id: of(2),
                    }]),
                // the second one is in the terms alone
                VisInputs::new(acl, DIRECTORY).with_id(of(1)),
            ];
            let in_both = |p: Principal| p.with_projects(ProjectSet::list([HOME, OTHER]));
            let web_off_in = |project| {
                in_both(person(&[])).with_modules_off([ModuleOff {
                    module: "web".to_owned(),
                    project,
                }])
            };
            for frame in &frames {
                let sees = |p: &Principal| can_see_content(p, frame);
                assert!(sees(&person(&[])));
                assert!(sees(&token(&["crm", "web"])));
                assert!(!sees(&token(&["crm"])));
                assert!(!sees(&token(&["web"])));
                assert!(!sees(&person(&["crm"])));
                assert!(!sees(&person(&["web-analytics"])));
                assert!(sees(&in_both(person(&[]))));
                assert!(!sees(&person(&[]).with_projects(ProjectSet::list([HOME]))));
                // each module counts in the project of the contact it opens
                assert!(sees(&web_off_in(HOME)));
                assert!(!sees(&web_off_in(OTHER)));
            }
        }

        /// An event an older release wrote, or one about a contact whose copy was not told: the
        /// CRM's rule, and nothing once the CRM is off.
        #[test]
        fn a_frame_without_terms_follows_the_crm() {
            let bare = VisInputs::new(AclSnapshot::org().in_project(Some(HOME)), DIRECTORY)
                .with_id(Uuid::from_u128(1));
            let linked = VisInputs::new(AclSnapshot::org().in_project(Some(HOME)), WIDGETS)
                .with_id(Uuid::from_u128(7))
                .with_other_module(DIRECTORY)
                .with_other_id(Some(Uuid::from_u128(1)));
            for frame in [&bare, &linked] {
                assert!(can_see_content(&person(&[]), frame));
                assert!(can_see_content(&person(&["web-analytics"]), frame));
                assert!(!can_see_content(&person(&["crm"]), frame));
            }
            assert!(can_see_content(&token(&["crm"]), &bare));
            assert!(!can_see_content(&token(&["web"]), &bare));
            // which plugins are off is not known yet: the CRM's rule for every contact
            let unknown = |mut p: Principal| {
                p.sources_off = None;
                p
            };
            assert_eq!(sees(&unknown(token(&["crm"]))), [true, true, true]);
            assert_eq!(sees(&unknown(token(&["web"]))), [false, false, false]);
        }
    }

    #[test]
    fn a_resource_limit_matches_the_entity_ids_and_fails_closed_without_one() {
        use crate::feed::testing::id_of;
        let agent = limited_agent(UserId::new(), &[(WIDGETS, "WG-1"), (GADGETS, "GD-9")]);
        let wg = |r: &str| org().with_id(id_of(r));
        assert!(can_see_content(&agent, &wg("WG-1")));
        assert!(!can_see_content(&agent, &wg("WG-2")));
        assert!(
            !can_see_content(&agent, &org()),
            "an unknown id is hidden from a limited agent"
        );
        let link = |to_id: Option<Uuid>| wg("WG-1").with_other_module(GADGETS).with_other_id(to_id);
        assert!(can_see_content(&agent, &link(Some(id_of("GD-9")))));
        assert!(!can_see_content(&agent, &link(Some(id_of("GD-1")))));
        assert!(!can_see_content(&agent, &link(None)));
        let m = member(UserId::new());
        assert!(can_see_content(&m, &org()));
        assert!(can_see_content(&m, &link(None)));
    }

    #[test]
    fn every_related_entity_needs_its_own_module_and_resource_limit() {
        use crate::feed::testing::id_of;
        let gd = |r: &str| Endpoint {
            module: GADGETS,
            id: id_of(r),
        };
        let with = |e: Endpoint| org().with_id(id_of("WG-1")).with_related([e]);
        // a token that reads the subject's module only cannot read a related gadget
        let t = widgets_token(UserId::new());
        assert!(can_see_content(&t, &org().with_id(id_of("WG-1"))));
        assert!(!can_see_content(&t, &with(gd("GD-1"))));
        assert!(!can_see_content(
            &t,
            &with(Endpoint {
                module: "",
                id: id_of("GD-1")
            })
        ));
        assert!(can_see_content(
            &t,
            &with(Endpoint {
                module: WIDGETS,
                id: id_of("WG-2")
            })
        ));
        // a limited agent whose limit excludes the related entity cannot, one that lists both can
        let excluding = limited_agent(UserId::new(), &[(WIDGETS, "WG-1"), (GADGETS, "GD-9")]);
        let including = limited_agent(UserId::new(), &[(WIDGETS, "WG-1"), (GADGETS, "GD-1")]);
        assert!(!can_see_content(&excluding, &with(gd("GD-1"))));
        assert!(!can_see_content(&including, &with(gd("GD-2"))));
        assert!(can_see_content(&including, &with(gd("GD-1"))));
        // a session member reads every module
        let m = member(UserId::new());
        assert!(can_see_content(&m, &with(gd("GD-1"))));
        assert!(can_see_content(
            &m,
            &with(Endpoint {
                module: "",
                id: id_of("GD-1")
            })
        ));
    }
}
