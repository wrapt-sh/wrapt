//! The registry service (PJ1a T3): projects, slugs, members, modules, resources, events, audit and
//! the refusals while isolation is off. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use support::{IVY, MAYA, TOM, World, ZOE};
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, HasErrorCode};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ModuleSetup, NewProject, NewResource, ProjectId, ProjectPatch, ProjectRole,
    ProjectsError, ProjectsService,
};

fn default_id() -> ProjectId {
    ProjectId::from_uuid(DEFAULT_PROJECT_ID)
}

fn new_project(slug: &str, name: &str) -> NewProject {
    NewProject {
        slug: slug.to_owned(),
        name: name.to_owned(),
        description: String::new(),
        currency: None,
    }
}

async fn init_members(w: &World) {
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    w.projects
        .ensure_default_members(&w.system(), &users)
        .await
        .unwrap();
}

#[tokio::test]
async fn default_project_exists_and_lists_for_a_member() {
    let w = World::new().await;
    init_members(&w).await;
    let mine = w.projects.list(&w.member(), false).await.unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].project.slug, "default");
    assert_eq!(mine[0].project.name, "Default");
    assert_eq!(mine[0].project.currency, "USD");
    assert_eq!(mine[0].role, Some(ProjectRole::Member));
    // The workspace admin is a project admin of Default, and sees every project with `all`.
    let all = w.projects.list(&w.admin(), true).await.unwrap();
    assert_eq!(all[0].role, Some(ProjectRole::Admin));
    // A non-admin cannot ask for all.
    let err = w.projects.list(&w.member(), true).await.unwrap_err();
    assert_eq!(err, ProjectsError::Forbidden);
}

#[tokio::test]
async fn a_second_project_is_refused_while_isolation_is_off_and_allowed_after() {
    let w = World::new().await;
    init_members(&w).await;
    let err = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::IsolationOff);
    assert_eq!(w.project_count().await, 1);
    w.force_isolation().await;
    let p = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    assert_eq!(p.currency, "USD");
    // The creator is its admin.
    assert_eq!(w.member_role(p.id, MAYA).await.as_deref(), Some("admin"));
    assert!(
        w.event_types()
            .await
            .contains(&"projects.project.created".to_owned())
    );
    assert!(
        w.audit_actions()
            .await
            .contains(&"projects.project.create".to_owned())
    );
}

#[tokio::test]
async fn create_validates_slug_reserved_words_and_unique_names() {
    let w = World::new().await;
    w.force_isolation().await;
    for bad in [
        "A",
        "x",
        "1abc",
        "has space",
        "inbox",
        "admin",
        "mcp",
        "invite",
        "welcome",
        "setup",
        "signup",
        "reset",
        "login",
        "r",
    ] {
        let err = w
            .projects
            .create(&w.admin(), new_project(bad, "Some name"))
            .await
            .unwrap_err();
        assert!(matches!(err, ProjectsError::Invalid(_)), "{bad}: {err:?}");
    }
    let err = w
        .projects
        .create(
            &w.admin(),
            NewProject {
                currency: Some("usd".into()),
                ..new_project("halcyon", "Halcyon")
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)));
    w.projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    // The name is unique ignoring case; the slug is unique.
    let err = w
        .projects
        .create(&w.admin(), new_project("other", "HALCYON"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Taken("name"));
    let err = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Another"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Taken("slug"));
    // "Default" is taken too.
    let err = w
        .projects
        .create(&w.admin(), new_project("zzz", "default"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Taken("name"));
    // Only workspace admins create.
    let err = w
        .projects
        .create(&w.member(), new_project("fresh", "Fresh"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Forbidden);
}

#[tokio::test]
async fn edit_uses_if_match_and_a_renamed_slug_keeps_redirecting() {
    let w = World::new().await;
    init_members(&w).await;
    let before = w
        .projects
        .resolve(&w.admin(), "default")
        .await
        .unwrap()
        .project;
    let patched = w
        .projects
        .update(
            &w.admin(),
            before.id,
            Some(before.version),
            ProjectPatch {
                slug: Some("main".into()),
                name: Some("Main".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(patched.slug, "main");
    assert!(patched.version > before.version);
    // A stale version is refused with the current one.
    let err = w
        .projects
        .update(
            &w.admin(),
            before.id,
            Some(before.version),
            ProjectPatch {
                description: Some("x".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProjectsError::VersionConflict {
            current: patched.version
        }
    );
    // The old slug resolves, marked as a redirect; the new one is plain.
    let old = w.projects.resolve(&w.member(), "default").await.unwrap();
    assert_eq!(old.project.id, before.id);
    assert_eq!(old.renamed_from.as_deref(), Some("default"));
    assert_eq!(
        w.projects
            .resolve(&w.member(), "main")
            .await
            .unwrap()
            .renamed_from,
        None
    );
    assert_eq!(
        w.projects
            .resolve(&w.member(), &before.id.to_string())
            .await
            .unwrap()
            .project
            .slug,
        "main"
    );
    // The old slug stays taken for other projects.
    w.force_isolation().await;
    let err = w
        .projects
        .create(&w.admin(), new_project("default", "Another"))
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Taken("slug"));
    // Renaming back to an old slug of the same project works.
    let back = w
        .projects
        .update(
            &w.admin(),
            before.id,
            None,
            ProjectPatch {
                slug: Some("default".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(back.slug, "default");
    assert!(
        w.event_types()
            .await
            .contains(&"projects.project.updated".to_owned())
    );
}

#[tokio::test]
async fn archive_and_restore_make_the_project_read_only_and_back() {
    let w = World::new().await;
    init_members(&w).await;
    // Off: the only project cannot be archived.
    assert_eq!(
        w.projects
            .archive(&w.admin(), default_id())
            .await
            .unwrap_err(),
        ProjectsError::IsolationOff
    );
    w.force_isolation().await;
    let archived = w.projects.archive(&w.admin(), default_id()).await.unwrap();
    assert_eq!(archived.status, wrapt_projects_api::ProjectStatus::Archived);
    assert!(archived.archived_at.is_some());
    // Idempotent.
    let again = w.projects.archive(&w.admin(), default_id()).await.unwrap();
    assert_eq!(again.version, archived.version);
    // Writes are refused; it leaves the member's list but stays in the admin's `all`.
    let err = w
        .projects
        .update(
            &w.admin(),
            default_id(),
            None,
            ProjectPatch {
                name: Some("X".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::Archived);
    assert_eq!(err.error_code(), wrapt_core::ErrorCode::ProjectArchived);
    assert!(
        w.projects
            .list(&w.member(), false)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(w.projects.list(&w.admin(), true).await.unwrap().len(), 1);
    let restored = w.projects.restore(&w.admin(), default_id()).await.unwrap();
    assert_eq!(restored.status, wrapt_projects_api::ProjectStatus::Active);
    assert_eq!(w.projects.list(&w.member(), false).await.unwrap().len(), 1);
    let events = w.event_types().await;
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "projects.project.archived")
            .count(),
        2
    );
    assert_eq!(
        w.projects
            .archive(&w.member(), default_id())
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
}

#[tokio::test]
async fn members_roles_last_admin_workspace_admin_override_and_guests() {
    let w = World::new().await;
    init_members(&w).await;
    // Default: Maya (workspace admin) is its only project admin.
    let members = w.projects.members(&w.member(), default_id()).await.unwrap();
    assert_eq!(members.len(), 4);
    // The last project admin cannot be removed or demoted, not even by a workspace admin.
    assert_eq!(
        w.projects
            .remove_member(&w.admin(), default_id(), MAYA)
            .await
            .unwrap_err(),
        ProjectsError::LastAdmin
    );
    assert_eq!(
        w.projects
            .set_member_role(&w.admin(), default_id(), MAYA, ProjectRole::Member)
            .await
            .unwrap_err(),
        ProjectsError::LastAdmin
    );
    // A plain member cannot manage.
    assert_eq!(
        w.projects
            .set_member_role(&w.member(), default_id(), ZOE, ProjectRole::Admin)
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    // Promote Zoe, then Maya may step down; Zoe, a project admin, manages without being a workspace admin.
    let zoe = w
        .projects
        .set_member_role(&w.admin(), default_id(), ZOE, ProjectRole::Admin)
        .await
        .unwrap();
    assert_eq!(zoe.role, ProjectRole::Admin);
    w.projects
        .set_member_role(&w.admin(), default_id(), MAYA, ProjectRole::Member)
        .await
        .unwrap();
    let zoe_cx = w.cx(ZOE, Role::Member);
    w.projects
        .remove_member(&zoe_cx, default_id(), TOM)
        .await
        .unwrap();
    assert!(w.member_role(default_id(), TOM).await.is_none());
    // The workspace admin, now a plain member, still manages the project.
    let back = w
        .projects
        .add_member(&w.admin(), default_id(), TOM, ProjectRole::Member)
        .await
        .unwrap();
    assert_eq!(back.added_by, Some(MAYA));
    assert_eq!(
        w.projects
            .add_member(&w.admin(), default_id(), TOM, ProjectRole::Member)
            .await
            .unwrap_err(),
        ProjectsError::AlreadyMember
    );
    // A workspace guest can be a member (already is, from the initial pass); the rules inside are unchanged.
    w.projects
        .remove_member(&w.admin(), default_id(), IVY)
        .await
        .unwrap();
    let ivy = w
        .projects
        .add_member(&w.admin(), default_id(), IVY, ProjectRole::Member)
        .await
        .unwrap();
    assert_eq!(ivy.role, ProjectRole::Member);
    // Unknown user.
    let err = w
        .projects
        .add_member(
            &w.admin(),
            default_id(),
            wrapt_core::id::UserId::new(),
            ProjectRole::Member,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)));
    // Events and audit.
    let events = w.event_types().await;
    for t in [
        "projects.member.added",
        "projects.member.removed",
        "projects.member.role_changed",
    ] {
        assert!(events.contains(&t.to_owned()), "{t}");
    }
    let audit = w.audit_actions().await;
    assert!(audit.contains(&"projects.member.add".to_owned()));
    assert!(audit.contains(&"projects.member.remove".to_owned()));
    assert!(audit.contains(&"projects.member.role".to_owned()));
}

#[tokio::test]
async fn member_changes_beyond_default_wait_for_isolation_and_a_non_member_sees_nothing() {
    let w = World::new().await;
    init_members(&w).await;
    w.force_isolation().await;
    let p = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    w.projects
        .add_member(&w.admin(), p.id, ZOE, ProjectRole::Member)
        .await
        .unwrap();
    // Tom is not a member of Halcyon: it does not exist for him.
    assert_eq!(
        w.projects.members(&w.member(), p.id).await.unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        w.projects
            .resolve(&w.member(), "halcyon")
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        w.projects
            .resolve(&w.member(), &p.id.to_string())
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert!(
        w.projects
            .list(&w.member(), false)
            .await
            .unwrap()
            .iter()
            .all(|v| v.project.id != p.id)
    );
}

#[tokio::test]
async fn member_changes_beyond_default_answer_isolation_off() {
    // A second project can only exist after activation; with isolation off the rule is checked
    // on a project row inserted behind the registry's back.
    let w = World::new().await;
    init_members(&w).await;
    let other = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'halcyon', 'Halcyon')")
        .bind(other)
        .execute(w.test.admin())
        .await
        .unwrap();
    let id = ProjectId::from_uuid(other);
    let err = w
        .projects
        .add_member(&w.admin(), id, TOM, ProjectRole::Member)
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::IsolationOff);
    assert_eq!(
        err.error_code(),
        wrapt_core::ErrorCode::ProjectsIsolationOff
    );
    // Default still takes member changes.
    w.projects
        .remove_member(&w.admin(), default_id(), ZOE)
        .await
        .unwrap();
}

#[tokio::test]
async fn module_switches_wait_for_isolation_and_follow_the_switchable_list() {
    let w = World::new().await;
    init_members(&w).await;
    let err = w
        .projects
        .set_module(&w.admin(), default_id(), "tasks", false)
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::IsolationOff);
    w.force_isolation().await;
    // Shell is registered but not switchable; a stranger is unknown.
    let err = w
        .projects
        .set_module(&w.admin(), default_id(), "shell", false)
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::ModuleNotSwitchable);
    assert_eq!(
        err.error_code(),
        wrapt_core::ErrorCode::ProjectModuleNotSwitchable
    );
    assert_eq!(
        w.projects
            .set_module(&w.admin(), default_id(), "bogus", false)
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    // A plain member cannot switch.
    assert_eq!(
        w.projects
            .set_module(&w.member(), default_id(), "tasks", false)
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    // Absent rows mean on; shell is never listed.
    let before = w.projects.modules(&w.member(), default_id()).await.unwrap();
    assert_eq!(before.len(), 4);
    assert!(before.iter().all(|m| m.enabled && m.module != "shell"));
    let off = w
        .projects
        .set_module(&w.admin(), default_id(), "tasks", false)
        .await
        .unwrap();
    assert!(!off.enabled);
    // Switching to the state it is in is a no-op without a new event.
    w.projects
        .set_module(&w.admin(), default_id(), "tasks", false)
        .await
        .unwrap();
    let on = w
        .projects
        .set_module(&w.admin(), default_id(), "tasks", true)
        .await
        .unwrap();
    assert!(on.enabled);
    let events = w.event_types().await;
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "projects.module.disabled")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| *e == "projects.module.enabled")
            .count(),
        1
    );
    let audit = w.audit_actions().await;
    assert!(audit.contains(&"projects.module.disable".to_owned()));
    assert!(audit.contains(&"projects.module.enable".to_owned()));
}

#[tokio::test]
async fn the_module_of_an_installed_plugin_is_switched_like_a_built_in_one() {
    let w = World::new().await;
    init_members(&w).await;
    w.force_isolation().await;
    let listed = async || {
        let all = w.projects.modules(&w.admin(), default_id()).await.unwrap();
        let counters = all.into_iter().find(|m| m.module == "counters");
        counters.map(|m| m.enabled)
    };
    let off = async || {
        let admin = w.admin();
        let switched = w
            .projects
            .set_module(&admin, default_id(), "counters", false);
        switched.await.map(|m| m.enabled)
    };
    assert_eq!(listed().await, None);
    assert_eq!(off().await, Err(ProjectsError::NotFound));

    w.projects.set_plugin_modules(vec!["counters".to_owned()]);
    assert_eq!(listed().await, Some(true));
    assert_eq!(off().await, Ok(false));
    assert_eq!(listed().await, Some(false));

    // The switch of a plugin that was removed counts again when it comes back.
    w.projects.set_plugin_modules(Vec::new());
    assert_eq!(listed().await, None);
    w.projects.set_plugin_modules(vec!["counters".to_owned()]);
    assert_eq!(listed().await, Some(false));
}

#[tokio::test]
async fn a_module_setup_is_recorded_once_per_project() {
    let w = World::new().await;
    init_members(&w).await;
    w.force_isolation().await;
    let other = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    let setup_of = async |project, module: &str| {
        w.projects
            .modules(&w.admin(), project)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.module == module)
            .unwrap()
            .setup
    };
    let finish = async |cx: Ctx, module: &str, outcome| {
        w.projects
            .finish_module_setup(&cx, default_id(), module, outcome)
            .await
    };
    assert_eq!(setup_of(default_id(), "crm").await, None);

    let skipped = finish(w.admin(), "crm", ModuleSetup::Skipped)
        .await
        .unwrap();
    assert_eq!(skipped.setup, Some(ModuleSetup::Skipped));
    assert!(skipped.enabled, "the switch is not touched");
    // Only this module of this project.
    assert_eq!(setup_of(default_id(), "tasks").await, None);
    assert_eq!(setup_of(other.id, "crm").await, None);

    let done = finish(w.admin(), "crm", ModuleSetup::Done).await.unwrap();
    assert_eq!(done.setup, Some(ModuleSetup::Done));
    // A finished setup stays finished, and repeating it writes nothing.
    let again = finish(w.admin(), "crm", ModuleSetup::Skipped)
        .await
        .unwrap();
    assert_eq!(again.setup, Some(ModuleSetup::Done));
    finish(w.admin(), "crm", ModuleSetup::Done).await.unwrap();
    assert_eq!(setup_of(default_id(), "crm").await, Some(ModuleSetup::Done));
    let audit = w.audit_actions().await;
    assert_eq!(
        audit
            .iter()
            .filter(|a| *a == "projects.module.setup")
            .count(),
        2
    );

    // Registered but without a switch, and unknown.
    assert_eq!(
        finish(w.admin(), "shell", ModuleSetup::Done)
            .await
            .unwrap_err(),
        ProjectsError::ModuleNotSwitchable
    );
    assert_eq!(
        finish(w.admin(), "bogus", ModuleSetup::Done)
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        finish(w.member(), "crm", ModuleSetup::Done)
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );

    // Switching the module off and on keeps the record.
    for enabled in [false, true] {
        let state = w
            .projects
            .set_module(&w.admin(), default_id(), "crm", enabled)
            .await
            .unwrap();
        assert_eq!(state.setup, Some(ModuleSetup::Done));
    }
    // What the start-up answer of the app reads.
    assert_eq!(
        w.projects
            .module_setups(&w.member(), &[default_id(), other.id])
            .await
            .unwrap(),
        vec![(default_id(), "crm".to_owned(), ModuleSetup::Done)]
    );
    assert_eq!(
        w.projects
            .module_setups(&w.member(), &[other.id])
            .await
            .unwrap(),
        vec![]
    );
}

#[tokio::test]
async fn resource_bindings_crud_and_exclusive_kinds() {
    let w = World::new().await;
    init_members(&w).await;
    w.force_isolation().await;
    let other = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    let repo = NewResource {
        kind: "github_repo".into(),
        external_id: "acme/widgets".into(),
        connection_id: None,
        label: Some("acme/widgets".into()),
        config: Some(serde_json::json!({"branch": "main"})),
    };
    let bound = w
        .projects
        .bind_resource(&w.admin(), default_id(), repo.clone())
        .await
        .unwrap();
    assert_eq!(bound.label.as_deref(), Some("acme/widgets"));
    assert_eq!(
        w.projects
            .bind_resource(&w.admin(), default_id(), repo.clone())
            .await
            .unwrap_err(),
        ProjectsError::ResourceExists
    );
    // A repo may be bound by more than one project.
    w.projects
        .bind_resource(&w.admin(), other.id, repo)
        .await
        .unwrap();
    // A Stripe account belongs to one project.
    let stripe = NewResource {
        kind: "stripe_account".into(),
        external_id: "acct_fictional_1".into(),
        connection_id: None,
        label: None,
        config: None,
    };
    w.projects
        .bind_resource(&w.admin(), default_id(), stripe.clone())
        .await
        .unwrap();
    let err = w
        .projects
        .bind_resource(&w.admin(), other.id, stripe)
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::ResourceInUse);
    assert_eq!(err.module_code(), Some("project.resource_in_use"));
    // Bad input.
    let err = w
        .projects
        .bind_resource(
            &w.admin(),
            default_id(),
            NewResource {
                kind: "Bad Kind".into(),
                external_id: "x".into(),
                connection_id: None,
                label: None,
                config: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)));
    assert_eq!(
        w.projects
            .resources(&w.member(), default_id())
            .await
            .unwrap()
            .len(),
        2
    );
    w.projects
        .unbind_resource(&w.admin(), default_id(), bound.id)
        .await
        .unwrap();
    assert_eq!(
        w.projects
            .unbind_resource(&w.admin(), default_id(), bound.id)
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert_eq!(
        w.projects
            .resources(&w.member(), default_id())
            .await
            .unwrap()
            .len(),
        1
    );
    // Members read, only admins write.
    assert_eq!(
        w.projects
            .bind_resource(
                &w.member(),
                default_id(),
                NewResource {
                    kind: "web_property".into(),
                    external_id: "a".into(),
                    connection_id: None,
                    label: None,
                    config: None
                }
            )
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
}

#[tokio::test]
async fn agents_never_manage_projects() {
    let w = World::new().await;
    init_members(&w).await;
    let a = w.agent();
    let denied = ProjectsError::AgentUnsupported;
    assert_eq!(w.projects.list(&a, false).await.unwrap_err(), denied);
    assert_eq!(w.projects.resolve(&a, "default").await.unwrap_err(), denied);
    assert_eq!(
        w.projects
            .create(&a, new_project("halcyon", "Halcyon"))
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(
        w.projects.members(&a, default_id()).await.unwrap_err(),
        denied
    );
    assert_eq!(
        w.projects
            .set_module(&a, default_id(), "tasks", false)
            .await
            .unwrap_err(),
        denied
    );
    assert_eq!(w.projects.activate_isolation(&a).await.unwrap_err(), denied);
    assert_eq!(denied.module_code(), Some("projects.agent_unsupported"));
    assert_eq!(denied.error_code(), wrapt_core::ErrorCode::Forbidden);
}

#[tokio::test]
async fn the_currency_guards_and_the_acknowledged_relabel() {
    let w = World::new().await;
    init_members(&w).await;
    let change = |c: &str, ack: bool| wrapt_projects_api::ChangeCurrency {
        currency: c.to_owned(),
        acknowledge_relabel: ack,
    };
    // A module that stores amounts has no guard yet: refused.
    let err = w
        .projects
        .change_currency(&w.admin(), default_id(), change("EUR", false))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProjectsError::CurrencyGuardsMissing(vec!["amounts".to_owned()])
    );
    assert_eq!(
        err.error_code(),
        wrapt_core::ErrorCode::ProjectsCurrencyGuardsMissing
    );
    let guard = std::sync::Arc::new(support::FakeGuard {
        name: "amounts",
        blocks: true.into(),
    });
    w.guards.register(guard.clone());
    // A guard that blocks: refused, naming the module.
    let err = w
        .projects
        .change_currency(&w.admin(), default_id(), change("EUR", false))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProjectsError::CurrencyHasAmounts {
            module: "amounts".into(),
            reason: "3 priced deals".into()
        }
    );
    assert_eq!(
        err.error_code(),
        wrapt_core::ErrorCode::ProjectCurrencyHasAmounts
    );
    assert_eq!(
        w.projects
            .resolve(&w.admin(), "default")
            .await
            .unwrap()
            .project
            .currency,
        "USD"
    );
    // Invalid code, plain members.
    assert!(matches!(
        w.projects
            .change_currency(&w.admin(), default_id(), change("eur", true))
            .await
            .unwrap_err(),
        ProjectsError::Invalid(_)
    ));
    assert_eq!(
        w.projects
            .change_currency(&w.member(), default_id(), change("EUR", true))
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    // Acknowledged: the label changes, the acknowledgement is audited with the blocking module.
    let p = w
        .projects
        .change_currency(&w.admin(), default_id(), change("EUR", true))
        .await
        .unwrap();
    assert_eq!(p.currency, "EUR");
    let d = w.audit_details("projects.currency.change").await;
    assert_eq!(d["acknowledge_relabel"], true);
    assert_eq!(d["from"], "USD");
    assert_eq!(d["to"], "EUR");
    assert_eq!(d["blocked_by"], serde_json::json!(["amounts"]));
    // With nothing blocking, no acknowledgement is needed.
    guard.blocks.store(false, Ordering::SeqCst);
    let p = w
        .projects
        .change_currency(&w.admin(), default_id(), change("GBP", false))
        .await
        .unwrap();
    assert_eq!(p.currency, "GBP");
    // Same currency: no change.
    let same = w
        .projects
        .change_currency(&w.admin(), default_id(), change("GBP", false))
        .await
        .unwrap();
    assert_eq!(same.version, p.version);
    // The generic settings API has no key for it: the currency is a column.
    assert!(w.settings.registry().get("project.currency").is_none());
    assert!(w.settings.registry().get("projects.currency").is_none());
}

fn repo_req(external_id: &str, config: Option<serde_json::Value>) -> NewResource {
    NewResource {
        kind: "github_repo".into(),
        external_id: external_id.into(),
        connection_id: None,
        label: None,
        config,
    }
}

#[tokio::test]
async fn a_github_repo_binding_has_a_shape_a_default_branch_and_a_version() {
    let w = World::new().await;
    init_members(&w).await;
    let a = wrapt_projects_api::ResourceBindings::list(&w.projects, &w.admin(), default_id(), None)
        .await
        .unwrap();
    assert!(a.is_empty());
    for bad in [
        "acme",
        "acme/",
        "/web",
        "acme/web/x",
        "ac me/web",
        "-acme/web",
        "acme/..",
    ] {
        let err = w
            .projects
            .bind_resource(&w.admin(), default_id(), repo_req(bad, None))
            .await
            .unwrap_err();
        assert!(matches!(err, ProjectsError::Invalid(_)), "{bad}");
    }
    let bound = w
        .projects
        .bind_resource(&w.admin(), default_id(), repo_req("acme/web.app_2", None))
        .await
        .unwrap();
    assert_eq!(bound.version.get(), 1);
    assert_eq!(bound.config["base_branch"], "main");
    // The base branch given at bind time is kept, and is checked.
    let ok = w
        .projects
        .bind_resource(
            &w.admin(),
            default_id(),
            repo_req(
                "acme/api",
                Some(serde_json::json!({"base_branch": "release/1.x"})),
            ),
        )
        .await
        .unwrap();
    assert_eq!(ok.config["base_branch"], "release/1.x");
    let err = w
        .projects
        .bind_resource(
            &w.admin(),
            default_id(),
            repo_req("acme/bad", Some(serde_json::json!({"base_branch": "a..b"}))),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)));
    // The generic contract stays open-kind: an unknown well-formed kind binds.
    w.projects
        .bind_resource(
            &w.admin(),
            default_id(),
            NewResource {
                kind: "calendar".into(),
                external_id: "team@acme.example".into(),
                connection_id: None,
                label: None,
                config: None,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn only_the_base_branch_of_a_binding_is_editable() {
    use wrapt_projects_api::ResourcePatch;
    let w = World::new().await;
    init_members(&w).await;
    let bound = w
        .projects
        .bind_resource(&w.admin(), default_id(), repo_req("acme/web", None))
        .await
        .unwrap();
    let patch = |branch: &str| ResourcePatch {
        config: Some(serde_json::json!({ "base_branch": branch })),
        unsupported_fields: vec![],
    };
    let updated = w
        .projects
        .update_resource(
            &w.admin(),
            default_id(),
            bound.id,
            Some(bound.version),
            patch("develop"),
        )
        .await
        .unwrap();
    assert_eq!(updated.config["base_branch"], "develop");
    assert_eq!(updated.version.get(), 2);
    // A stale version is a conflict that names the current one.
    let err = w
        .projects
        .update_resource(
            &w.admin(),
            default_id(),
            bound.id,
            Some(bound.version),
            patch("x"),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ProjectsError::VersionConflict {
            current: updated.version
        }
    );
    // Other fields and other config keys are refused with 422.
    for bad in [
        ResourcePatch {
            config: None,
            unsupported_fields: vec!["external_id".into()],
        },
        ResourcePatch {
            config: Some(serde_json::json!({"base_branch": "main", "token": "x"})),
            unsupported_fields: vec![],
        },
        ResourcePatch {
            config: Some(serde_json::json!({"base_branch": "bad branch"})),
            unsupported_fields: vec![],
        },
        ResourcePatch {
            config: Some(serde_json::json!({})),
            unsupported_fields: vec![],
        },
    ] {
        let err = w
            .projects
            .update_resource(&w.admin(), default_id(), bound.id, None, bad)
            .await
            .unwrap_err();
        assert!(matches!(err, ProjectsError::Invalid(_)), "{err:?}");
    }
    // Members read but do not edit; an unknown id is not found.
    assert_eq!(
        w.projects
            .update_resource(&w.member(), default_id(), bound.id, None, patch("x"))
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    assert_eq!(
        w.projects
            .update_resource(
                &w.admin(),
                default_id(),
                wrapt_projects_api::ResourceId::from_uuid(uuid::Uuid::now_v7()),
                None,
                patch("x")
            )
            .await
            .unwrap_err(),
        ProjectsError::NotFound
    );
    assert!(
        w.audit_actions()
            .await
            .contains(&"projects.resource.update".to_owned())
    );
    // The read trait filters by kind.
    w.projects
        .bind_resource(
            &w.admin(),
            default_id(),
            NewResource {
                kind: "web_property".into(),
                external_id: "site".into(),
                connection_id: None,
                label: None,
                config: None,
            },
        )
        .await
        .unwrap();
    let repos = wrapt_projects_api::ResourceBindings::list(
        &w.projects,
        &w.member(),
        default_id(),
        Some("github_repo"),
    )
    .await
    .unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].config["base_branch"], "develop");
    let all =
        wrapt_projects_api::ResourceBindings::list(&w.projects, &w.member(), default_id(), None)
            .await
            .unwrap();
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn two_projects_helper_builds_the_expected_memberships() {
    let w = World::new().await;
    let t = w.two_projects().await;
    let slugs = |cx: wrapt_core::Ctx| {
        let w = &w;
        async move {
            let mut s: Vec<String> = w
                .projects
                .list(&cx, false)
                .await
                .unwrap()
                .into_iter()
                .map(|v| v.project.slug)
                .collect();
            s.sort();
            s
        }
    };
    assert_eq!(slugs(w.cx(t.alpha_member, Role::Member)).await, ["alpha"]);
    assert_eq!(slugs(w.cx(t.beta_member, Role::Member)).await, ["beta"]);
    assert_eq!(
        slugs(w.cx(t.both_member, Role::Member)).await,
        ["alpha", "beta"]
    );
    assert_eq!(slugs(w.cx(t.guest, Role::Guest)).await, ["alpha"]);
    // The workspace admin created both projects, so she is their project admin too.
    let admin = slugs(w.cx(t.workspace_admin, Role::Admin)).await;
    assert!(admin.iter().any(|s| s == "alpha") && admin.iter().any(|s| s == "beta"));
    assert_ne!(t.alpha, t.beta);
}

#[tokio::test]
async fn all_is_reserved_on_create_and_rename() {
    let w = World::new().await;
    w.force_isolation().await;
    let err = w
        .projects
        .create(&w.admin(), new_project("all", "Everything"))
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)), "{err:?}");
    let p = w
        .projects
        .create(&w.admin(), new_project("halcyon", "Halcyon"))
        .await
        .unwrap();
    let err = w
        .projects
        .update(
            &w.admin(),
            p.id,
            None,
            ProjectPatch {
                slug: Some("all".into()),
                ..ProjectPatch::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ProjectsError::Invalid(_)), "{err:?}");
}

/// Project A renames away from `alpha` while its transaction is held open (at the event insert);
/// meanwhile `claim` tries to take `alpha`. The old slug must stay with A.
async fn concurrent_claim_of_a_slug_being_released<F, Fut>(claim: F)
where
    F: FnOnce(wrapt_projects::Projects, wrapt_core::Ctx, ProjectId) -> Fut,
    Fut: std::future::Future<Output = Result<(), ProjectsError>> + Send + 'static,
{
    let w = World::new().await;
    w.force_isolation().await;
    let a = w
        .projects
        .create(&w.admin(), new_project("alpha", "Alpha"))
        .await
        .unwrap();
    let b = w
        .projects
        .create(&w.admin(), new_project("beta", "Beta"))
        .await
        .unwrap();
    // Hold A's rename open just before it commits.
    let mut hold = w.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE events.outbox IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let rename = {
        let (p, cx) = (w.projects.clone(), w.admin());
        tokio::spawn(async move {
            p.update(
                &cx,
                a.id,
                None,
                ProjectPatch {
                    slug: Some("gamma".into()),
                    ..ProjectPatch::default()
                },
            )
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let claimed = tokio::spawn(claim(w.projects.clone(), w.admin(), b.id));
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    hold.commit().await.unwrap();
    rename.await.unwrap().unwrap();
    let outcome = claimed.await.unwrap();
    assert_eq!(outcome, Err(ProjectsError::Taken("slug")));
    // The old link still reaches A, not a second project.
    let resolved = w.projects.resolve(&w.admin(), "alpha").await.unwrap();
    assert_eq!(resolved.project.id, a.id);
    assert_eq!(resolved.renamed_from.as_deref(), Some("alpha"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slug_being_renamed_away_cannot_be_created_by_another_project_concurrently() {
    concurrent_claim_of_a_slug_being_released(|p, cx, _| async move {
        p.create(&cx, new_project("alpha", "Newcomer"))
            .await
            .map(|_| ())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slug_being_renamed_away_cannot_be_taken_by_another_rename_concurrently() {
    concurrent_claim_of_a_slug_being_released(|p, cx, id| async move {
        p.update(
            &cx,
            id,
            None,
            ProjectPatch {
                slug: Some("alpha".into()),
                ..ProjectPatch::default()
            },
        )
        .await
        .map(|_| ())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_projects_cannot_bind_the_same_stripe_account_at_once() {
    let w = World::new().await;
    let t = w.two_projects().await;
    // Hold both bindings open just before their audit rows, so both pass the "bound elsewhere"
    // check before either commits.
    let mut hold = w.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE audit.entry IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let bind = |project: ProjectId| {
        let (p, cx) = (w.projects.clone(), w.admin());
        tokio::spawn(async move {
            p.bind_resource(
                &cx,
                project,
                NewResource {
                    kind: "stripe_account".into(),
                    external_id: "acct_fictional_1".into(),
                    connection_id: None,
                    label: None,
                    config: None,
                },
            )
            .await
        })
    };
    let (a, b) = (bind(t.alpha), bind(t.beta));
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    hold.commit().await.unwrap();
    let results = [a.await.unwrap(), b.await.unwrap()];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert!(
        results.contains(&Err(ProjectsError::ResourceInUse)),
        "{results:?}"
    );
    let bound: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM projects.resource_binding WHERE kind = 'stripe_account'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(bound, 1);
}

/// A guard that parks inside `blocks_change` until the test lets it go, so a writer can try to
/// start while the registry holds its locks.
struct ParkedGuard {
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl wrapt_projects_api::CurrencyGuard for ParkedGuard {
    fn module(&self) -> &str {
        "amounts"
    }
    async fn blocks_change(
        &self,
        _project: uuid::Uuid,
    ) -> Result<Option<wrapt_projects_api::GuardReason>, String> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(None)
    }
}

/// Takes the writers' shared lock the way a module's monetary write does.
async fn writer_lock(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(wrapt_projects_api::currency_lock_name(DEFAULT_PROJECT_ID))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn a_currency_change_is_ordered_against_the_writers_of_amounts() {
    use std::sync::Arc;
    use std::time::Duration;
    let change = |ack: bool| wrapt_projects_api::ChangeCurrency {
        currency: "EUR".to_owned(),
        acknowledge_relabel: ack,
    };
    // The writer first: the change waits for it, then the guard counts what it wrote.
    let w = World::new().await;
    init_members(&w).await;
    let guard = Arc::new(support::FakeGuard {
        name: "amounts",
        blocks: false.into(),
    });
    w.guards.register(guard.clone());
    let writer = writer_lock(w.test.admin()).await;
    let projects = w.projects.clone();
    let cx = w.admin();
    let changer = tokio::spawn(async move {
        projects
            .change_currency(&cx, default_id(), change(false))
            .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !changer.is_finished(),
        "the change must wait for the writer"
    );
    guard.blocks.store(true, Ordering::SeqCst); // the writer's amount
    writer.commit().await.unwrap();
    let err = changer.await.unwrap().unwrap_err();
    assert!(
        matches!(err, ProjectsError::CurrencyHasAmounts { .. }),
        "{err:?}"
    );

    // The changer first: the writer waits, then reads the new currency.
    let w = World::new().await;
    init_members(&w).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    w.guards.register(Arc::new(ParkedGuard {
        entered: entered.clone(),
        release: release.clone(),
    }));
    let projects = w.projects.clone();
    let cx = w.admin();
    let changer = tokio::spawn(async move {
        projects
            .change_currency(&cx, default_id(), change(false))
            .await
    });
    entered.notified().await;
    let pool = w.test.admin().clone();
    let writer = tokio::spawn(async move {
        let mut tx = writer_lock(&pool).await;
        let currency: String =
            sqlx::query_scalar("SELECT currency FROM projects.project WHERE id = $1")
                .bind(DEFAULT_PROJECT_ID)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.rollback().await.unwrap();
        currency
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!writer.is_finished(), "the writer must wait for the change");
    release.notify_one();
    changer.await.unwrap().unwrap();
    assert_eq!(writer.await.unwrap(), "EUR");
}

#[tokio::test]
async fn bind_idempotent_binds_once_and_reruns_converge_without_changing_a_binding() {
    use wrapt_projects_api::{BindOutcome, ResourceBindings};
    let w = World::new().await;
    init_members(&w).await;
    let sys = wrapt_core::Ctx::system("threads.projects_merge", w.clock.clone());
    let first = ResourceBindings::bind_idempotent(
        &w.projects,
        &sys,
        default_id(),
        "github_repo",
        "acme/app",
        serde_json::json!({"base_branch": "develop"}),
    )
    .await
    .unwrap();
    let BindOutcome::Bound(bound) = first else {
        panic!("the first call binds");
    };
    assert_eq!(bound.config["base_branch"], "develop");
    // A rerun, even with another base branch, is a no-op that returns the existing binding.
    let again = ResourceBindings::bind_idempotent(
        &w.projects,
        &sys,
        default_id(),
        "github_repo",
        "acme/app",
        serde_json::json!({"base_branch": "main"}),
    )
    .await
    .unwrap();
    let BindOutcome::AlreadyBound(existing) = again else {
        panic!("the second call is a no-op");
    };
    assert_eq!(existing.id, bound.id);
    assert_eq!(existing.config["base_branch"], "develop");
    let all = ResourceBindings::list(&w.projects, &sys, default_id(), Some("github_repo"))
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    // The same checks as `bind_resource` apply: a bad repo name is invalid.
    assert!(matches!(
        ResourceBindings::bind_idempotent(
            &w.projects,
            &sys,
            default_id(),
            "github_repo",
            "not a repo",
            serde_json::json!({}),
        )
        .await,
        Err(ProjectsError::Invalid(_))
    ));
    // An ordinary caller who is not an admin of the project may not bind.
    assert_eq!(
        ResourceBindings::bind_idempotent(
            &w.projects,
            &w.member(),
            default_id(),
            "github_repo",
            "acme/docs",
            serde_json::json!({}),
        )
        .await
        .unwrap_err(),
        ProjectsError::Forbidden
    );
}

#[tokio::test]
async fn the_directory_lists_a_persons_active_memberships_earliest_first() {
    use wrapt_projects_api::ProjectDirectory;
    let w = World::new().await;
    // Off: nobody is scoped, so there is nothing to choose from (callers use Default).
    let off = w.projects.memberships(ZOE.as_uuid()).await.unwrap();
    assert!(!off.isolation_on);
    assert!(off.projects.is_empty());
    let t = w.two_projects().await;
    let sam = w
        .projects
        .memberships(t.both_member.as_uuid())
        .await
        .unwrap();
    assert!(sam.isolation_on);
    assert_eq!(sam.projects, vec![t.alpha.as_uuid(), t.beta.as_uuid()]);
    // An archived project is not offered to background inserts.
    w.projects.archive(&w.admin(), t.alpha).await.unwrap();
    let sam = w
        .projects
        .memberships(t.both_member.as_uuid())
        .await
        .unwrap();
    assert_eq!(sam.projects, vec![t.beta.as_uuid()]);
}
