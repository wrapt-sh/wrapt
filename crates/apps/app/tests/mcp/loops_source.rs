//! A task whose source is the run or the thread of the agent that makes it. These tests meet Tasks
//! as `tasks_form` says.

use serde_json::json;
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, ScopeLevel};

use crate::loops_agents::{agent_cx, cx, grant_cx_of, two_runs};
use crate::support::{self, TestApp};
use crate::tasks_form::{self, Tasks};

async fn app() -> (TestApp, Tasks) {
    let test = tasks_form::database().await;
    support::grant_platform_roles(&test).await;
    let config = support::config(&test, &[]);
    let t = support::build_on(test, config, ProcessRole::Server, vec![]).await;
    support::load_fixture_people(&t).await;
    let tasks = Tasks::start(&t).await;
    (t, tasks)
}

/// A run writes tasks with itself as the source (`RunWriter::suggest_task`). Its grant holds no
/// right to read loops, and Tasks refused every such task: "the source is unavailable".
#[tokio::test]
async fn a_run_makes_a_task_with_itself_as_the_source_and_reads_no_loop() {
    use wrapt_loops_api::{LoopClass, LoopDefinition, OutputPolicyMode};
    use wrapt_tasks_api::TasksError;

    let (t, form) = app().await;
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
    let tasks = form.service(&t);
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
#[tokio::test]
async fn an_agent_reads_its_own_source_with_its_own_rights() {
    use uuid::Uuid;
    use wrapt_core::principal::{LimitedEntity, ProjectSet, ResourceLimit};
    use wrapt_tasks_api::TasksError;

    let (t, form) = app().await;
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

    let tasks = form.service(&t);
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
