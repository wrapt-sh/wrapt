//! The authorization matrix of the registry (ADR-0009, ADR-0112; `authz_matrix.yaml`): role in the
//! workspace x role in the project x action, run through the real service. Every actor has a row
//! with every action, and an unknown action or actor fails the test. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};

use serde::Deserialize;
use support::{IVY, MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_projects_api::{
    ChangeCurrency, ModuleSetup, NewProject, NewResource, ProjectId, ProjectPatch, ProjectRole,
    ProjectsError, ProjectsService,
};
use wrapt_testkit::ctx_for;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Matrix {
    actions: Vec<String>,
    rows: Vec<Row>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    name: String,
    actor: String,
    expect: BTreeMap<String, String>,
}

const OUTSIDER: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_00ff));

/// The person the member-write action adds to and removes from Halcyon.
const SPARE: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_00fe));

fn outcome<T>(r: &Result<T, ProjectsError>) -> &'static str {
    match r {
        Ok(_) => "allow",
        Err(ProjectsError::NotFound) => "not_found",
        Err(ProjectsError::Forbidden | ProjectsError::StepUpRequired) => "forbidden",
        Err(ProjectsError::AgentUnsupported) => "agent_unsupported",
        Err(other) => panic!("a refusal outside the matrix: {other:?}"),
    }
}

fn actor_cx(w: &World, actor: &str) -> Ctx {
    let now = wrapt_core::time::Clock::now(w.clock.as_ref());
    let (user, role, kind) = match actor {
        "ws_admin" => (MAYA, Role::Admin, PrincipalKind::Session),
        "project_admin" => (ZOE, Role::Member, PrincipalKind::Session),
        "member" => (TOM, Role::Member, PrincipalKind::Session),
        "guest_member" => (IVY, Role::Guest, PrincipalKind::Session),
        "non_member" => (OUTSIDER, Role::Member, PrincipalKind::Session),
        "agent" => (MAYA, Role::Admin, PrincipalKind::Agent),
        other => panic!("unknown actor {other}"),
    };
    ctx_for(
        Principal::new(user, role, kind).with_auth_time(now),
        w.clock.clone(),
    )
}

static N: AtomicU32 = AtomicU32::new(0);

#[tokio::test]
async fn the_registry_matches_authz_matrix_yaml() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let matrix: Matrix = serde_norway::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    let w = World::with(&[], true).await;
    w.identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: SPARE,
            email: "spare@wrapt.example",
            handle: "@spare",
            display_name: "Spare Person",
            role: Role::Member,
        }])
        .await
        .unwrap();
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    w.projects
        .ensure_default_members(&w.system(), &users)
        .await
        .unwrap();
    w.all_ready();
    w.projects.activate_isolation(&w.admin()).await.unwrap();
    // Halcyon: Zoe admin, Tom member, Ivy a guest member; Maya is not a member.
    let halcyon = w
        .projects
        .create(
            &w.admin(),
            NewProject {
                slug: "halcyon".into(),
                name: "Halcyon".into(),
                description: String::new(),
                currency: None,
            },
        )
        .await
        .unwrap();
    let hid: ProjectId = halcyon.id;
    for (user, role) in [
        (ZOE, ProjectRole::Admin),
        (TOM, ProjectRole::Member),
        (IVY, ProjectRole::Member),
    ] {
        w.projects
            .add_member(&w.admin(), hid, user, role)
            .await
            .unwrap();
    }
    let spare = SPARE;
    let seeded = w
        .projects
        .bind_resource(
            &w.admin(),
            hid,
            NewResource {
                kind: "github_repo".into(),
                external_id: "acme/seeded".into(),
                connection_id: None,
                label: None,
                config: None,
            },
        )
        .await
        .unwrap();

    let mut seen_actors = Vec::new();
    let mut mismatches = Vec::new();
    for row in &matrix.rows {
        seen_actors.push(row.actor.clone());
        let mut expected: Vec<&String> = row.expect.keys().collect();
        expected.sort();
        let mut declared: Vec<&String> = matrix.actions.iter().collect();
        declared.sort();
        assert_eq!(
            expected, declared,
            "row `{}` must cover every action",
            row.name
        );
        for action in &matrix.actions {
            let cx = actor_cx(&w, &row.actor);
            let n = N.fetch_add(1, Ordering::SeqCst);
            let got = match action.as_str() {
                "read" => outcome(&w.projects.resolve(&cx, "halcyon").await),
                "list_all" => outcome(&w.projects.list(&cx, true).await),
                "create" => outcome(
                    &w.projects
                        .create(
                            &cx,
                            NewProject {
                                slug: format!("proj-{n}"),
                                name: format!("Proj {n}"),
                                description: String::new(),
                                currency: None,
                            },
                        )
                        .await,
                ),
                "update" => outcome(
                    &w.projects
                        .update(
                            &cx,
                            hid,
                            None,
                            ProjectPatch {
                                description: Some(format!("d{n}")),
                                ..ProjectPatch::default()
                            },
                        )
                        .await,
                ),
                "archive" => {
                    let r = w.projects.archive(&cx, hid).await;
                    if r.is_ok() {
                        w.projects.restore(&w.admin(), hid).await.unwrap();
                    }
                    outcome(&r)
                }
                "members_read" => outcome(&w.projects.members(&cx, hid).await),
                "members_write" => {
                    let r = w
                        .projects
                        .add_member(&cx, hid, spare, ProjectRole::Member)
                        .await;
                    if r.is_ok() {
                        w.projects
                            .remove_member(&w.admin(), hid, spare)
                            .await
                            .unwrap();
                    }
                    outcome(&r)
                }
                "module_switch" => outcome(&w.projects.set_module(&cx, hid, "crm", true).await),
                "module_setup" => outcome(
                    &w.projects
                        .finish_module_setup(&cx, hid, "crm", ModuleSetup::Skipped)
                        .await,
                ),
                "bind_resource" => outcome(
                    &w.projects
                        .bind_resource(
                            &cx,
                            hid,
                            NewResource {
                                kind: "github_repo".into(),
                                external_id: format!("acme/repo-{n}"),
                                connection_id: None,
                                label: None,
                                config: None,
                            },
                        )
                        .await,
                ),
                "edit_resource" => outcome(
                    &w.projects
                        .update_resource(
                            &cx,
                            hid,
                            seeded.id,
                            None,
                            wrapt_projects_api::ResourcePatch {
                                config: Some(serde_json::json!({"base_branch": "main"})),
                                unsupported_fields: vec![],
                            },
                        )
                        .await,
                ),
                "change_currency" => outcome(
                    &w.projects
                        .change_currency(
                            &cx,
                            hid,
                            ChangeCurrency {
                                currency: "USD".into(),
                                acknowledge_relabel: false,
                            },
                        )
                        .await,
                ),
                "activate" => outcome(&w.projects.activate_isolation(&cx).await),
                other => panic!("unknown action {other}"),
            };
            let want = &row.expect[action];
            if got != want {
                mismatches.push(format!(
                    "{} / {action}: expected {want}, got {got}",
                    row.name
                ));
            }
        }
    }
    seen_actors.sort();
    assert_eq!(
        seen_actors,
        [
            "agent",
            "guest_member",
            "member",
            "non_member",
            "project_admin",
            "ws_admin"
        ],
        "every actor has exactly one row"
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}
