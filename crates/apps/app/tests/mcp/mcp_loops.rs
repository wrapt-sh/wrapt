//! The Loops MCP tools and the in-process tool invoker on the assembled app (AG7 D9, §5.7):
//! `tools/list` snapshots for a PAT and an agent profile, a call over `POST /mcp`, and the same
//! tools served to a worker process through `Platform::tools`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::mcp::{audit_rows, call, list, ok_content, pat};
use support::{
    MAYA, TestApp, body_json, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, Principal, PrincipalKind, Role, Scope, ScopeLevel, ScopeSet,
};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";

async fn app(role: ProcessRole) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, role, vec![]).await;
    load_fixture_people(&t).await;
    t
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

fn cx(t: &TestApp, principal: Principal, actor: Actor) -> Ctx {
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(actor, principal, clock).build().unwrap()
}

/// A PAT of Maya's with `list`.
fn pat_cx(t: &TestApp, list: &[&str]) -> Ctx {
    cx(
        t,
        Principal::new(MAYA, Role::Admin, PrincipalKind::Pat).with_scopes(scopes(list)),
        Actor::User { user_id: MAYA },
    )
}

/// The agent of the run `L-1/run-1` with `toolsets` and `list`.
fn agent_cx(t: &TestApp, toolsets: &[&str], list: &[&str]) -> Ctx {
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: "L-1/run-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "loops".to_owned(),
    };
    let scope = AgentScope::new(
        info.grant_id,
        info.reference.clone(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    )
    .with_toolsets(toolsets.iter().copied());
    let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Agent)
        .with_scopes(scopes(list))
        .with_agent(scope);
    cx(
        t,
        principal,
        Actor::Agent {
            user_id: MAYA,
            agent: info,
        },
    )
}

fn loops_tools(body: &Value) -> Value {
    let tools: Vec<Value> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["name"].as_str().unwrap().starts_with("loops_"))
        .cloned()
        .collect();
    Value::Array(tools)
}

macro_rules! snapshot {
    ($name:literal, $value:expr) => {
        insta::with_settings!({prepend_module_to_snapshot => false, snapshot_path => "snapshots"}, {
            insta::assert_json_snapshot!($name, $value);
        });
    };
}

#[tokio::test]
async fn a_pat_lists_the_loops_tools_over_http() {
    let t = app(ProcessRole::Server).await;
    let app = http_app(&t);
    let token = pat(&t, MAYA).await;
    let res = send(&app, list(HOST, Some(&token)), None).await;
    let body = body_json(res).await;
    snapshot!("mcp_loops_pat_list", loops_tools(&body));
}

#[tokio::test]
async fn an_agent_with_the_loops_toolsets_sees_the_eight_tools_and_without_them_none() {
    let t = app(ProcessRole::Server).await;
    let granted = agent_cx(
        &t,
        &["loops", "loops-write"],
        &["loops:read", "loops:write"],
    );
    let listed = t.app.platform.tools.tools(&granted).await;
    let tools: Vec<Value> = listed
        .iter()
        .filter(|i| i.name.starts_with("loops."))
        .map(|i| {
            json!({
                "name": i.name,
                "wire_name": i.wire_name,
                "title": i.title,
                "description": i.description,
                "toolset": i.toolset.id(),
                "access": format!("{:?}", i.access),
                "data_classes": i.data_classes.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                "untrusted_output": i.untrusted_output,
                "input_schema": i.input_schema,
            })
        })
        .collect();
    assert_eq!(tools.len(), 8);
    snapshot!("mcp_loops_agent_list", tools);

    // Reads only: the write toolset is not granted. Without the module scope: nothing.
    let reads = agent_cx(&t, &["loops"], &["loops:read", "loops:write"]);
    let names: Vec<String> = t
        .app
        .platform
        .tools
        .tools(&reads)
        .await
        .into_iter()
        .map(|i| i.name)
        .filter(|n| n.starts_with("loops."))
        .collect();
    assert_eq!(
        names,
        [
            "loops.get",
            "loops.get_run",
            "loops.list",
            "loops.list_runs"
        ]
    );
    let scoped_out = agent_cx(&t, &["loops", "loops-write"], &["tasks:read"]);
    // Without the module scopes only the run's own report tool remains (it needs none).
    let left: Vec<String> = t
        .app
        .platform
        .tools
        .tools(&scoped_out)
        .await
        .into_iter()
        .map(|i| i.name)
        .filter(|n| n.starts_with("loops."))
        .collect();
    assert_eq!(left, ["loops.report_run"]);
}

#[tokio::test]
async fn loops_list_answers_over_http_with_the_service_bound_late() {
    let t = app(ProcessRole::Server).await;
    let app = http_app(&t);
    let token = pat(&t, MAYA).await;
    let res = send(
        &app,
        call(HOST, Some(&token), "loops_list", json!({})),
        None,
    )
    .await;
    let body = body_json(res).await;
    let out = ok_content(&body);
    assert_eq!(out["items"], json!([]));
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn a_worker_process_serves_the_same_tools_in_process_and_audits_them() {
    let t = app(ProcessRole::Worker).await;
    let reader = pat_cx(&t, &["loops:read"]);
    let tools = t.app.platform.tools.tools(&reader).await;
    assert!(tools.iter().any(|i| i.name == "loops.list"));
    assert!(tools.iter().any(|i| i.name == "wrapt.whoami"));
    assert!(tools.iter().all(|i| !i.name.starts_with("loops.run")));

    let out = t
        .app
        .platform
        .tools
        .call(&reader, "loops_list", json!({"limit": 5}))
        .await
        .unwrap();
    assert_eq!(out.value["items"], json!([]));

    // A write tool is hidden from a reader; an invalid argument is a validation error.
    let hidden = t
        .app
        .platform
        .tools
        .call(
            &reader,
            "loops_run",
            json!({"idempotency_key": "k", "ref": "L-1"}),
        )
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
    let invalid = t
        .app
        .platform
        .tools
        .call(&reader, "loops_list", json!({"limit": 0}))
        .await
        .unwrap_err();
    assert_eq!(invalid.code, ErrorCode::ValidationFailed);

    // Each call left one `agent_call` audit row.
    let rows = audit_rows(&t).await;
    let outcomes: Vec<(&str, &str)> = rows
        .iter()
        .map(|r| (r.details["tool"].as_str().unwrap(), r.outcome.as_str()))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("loops.list", "success"),
            ("<unknown>", "denied"),
            ("loops.list", "failed")
        ]
    );
}

#[tokio::test]
async fn the_loops_directory_is_registered_and_a_subject_without_a_live_run_has_no_policy() {
    let t = app(ProcessRole::Worker).await;
    let system = Ctx::system("test", t.clock.clone());
    // Loops answers `None` (no live run), the composite asks the others and finds none, and
    // there are no sandbox entries for loop runs.
    for subject in ["L-1/run-1", "TH-1"] {
        assert_eq!(
            t.app
                .platform
                .egress
                .policy_for_subject(&system, subject)
                .await
                .unwrap(),
            None,
            "{subject}"
        );
    }
    assert!(
        t.app
            .platform
            .egress
            .sandboxes(&system)
            .await
            .unwrap()
            .is_empty()
    );

    // So the internet tools refuse a run that is not live, before any request leaves.
    let run = agent_cx(&t, &["internet"], &["internet:read"]);
    let refused = t
        .app
        .platform
        .tools
        .call(&run, "internet_fetch", json!({"url": "https://docs.rs/"}))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert_eq!(refused.message, "no egress policy");
}

// ---- the grant the engine issues ----

/// The context of a grant issued with exactly what `prepare` puts in a run's grant
/// (`grant_parts`), resolved from its token the way the sandbox listener resolves it.
async fn run_grant_cx(t: &TestApp, subject: &str, sandbox: &str) -> Ctx {
    use wrapt_loops_api::{LoopClass, LoopDefinition, ReadsDecl};

    let def = LoopDefinition {
        class: Some(LoopClass::Sandbox),
        instructions: "Look at the open tasks.".to_owned(),
        reads: ReadsDecl::default(),
        ..LoopDefinition::default()
    };
    let allowed: Vec<String> = ["toolset:core", "toolset:tasks", "tool:loops.report_run"]
        .map(str::to_owned)
        .to_vec();
    grant_cx_of(
        t,
        subject,
        sandbox,
        &def,
        &allowed,
        &json!({"*": {"mode": "deny"}}),
    )
    .await
}

/// As [`run_grant_cx`], for the run of a loop with this definition, tool list and policies.
async fn grant_cx_of(
    t: &TestApp,
    subject: &str,
    sandbox: &str,
    def: &wrapt_loops_api::LoopDefinition,
    allowed: &[String],
    policies: &Value,
) -> Ctx {
    use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
    use wrapt_core::time::Timestamp;
    use wrapt_db::Tx;
    use wrapt_identity::{Binding, NewAgentGrant};
    use wrapt_loops_api::RunMode;

    let (scopes, toolsets, policies) =
        wrapt_loops::grant_parts(def, allowed, RunMode::Normal, policies);
    let cx = support::session_cx(t, MAYA, Role::Admin, 60);
    let expires_at = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let identity = &t.app.platform.identity;
    let mut tx = Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: MAYA,
                subject: subject.parse().unwrap(),
                scopes: scopes.iter().map(|s| s.parse().unwrap()).collect(),
                data_classes: vec![],
                resource_limit: None,
                toolsets,
                policies,
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at,
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap()
        .token;
    let who = Authenticator::authenticate(
        identity,
        &Credentials {
            listener: Listener::Sandbox,
            session: None,
            authorization: Some(Authorization::Bearer(token)),
            client_ip: None,
            sandbox: Some(sandbox.to_owned()),
        },
    )
    .await
    .unwrap();
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(who.actor(), (*who.principal).clone(), clock)
        .build()
        .unwrap()
}

async fn run_summary(t: &TestApp) -> Option<String> {
    sqlx::query_scalar("SELECT summary FROM loops.run ORDER BY started_at DESC LIMIT 1")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_run_grant_as_the_engine_issues_it_reports_its_own_run_and_nothing_else_in_loops() {
    let t = app(ProcessRole::Server).await;
    let sys = Ctx::system("loops.composed.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &sys, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    // A running test run, started as Maya.
    let maya = pat_cx(
        &t,
        &[
            "loops:read",
            "loops:write",
            "tasks:read",
            "notes:read",
            "notes:write",
        ],
    );
    let tools = &t.app.platform.tools;
    let made = tools
        .call(
            &maya,
            "loops_create",
            json!({"idempotency_key": "c1", "name": "Fictional run loop",
                   "definition": {"instructions": "Triage the open errors."}}),
        )
        .await
        .unwrap();
    let key = made.value["ref"].as_str().unwrap_or("L-1").to_owned();
    let started = tools
        .call(
            &maya,
            "loops_run",
            json!({"idempotency_key": "r1", "ref": key, "mode": "test"}),
        )
        .await
        .unwrap();
    let run_ref = started.value["ref"].as_str().unwrap().to_owned();

    // The engine has not picked it up in this test; the report needs it running.
    sqlx::query("UPDATE loops.run SET status = 'running', started_at = now()")
        .execute(t.test.admin())
        .await
        .unwrap();

    let own = run_grant_cx(&t, &run_ref, "sbx-run").await;
    let names: Vec<String> = tools
        .tools(&own)
        .await
        .into_iter()
        .map(|i| i.wire_name)
        .collect();
    assert!(names.contains(&"loops_report_run".to_owned()), "{names:?}");
    for hidden in ["loops_create", "loops_update", "loops_run"] {
        assert!(!names.contains(&hidden.to_owned()), "{hidden} is listed");
    }

    // Its own run: reported.
    let done = tools
        .call(
            &own,
            "loops_report_run",
            json!({"idempotency_key": "p1", "summary": "Triaged 3 errors."}),
        )
        .await
        .unwrap();
    assert_eq!(done.value["reported"], true);
    assert_eq!(run_summary(&t).await.as_deref(), Some("Triaged 3 errors."));

    // The grant does not open the other loops writes.
    for (tool, arguments) in [
        (
            "loops_create",
            json!({"idempotency_key": "c2", "name": "Other", "definition": {"instructions": "x"}}),
        ),
        (
            "loops_update",
            json!({"idempotency_key": "u", "ref": key, "expected_version": 1,
                   "definition": {"instructions": "x"}}),
        ),
        ("loops_run", json!({"idempotency_key": "r2", "ref": key})),
    ] {
        let refused = tools.call(&own, tool, arguments).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::NotFound, "{tool}");
    }

    // Another run's grant cannot report this run.
    let other = run_grant_cx(&t, "L-1/run-9", "sbx-other").await;
    let refused = tools
        .call(
            &other,
            "loops_report_run",
            json!({"idempotency_key": "p2", "run_ref": run_ref, "summary": "Not mine."}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert_eq!(run_summary(&t).await.as_deref(), Some("Triaged 3 errors."));
}

/// Two loops of Maya with one run each, and their references.
async fn two_runs(t: &TestApp) -> [String; 2] {
    let sys = Ctx::system("loops.composed.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &sys)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(&t.app.platform.db, &sys, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let maya = pat_cx(
        t,
        &[
            "loops:read",
            "loops:write",
            "tasks:read",
            "notes:read",
            "notes:write",
        ],
    );
    let tools = &t.app.platform.tools;
    let mut runs = Vec::new();
    for n in 1..=2 {
        let made = tools
            .call(
                &maya,
                "loops_create",
                json!({"idempotency_key": format!("c{n}"), "name": format!("Fictional loop {n}"),
                       "definition": {"instructions": "Triage the open errors."}}),
            )
            .await
            .unwrap();
        let started = tools
            .call(
                &maya,
                "loops_run",
                json!({"idempotency_key": format!("r{n}"), "ref": made.value["loop"]["ref"],
                       "mode": "test"}),
            )
            .await
            .unwrap();
        runs.push(started.value["ref"].as_str().unwrap().to_owned());
    }
    runs.try_into().unwrap()
}

/// A run writes tasks with itself as the source (`RunWriter::suggest_task`). Its grant holds no
/// right to read loops, and Tasks refused every such task: "the source is unavailable".
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_run_makes_a_task_with_itself_as_the_source_and_reads_no_loop() {
    use wrapt_loops_api::{LoopClass, LoopDefinition, OutputPolicyMode};
    use wrapt_tasks_api::TasksError;

    let t = app(ProcessRole::Server).await;
    let [own, other] = two_runs(&t).await;
    let mut def = LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Make a task of every open error.".to_owned(),
        writes: vec!["tasks.create_task".to_owned()],
        ..LoopDefinition::default()
    };
    def.output.policy = OutputPolicyMode::Direct;
    let run = grant_cx_of(
        &t,
        &own,
        "sbx-task",
        &def,
        &wrapt_loops::frozen_allowed_tools(&def),
        &wrapt_loops::frozen_policies(&def),
    )
    .await;
    let loops = "loops".parse().unwrap();
    let scopes = run.principal().scopes.as_ref().unwrap();
    assert!(!scopes.grants_module(loops, ScopeLevel::Read));

    // As the writer calls it: the grant's context, and the reference as the source.
    let tasks = wrapt_app::modules::tasks::service(&t.app.platform);
    let task = |key: &str, source: &str| {
        serde_json::from_value(
            json!({"idempotency_key": key, "title": "Look at the fictional error",
                   "mode": "suggest", "source": {"ref": source}}),
        )
        .unwrap()
    };
    let made = tasks.create(&run, task("t1", &own)).await;
    let made = made.unwrap_or_else(|e| panic!("{e:?}"));
    let (reference, linked): (String, String) = sqlx::query_as(
        "SELECT t.source_ref, 'L-' || p.number || '/run-' || e.child_number \
         FROM tasks.task t \
         JOIN graph.link l ON l.from_id = t.id AND l.kind = 'created_from' \
         JOIN graph.entity e ON e.id = l.to_id \
         JOIN graph.entity p ON p.id = e.parent_id",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap_or_else(|e| panic!("{e}: {made:?}"));
    assert_eq!(
        (reference.as_str(), linked.as_str()),
        (own.as_str(), own.as_str())
    );

    // The run of another loop, and the run's own loop, stay as closed as before.
    let own_loop = own.split('/').next().unwrap();
    for (key, source) in [("t2", other.as_str()), ("t3", own_loop)] {
        match tasks.create(&run, task(key, source)).await {
            Err(TasksError::Invalid(fields)) => {
                assert_eq!(fields[0].message, "the source is unavailable", "{source}");
            }
            answer => panic!("{source}: {answer:?}"),
        }
    }
}

/// Naming the own run as the source lifts one check, the right to read loops. The person's rights,
/// the agent's projects and its limits decide as for every source, and a refusal does not tell
/// that the run exists.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn an_agent_reads_its_own_source_with_its_own_rights() {
    use uuid::Uuid;
    use wrapt_core::principal::{LimitedEntity, ProjectSet, ResourceLimit};
    use wrapt_tasks_api::TasksError;

    let t = app(ProcessRole::Server).await;
    let [run, other_run] = two_runs(&t).await;
    let (first, second) = (wrapt_projects_api::DEFAULT_PROJECT_ID, Uuid::now_v7());
    let admin = t.test.admin();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'second', 'Second')")
        .bind(second)
        .execute(admin)
        .await
        .unwrap();
    for number in [901_i64, 902] {
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
             VALUES ($1, 'TH', $2, 'threads', 'thread', 'Fictional thread', 'org')",
        )
        .bind(Uuid::now_v7())
        .bind(number)
        .execute(admin)
        .await
        .unwrap();
    }
    let move_all = |project: Uuid| {
        sqlx::query("UPDATE graph.entity SET project_id = $1 WHERE module IN ('loops', 'threads')")
            .bind(project)
            .execute(admin)
    };
    move_all(first).await.unwrap();

    let tasks = wrapt_app::modules::tasks::service(&t.app.platform);
    let next = std::cell::Cell::new(0);
    let create = |agent: &Ctx, source: &str| {
        next.set(next.get() + 1);
        let task = serde_json::from_value(json!({
            "idempotency_key": format!("s{}", next.get()), "title": "Look at the fictional error",
            "mode": "suggest", "project": first, "source": {"ref": source}}))
        .unwrap();
        let (tasks, agent) = (tasks.clone(), agent.clone());
        async move { tasks.create(&agent, task).await }
    };
    for (own, other, unknown) in [
        (run.as_str(), other_run.as_str(), "L-1/run-999"),
        ("TH-901", "TH-902", "TH-999"),
    ] {
        // An agent of Maya that may write tasks, in the first project. It holds no right to read
        // loops or threads.
        let agent = |change: &dyn Fn(Principal) -> Principal| {
            let base = agent_cx(
                &t,
                &["tasks", "tasks-write"],
                &["tasks:read", "tasks:write"],
            );
            let mut principal = base
                .principal()
                .clone()
                .with_projects(ProjectSet::list([first]));
            let mut scope = principal.agent.take().unwrap();
            scope.subject = own.parse().unwrap();
            cx(
                &t,
                change(principal.with_agent(scope)),
                base.actor().clone(),
            )
        };
        let same = agent(&|p| p);
        let made = create(&same, own).await;
        assert!(made.is_ok(), "{own}: {made:?}");

        let refused = match create(&same, unknown).await {
            Err(TasksError::Invalid(fields)) => fields,
            answer => panic!("{unknown}: {answer:?}"),
        };
        assert_eq!(refused[0].pointer, "/source/ref");
        assert_eq!(refused[0].message, "the source is unavailable");
        let is_refused = |what: &str, answer: Result<_, TasksError>| match answer {
            Err(TasksError::Invalid(fields)) => assert_eq!(fields, refused, "{own}: {what}"),
            answer => panic!("{own}: {what}: {answer:?}"),
        };

        is_refused("another run or thread", create(&same, other).await);
        let limited = agent(&|mut p| {
            let limit = ["loops", "threads"].map(|module| LimitedEntity {
                module: module.to_owned(),
                id: Uuid::now_v7(),
                reference: other.parse().unwrap(),
            });
            let scope = p.agent.take().unwrap();
            p.with_agent(scope.with_resource_limit(ResourceLimit::new(limit)))
        });
        is_refused("outside the agent's resources", create(&limited, own).await);

        move_all(second).await.unwrap();
        is_refused(
            "in a project the agent does not have",
            create(&same, own).await,
        );
        let both = agent(&|p| p.with_projects(ProjectSet::list([first, second])));
        let made = create(&both, own).await;
        assert!(made.is_ok(), "{own} in the other project: {made:?}");
        move_all(first).await.unwrap();

        // Maya may no longer see it: a run or a thread of another person.
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 \
             WHERE module IN ('loops', 'threads')",
        )
        .bind(vec![Uuid::now_v7()])
        .execute(admin)
        .await
        .unwrap();
        is_refused("closed to the person", create(&same, own).await);
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'org', acl_principals = '{}' \
             WHERE module IN ('loops', 'threads')",
        )
        .execute(admin)
        .await
        .unwrap();
    }
}
