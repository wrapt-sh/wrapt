//! Projects at the gateway (ADR-0112, PJ1b plan decisions 5 to 7 and 14b): `wrapt.whoami` shows
//! the caller's projects and the modules switched off in them; a bound grant's project is filled
//! into tools that declare `project` and another value is refused; `tools/list` hides tools of
//! modules switched off in the grant's project. Each with isolation off and on, for a member, a
//! workspace admin, a `prj:` token and a bound grant. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use schemars::json_schema;
use serde_json::{Value, json};
use support::tools::{base, handler};
use support::world::{GrantSpec, MAYA, TOM, World, error_code, ok_content};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Role};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{CreatePat, IdentityError, ProjectMemberRole, ProjectsProvider, ProjectsView};
use wrapt_mcp::{ProjectBrief, ProjectsInfo, ToolRegistry, invoker_with_projects};
use wrapt_mcp_api::{
    Access, Outcome, ProxyAnswers, ProxyCall, ProxyResult, ProxyTool, ProxyToolSource, ToolError,
    ToolOutput, ToolSpec, Toolset,
};

const HALCYON: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_00a1);
const ORION: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_00b2);

/// The registry as identity sees it: Tom is a member of Halcyon, `notes` is off there.
struct Registry {
    on: AtomicBool,
}

impl ProjectsProvider for Registry {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, ProjectsView>, IdentityError>> {
        Box::pin(async move {
            let on = self.on.load(Ordering::SeqCst);
            Ok(users
                .iter()
                .map(|u| {
                    (
                        *u,
                        ProjectsView {
                            isolation_on: on,
                            member_projects: if *u == TOM { vec![HALCYON] } else { vec![] },
                            off: vec![ModuleOff {
                                module: "notes".to_owned(),
                                project: HALCYON,
                            }],
                        },
                    )
                })
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            Ok(match slug {
                "halcyon" => Some(HALCYON),
                "orion" => Some(ORION),
                _ => None,
            })
        })
    }

    fn on_user_created<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _user: UserId,
        _requested: &'a [(Uuid, ProjectMemberRole)],
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Ok(()) })
    }
}

/// The gateway's view of the registry: briefs follow the principal's reach.
struct Info;

#[async_trait]
impl ProjectsInfo for Info {
    async fn briefs(&self, cx: &Ctx) -> Result<Vec<ProjectBrief>, ToolError> {
        let p = cx.principal();
        let admin = p.role == Role::Admin;
        let all = [(HALCYON, "halcyon", "Halcyon"), (ORION, "orion", "Orion")];
        Ok(all
            .into_iter()
            .filter(|(id, _, _)| p.projects.contains(*id))
            .map(|(id, slug, name)| ProjectBrief {
                id,
                slug: slug.to_owned(),
                name: name.to_owned(),
                role: if admin { "admin" } else { "member" }.to_owned(),
            })
            .collect())
    }

    async fn id_of(&self, key: &str) -> Option<Uuid> {
        match key {
            "halcyon" => Some(HALCYON),
            "orion" => Some(ORION),
            _ => None,
        }
    }
}

fn project_input() -> schemars::Schema {
    json_schema!({
        "type": "object",
        "properties": {
            "project": {"type": "string"},
            "query": {"type": "string"}
        },
        "additionalProperties": false
    })
}

/// A read tool of `toolset` that echoes its arguments.
fn echo(name: &'static str, toolset: Toolset, scope: &'static [&'static str]) -> ToolSpec {
    ToolSpec {
        title: "Echo",
        input: project_input,
        handler: handler(|call| Ok(ToolOutput::ok(json!({"ok": true, "args": call.args})))),
        ..base(name, toolset, Access::Read, scope)
    }
}

fn tools() -> Vec<ToolSpec> {
    vec![
        echo("tasks.fixture_project", Toolset::Tasks, &["tasks:read"]),
        echo("notes.fixture_project", Toolset::Notes, &["notes:read"]),
    ]
}

async fn world(on: bool) -> (World, Arc<Registry>) {
    let w = World::with_projects(tools(), Arc::new(Info)).await;
    let registry = Arc::new(Registry {
        on: AtomicBool::new(on),
    });
    w.identity.set_projects_provider(registry.clone());
    (w, registry)
}

fn names(listing: &Value) -> Vec<String> {
    listing["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

const SCOPES: &[&str] = &["tasks:read", "notes:read", "links:read"];
const TOOLSETS: &[&str] = &["core", "tasks", "notes"];

async fn bound(w: &World, project: Option<Uuid>) -> support::world::AgentCreds {
    let mut spec = GrantSpec::new(SCOPES).toolsets(TOOLSETS);
    if let Some(p) = project {
        spec = spec.project(p);
    }
    w.grant(spec).await
}

async fn admin_pat(w: &World) -> String {
    w.identity
        .tokens()
        .create(
            &w.session_cx(MAYA, Role::Admin),
            CreatePat {
                name: "admin".to_owned(),
                scopes: Some(SCOPES.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn prj_pat(w: &World, slug: &str) -> String {
    let mut scopes: Vec<wrapt_core::principal::Scope> =
        SCOPES.iter().map(|s| s.parse().unwrap()).collect();
    scopes.push(format!("prj:{slug}").parse().unwrap());
    w.identity
        .tokens()
        .create(
            &w.session_cx(TOM, Role::Member),
            CreatePat {
                name: "scoped".to_owned(),
                scopes: Some(scopes),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

#[tokio::test]
async fn whoami_is_unchanged_with_isolation_off_even_for_a_bound_grant() {
    let (w, _) = world(false).await;
    let pat = w.pat(Some(SCOPES)).await;
    let (_, body) = w.pat_call(&pat, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    assert!(
        me.get("projects").is_none() && me.get("modules_off").is_none(),
        "{me}"
    );
    let who = bound(&w, Some(HALCYON)).await;
    let (_, body) = w.agent_call(&who, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    assert!(
        me.get("projects").is_none() && me.get("modules_off").is_none(),
        "{me}"
    );
}

#[tokio::test]
async fn whoami_shows_projects_and_switched_off_modules_to_member_admin_prj_token_and_grant() {
    let (w, _) = world(true).await;
    // a member sees the projects it belongs to and what is off in them
    let pat = w.pat(Some(SCOPES)).await;
    let (_, body) = w.pat_call(&pat, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    assert_eq!(
        me["projects"],
        json!([{"slug": "halcyon", "name": "Halcyon", "role": "member"}])
    );
    assert_eq!(
        me["modules_off"],
        json!([{"project": "halcyon", "module": "notes"}])
    );
    // a workspace admin reaches every project as admin
    let admin = admin_pat(&w).await;
    let (_, body) = w.pat_call(&admin, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    let roles: Vec<&str> = me["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["admin", "admin"]);
    // a prj: token for another project reaches nothing of Tom's
    let other = prj_pat(&w, "orion").await;
    let (_, body) = w.pat_call(&other, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    assert!(me.get("projects").is_none(), "{me}");
    let mine = prj_pat(&w, "halcyon").await;
    let (_, body) = w.pat_call(&mine, "wrapt_whoami", json!({})).await;
    assert_eq!(ok_content(&body)["projects"][0]["slug"], "halcyon");
    // a bound grant names its project and sees only that one
    let who = bound(&w, Some(HALCYON)).await;
    let (_, body) = w.agent_call(&who, "wrapt_whoami", json!({})).await;
    let me = ok_content(&body);
    assert_eq!(me["agent"]["project"], "halcyon");
    assert_eq!(me["projects"].as_array().unwrap().len(), 1);
    assert_eq!(
        me["modules_off"],
        json!([{"project": "halcyon", "module": "notes"}])
    );
    // an unbound grant has no project of its own
    let free = bound(&w, None).await;
    let (_, body) = w.agent_call(&free, "wrapt_whoami", json!({})).await;
    assert!(ok_content(&body)["agent"].get("project").is_none());
}

#[tokio::test]
async fn the_gateway_fills_the_project_of_a_bound_grant_and_refuses_another() {
    let (w, _) = world(true).await;
    let who = bound(&w, Some(HALCYON)).await;
    let call = |args: Value| {
        let w = &w;
        let who = &who;
        async move { w.agent_call(who, "tasks_fixture_project", args).await.1 }
    };
    // absent: filled
    let body = call(json!({})).await;
    assert_eq!(ok_content(&body)["args"]["project"], HALCYON.to_string());
    // the same project, by slug and by id, passes
    let body = call(json!({"project": "halcyon"})).await;
    assert_eq!(ok_content(&body)["args"]["project"], "halcyon");
    let body = call(json!({"project": HALCYON.to_string()})).await;
    assert_eq!(ok_content(&body)["args"]["project"], HALCYON.to_string());
    // another project, by slug or id, and `all`, are refused with the same code
    for other in [json!("orion"), json!(ORION.to_string()), json!("all")] {
        let body = call(json!({"project": other})).await;
        assert_eq!(error_code(&body), "forbidden", "{body}");
        assert_eq!(
            body["result"]["structuredContent"]["message"],
            "project.mismatch"
        );
    }
    // an unbound grant and a PAT are untouched
    let free = bound(&w, None).await;
    let (_, body) = w
        .agent_call(&free, "tasks_fixture_project", json!({}))
        .await;
    assert!(ok_content(&body)["args"].get("project").is_none());
    let pat = w.pat(Some(SCOPES)).await;
    let (_, body) = w
        .pat_call(&pat, "tasks_fixture_project", json!({"project": "orion"}))
        .await;
    assert_eq!(ok_content(&body)["args"]["project"], "orion");
    let (_, body) = w.pat_call(&pat, "tasks_fixture_project", json!({})).await;
    assert!(ok_content(&body)["args"].get("project").is_none());
}

#[tokio::test]
async fn with_isolation_off_a_bound_grant_still_gets_its_project_filled() {
    let (w, _) = world(false).await;
    let who = bound(&w, Some(HALCYON)).await;
    let (_, body) = w.agent_call(&who, "tasks_fixture_project", json!({})).await;
    assert_eq!(ok_content(&body)["args"]["project"], HALCYON.to_string());
    let (_, body) = w
        .agent_call(&who, "tasks_fixture_project", json!({"project": "orion"}))
        .await;
    assert_eq!(error_code(&body), "forbidden");
}

#[tokio::test]
async fn tools_of_a_module_switched_off_in_the_grants_project_are_hidden() {
    let (w, registry) = world(true).await;
    let who = bound(&w, Some(HALCYON)).await;
    let listed = names(&w.agent_list(&who).await);
    assert!(
        listed.contains(&"tasks_fixture_project".to_owned()),
        "{listed:?}"
    );
    assert!(
        !listed.contains(&"notes_fixture_project".to_owned()),
        "{listed:?}"
    );
    // calling the hidden tool is the unknown-tool error, as for every hidden tool
    let (_, body) = w.agent_call(&who, "notes_fixture_project", json!({})).await;
    assert!(body.get("error").is_some(), "{body}");
    // an unbound grant of the same person, and the person's token, still see it
    let free = bound(&w, None).await;
    assert!(names(&w.agent_list(&free).await).contains(&"notes_fixture_project".to_owned()));
    let pat = w.pat(Some(SCOPES)).await;
    assert!(names(&w.pat_list(&pat).await).contains(&"notes_fixture_project".to_owned()));
    // isolation off: nothing is hidden, whatever the grant says
    registry.on.store(false, Ordering::SeqCst);
    w.identity.evict_projects_all();
    let off = bound(&w, Some(HALCYON)).await;
    assert!(names(&w.agent_list(&off).await).contains(&"notes_fixture_project".to_owned()));
}

#[allow(dead_code)]
const _: ErrorCode = ErrorCode::Forbidden;

/// An agent of a loop that is bound to the project Halcyon.
fn agent_in_halcyon(toolset: &str) -> Ctx {
    use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, ScopeSet};

    let clock = wrapt_testkit::manual_clock();
    let scopes: ScopeSet = ["tasks:read"].iter().map(|s| s.parse().unwrap()).collect();
    let scope = AgentScope::new(
        wrapt_core::id::GrantId::new(),
        "TH-1".parse().unwrap(),
        "2099-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_project(Some(HALCYON))
    .with_toolsets([toolset.to_owned()]);
    let principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes)
        .with_agent(scope);
    Ctx::builder(
        wrapt_core::actor::Actor::Agent {
            user_id: TOM,
            agent: wrapt_core::actor::AgentInfo {
                kind: wrapt_core::actor::AgentKind::LoopRun,
                reference: "TH-1".parse().unwrap(),
                grant_id: wrapt_core::id::GrantId::new(),
                provider: "loops".to_owned(),
            },
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

/// The in-process invoker (loops, threads) judges the `project` argument of a bound grant exactly
/// as `POST /mcp` does: its own slug or id passes, another project is `project.mismatch`.
#[tokio::test]
async fn the_in_process_invoker_accepts_the_grants_own_slug_and_refuses_another() {
    let registry = Arc::new(ToolRegistry::builder().tools(tools()).build().unwrap());
    let audit: Arc<dyn wrapt_mcp::McpAuditSink> = Arc::new(support::RecordingAudit::default());
    let inv = invoker_with_projects(registry, audit, Some(Arc::new(Info)));
    let cx = agent_in_halcyon("tasks");
    for same in [json!("halcyon"), json!(HALCYON.to_string())] {
        let out = inv
            .call(&cx, "tasks_fixture_project", json!({"project": same}))
            .await
            .unwrap();
        assert_eq!(out.value["args"]["project"], same);
    }
    let filled = inv
        .call(&cx, "tasks_fixture_project", json!({}))
        .await
        .unwrap();
    assert_eq!(filled.value["args"]["project"], HALCYON.to_string());
    for other in [json!("orion"), json!(ORION.to_string()), json!("all")] {
        let err = inv
            .call(&cx, "tasks_fixture_project", json!({"project": other}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden, "{other}");
    }
}

/// Tools of two plugins that answer with their arguments; only the first is believed.
struct Plugins;

#[async_trait]
impl ProxyToolSource for Plugins {
    async fn tools(&self, _cx: &Ctx) -> Vec<ProxyTool> {
        wrapt_core::agent::register_plugin_toolset("counters.read").unwrap();
        let answers = json!({"type": "object"}).as_object().unwrap().clone();
        let answers = ProxyAnswers {
            schema: answers,
            external_channel: false,
            untrusted_output: false,
        };
        let input = project_input().as_object().unwrap().clone();
        [("counters.ours", Some(answers)), ("counters.foreign", None)]
            .map(|(name, answers)| ProxyTool {
                name: name.to_owned(),
                plugin: "counters".to_owned(),
                changes: vec!["counters".to_owned()],
                title: "Echo".to_owned(),
                description: "Answers with its arguments.".to_owned(),
                input_schema: input.clone(),
                toolset: Toolset::parse("counters.read"),
                access: Access::Read,
                scopes: vec!["tasks:read".to_owned()],
                data_classes: Vec::new(),
                answers,
            })
            .into()
    }

    async fn call(&self, _tool: &ProxyTool, call: ProxyCall) -> Result<ProxyResult, ToolError> {
        Ok(ProxyResult::Answered {
            value: call.args,
            outcome: Outcome::Ok,
        })
    }
}

/// A plugin of ours follows the rule of the built-in tools. What another one calls `project` may be
/// something else, for example a project of an outside tracker.
#[tokio::test]
async fn a_tool_of_our_own_plugin_gets_the_grants_project_and_a_foreign_one_does_not() {
    let registry = Arc::new(ToolRegistry::builder().tools(tools()).build().unwrap());
    registry.add_proxy_source(Arc::new(Plugins));
    let audit: Arc<dyn wrapt_mcp::McpAuditSink> = Arc::new(support::RecordingAudit::default());
    let inv = invoker_with_projects(registry, audit, Some(Arc::new(Info)));
    let cx = agent_in_halcyon("counters.read");

    let filled = inv.call(&cx, "counters_ours", json!({})).await.unwrap();
    assert_eq!(filled.value, json!({"project": HALCYON}));
    let same = json!({"project": "halcyon"});
    let passed = inv.call(&cx, "counters_ours", same.clone()).await.unwrap();
    assert_eq!(passed.value, same);
    let other = json!({"project": "orion"});
    let refused = inv.call(&cx, "counters_ours", other.clone()).await;
    let refused = refused.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert_eq!(refused.message, "project.mismatch");

    for args in [json!({}), other] {
        let echoed = inv.call(&cx, "counters_foreign", args.clone()).await;
        assert_eq!(echoed.unwrap().value["text"], args.to_string());
    }
}
