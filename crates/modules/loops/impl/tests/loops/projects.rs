//! Loops adopts platform projects (PJ5 T7, ADR-0112): the expand columns and the N-1 contract,
//! the backfill, create and list by project, the project term on reads, the module-off gate, runs
//! and their threads in the loop's project, the admission gate, a legacy `machine.project`, the
//! rollout report and the project on the loop events.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_loops_api::{ListLoops, LoopDefinition, LoopsError, RunLoop, RunMode, RunVersion};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use super::support::projects::FakeProjects;
use super::support::runs::{number, published, run_now};
use super::support::{Fx, digest_def, member, sandbox_def};

/// Creates a loop in `project` (a slug or id) as `cx`.
async fn create_in(
    f: &Fx,
    cx: &Ctx,
    project: Option<&str>,
    name: &str,
    def: LoopDefinition,
) -> Result<wrapt_loops_api::LoopDetail, LoopsError> {
    f.service
        .create(
            cx,
            wrapt_loops_api::CreateLoop {
                project: project.map(str::to_owned),
                name: name.to_owned(),
                task_ref: None,
                definition: def,
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
}

fn list_query(project: Option<&str>) -> ListLoops {
    ListLoops {
        project: project.map(str::to_owned),
        ..ListLoops::default()
    }
}

async fn names(f: &Fx, cx: &Ctx, project: Option<&str>) -> Result<Vec<String>, LoopsError> {
    let mut names: Vec<String> = f
        .service
        .list(cx, list_query(project))
        .await?
        .items
        .into_iter()
        .map(|l| l.name)
        .collect();
    names.sort();
    Ok(names)
}

async fn stored_project(f: &Fx, key: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM loops.loop WHERE number = $1")
        .bind(number(key))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// Puts the loops tables back in their pre-contract shape (`project_id` nullable), so a test can
/// stage the rows an older release left behind: the backfill job still serves held tables and
/// resumability, and runs against rows with no project.
async fn pre_contract(f: &Fx, tables: &[&str]) {
    for table in tables {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE loops.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(f.test.admin())
        .await
        .unwrap();
    }
}

// ----- the expand columns and the previous release (N-1) ------------------------------------------

/// The insert of a loop the previous release runs: no `project_id` in the column list.
const N1_INSERT_LOOP: &str = "INSERT INTO loops.loop
    (id, number, name, owner_id, task_ref, data_class, draft_version_id, created_at, updated_at,
     created_by, updated_by, created_via, updated_via)
    VALUES ($1, $2, 'Old loop', $3, NULL, NULL, $4, now(), now(), $3, $3,
            jsonb_build_object('type', 'user', 'user_id', $3::text),
            jsonb_build_object('type', 'user', 'user_id', $3::text))";

#[tokio::test]
async fn the_previous_release_inserts_and_reads_against_the_new_schema() {
    let f = Fx::new().await;
    let key = f.create("Written by N", sandbox_def("x")).await.loop_.key;
    // N-1 reads the row N wrote with the columns it knows.
    let old_read: String =
        sqlx::query_scalar("SELECT name || status || visibility FROM loops.loop WHERE number = $1")
            .bind(number(&key))
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(old_read.starts_with("Written by N"));
    // N-1 inserts a loop with no project: after the contract step the database refuses it
    // loudly (not-null violation, the known N-1 limit of a contract, ADR-0003).
    let id = Uuid::now_v7();
    let error = sqlx::query(N1_INSERT_LOOP)
        .bind(id)
        .bind(990_i64)
        .bind(super::support::user(1).as_uuid())
        .bind(Uuid::now_v7())
        .execute(f.test.admin())
        .await
        .unwrap_err();
    assert_eq!(
        error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()))
            .as_deref(),
        Some("23502")
    );
    // N reads what it wrote and the list shows it while isolation is off.
    let cx = f.cx(member(1));
    let all = names(&f, &cx, None).await.unwrap();
    assert!(all.contains(&"Written by N".to_owned()), "{all:?}");
    // N writes the project on its own insert.
    assert_eq!(stored_project(&f, &key).await, Some(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn the_backfill_sets_the_first_project_in_batches_and_can_be_run_again() {
    let f = Fx::new().await;
    pre_contract(&f, &["loop", "run"]).await;
    for n in 0..5_i64 {
        sqlx::query(N1_INSERT_LOOP)
            .bind(Uuid::now_v7())
            .bind(900 + n)
            .bind(super::support::user(1).as_uuid())
            .bind(Uuid::now_v7())
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    // A run an old release left without a project too, one of a loop in a project.
    let key = published(&f, digest_def()).await;
    run_now(&f, &key).await;
    let keep_alpha = f.pproject("Alpha").await;
    let in_alpha = create_in(&f, &f.cx(member(1)), Some("alpha"), "Stays", digest_def())
        .await
        .unwrap();
    f.publish(&in_alpha.loop_.key).await;
    f.drain().await;
    run_now(&f, &in_alpha.loop_.key).await;
    sqlx::query("UPDATE loops.run SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.loop")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let nulls = |table: &'static str| {
        let admin = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM loops.{table} WHERE project_id IS NULL"
            )))
            .fetch_one(&admin)
            .await
            .unwrap()
        }
    };
    assert_eq!(nulls("loop").await, 5);
    assert_eq!(nulls("run").await, 2);
    // Two rows per batch: three transactions for five loops.
    let first = wrapt_loops::migrate_projects::backfill_loops(&f.deps, 2)
        .await
        .unwrap();
    assert_eq!(first, 5);
    assert_eq!(nulls("loop").await, 0);
    // A run takes the project of its loop.
    assert_eq!(
        wrapt_loops::migrate_projects::backfill_runs(&f.deps, 1)
            .await
            .unwrap(),
        2
    );
    assert_eq!(nulls("run").await, 0);
    let run_projects: Vec<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM loops.run ORDER BY number, queued_at")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(run_projects.len(), 2);
    assert!(run_projects.contains(&keep_alpha) && run_projects.contains(&DEFAULT_PROJECT_ID));
    // Rows that have a project are never rewritten, and a second run changes nothing.
    assert_eq!(
        stored_project(&f, &in_alpha.loop_.key).await,
        Some(keep_alpha)
    );
    let again = wrapt_loops::migrate_projects::backfill_loops(&f.deps, 2)
        .await
        .unwrap();
    assert_eq!(again, 0);
    assert_eq!(
        wrapt_loops::migrate_projects::backfill_runs(&f.deps, 2)
            .await
            .unwrap(),
        0
    );
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.loop")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after, "keys and counts do not change");
}

/// What a release before PJ5 left behind: a worker run whose grant has no project, plus a
/// personal grant (no run) with none either.
async fn unbound_run_grant_and_a_personal_one(f: &Fx, run_project: Option<Uuid>) -> (Uuid, Uuid) {
    let grant = Uuid::now_v7();
    let personal = Uuid::now_v7();
    for id in [grant, personal] {
        sqlx::query(
            "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, epoch, \
             created_at, expires_at, created_by) \
             VALUES ($1, $2, 'L-1#1', '{}', 'probe', 1, now(), now() + interval '1 day', '{}'::jsonb)",
        )
        .bind(id)
        .bind(super::support::user(1).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE loops.run SET grant_id = $1, project_id = $2")
        .bind(grant)
        .bind(run_project)
        .execute(f.test.admin())
        .await
        .unwrap();
    (grant, personal)
}

async fn grant_project(f: &Fx, grant: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM identity.agent_grant WHERE id = $1")
        .bind(grant)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_backfill_binds_the_grants_of_existing_worker_runs_and_leaves_personal_ones() {
    let f = Fx::new().await;
    let key = published(&f, digest_def()).await;
    run_now(&f, &key).await;
    let (grant, personal) =
        unbound_run_grant_and_a_personal_one(&f, Some(DEFAULT_PROJECT_ID)).await;
    let report = wrapt_loops::module_adoption(f.deps.clone());
    // Not adopted while the pass has not run: the grant is counted.
    assert!(!report.project_adopted().await.unwrap());
    assert!(report.count_unscoped().await.unwrap() >= 1);
    wrapt_loops::migrate_projects::run(&f.deps).await.unwrap();
    assert_eq!(grant_project(&f, grant).await, Some(DEFAULT_PROJECT_ID));
    assert_eq!(
        grant_project(&f, personal).await,
        None,
        "personal grants stay"
    );
    assert!(
        wrapt_loops::migrate_projects::run_grants_bound(&f.deps)
            .await
            .unwrap()
    );
    assert!(report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 0);
    // One time: a second pass reads nothing, and a binding is never rewritten.
    assert_eq!(
        wrapt_loops::migrate_projects::bind_run_grants(&f.deps, 1)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn the_grant_pass_binds_to_the_runs_own_project_in_batches_and_resumes() {
    let f = Fx::new().await;
    pre_contract(&f, &["run"]).await;
    let alpha = f.pproject("Alpha").await;
    let key = published(&f, digest_def()).await;
    run_now(&f, &key).await;
    let (grant, _) = unbound_run_grant_and_a_personal_one(&f, Some(alpha)).await;
    assert_eq!(
        wrapt_loops::migrate_projects::bind_run_grants(&f.deps, 1)
            .await
            .unwrap(),
        1
    );
    assert_eq!(grant_project(&f, grant).await, Some(alpha));
    // A run the backfill has not reached reads as the first project.
    sqlx::query("DELETE FROM loops.migration_state")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE identity.agent_grant SET project_id = NULL WHERE id = $1")
        .bind(grant)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE loops.run SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    wrapt_loops::migrate_projects::bind_run_grants(&f.deps, 1)
        .await
        .unwrap();
    assert_eq!(grant_project(&f, grant).await, Some(DEFAULT_PROJECT_ID));
}

// ----- create, list, project=all -------------------------------------------------------------------

#[tokio::test]
async fn a_loop_is_created_in_the_named_project_and_the_list_filters_by_it() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let in_alpha = create_in(&f, &cx, Some("alpha"), "In Alpha", sandbox_def("x"))
        .await
        .unwrap();
    let by_id = create_in(
        &f,
        &cx,
        Some(&alpha.to_string()),
        "Also Alpha",
        sandbox_def("x"),
    )
    .await
    .unwrap();
    let first = create_in(&f, &cx, None, "In Default", sandbox_def("x"))
        .await
        .unwrap();
    assert_eq!(stored_project(&f, &in_alpha.loop_.key).await, Some(alpha));
    assert_eq!(stored_project(&f, &by_id.loop_.key).await, Some(alpha));
    assert_eq!(
        stored_project(&f, &first.loop_.key).await,
        Some(DEFAULT_PROJECT_ID),
        "no project means the first project while isolation is off"
    );
    assert_eq!(in_alpha.loop_.project_id, Some(alpha));
    // The graph entity is registered in the project, with its classes.
    let graph: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
            .bind(in_alpha.loop_.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, Some(alpha));
    // Isolation off: no `project` is no filter; naming one filters; `all` is every project.
    assert_eq!(names(&f, &cx, None).await.unwrap().len(), 3);
    assert_eq!(
        names(&f, &cx, Some("alpha")).await.unwrap(),
        ["Also Alpha", "In Alpha"]
    );
    assert_eq!(
        names(&f, &cx, Some("default")).await.unwrap(),
        ["In Default"]
    );
    assert_eq!(names(&f, &cx, Some("all")).await.unwrap().len(), 3);
    // `project=all` is for lists, never for a create.
    let err = create_in(&f, &cx, Some("all"), "Nope", sandbox_def("x"))
        .await
        .unwrap_err();
    assert!(matches!(err, LoopsError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn with_isolation_on_the_project_is_required_unless_the_caller_has_one() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let one = FakeProjects::scoped(member(1), &[alpha], &[]);
    let two = FakeProjects::scoped(member(2), &[alpha, beta], &[]);
    // A member of one project works in it without naming it.
    let mine = create_in(&f, &f.cx(one.clone()), None, "Mine", sandbox_def("x"))
        .await
        .unwrap();
    assert_eq!(stored_project(&f, &mine.loop_.key).await, Some(alpha));
    // A member of two must say which.
    let err = create_in(&f, &f.cx(two.clone()), None, "Which", sandbox_def("x"))
        .await
        .unwrap_err();
    assert_eq!(err, LoopsError::ProjectRequired);
    let err = f
        .service
        .list(&f.cx(two.clone()), list_query(None))
        .await
        .unwrap_err();
    assert_eq!(err, LoopsError::ProjectRequired);
    create_in(
        &f,
        &f.cx(two.clone()),
        Some("beta"),
        "In Beta",
        sandbox_def("x"),
    )
    .await
    .unwrap();
    // `project=all` lists every project the caller can see, and the list of one shows its own.
    assert_eq!(
        names(&f, &f.cx(two.clone()), Some("all")).await.unwrap(),
        ["In Beta", "Mine"]
    );
    assert_eq!(
        names(&f, &f.cx(two), Some("beta")).await.unwrap(),
        ["In Beta"]
    );
    assert_eq!(names(&f, &f.cx(one), None).await.unwrap(), ["Mine"]);
}

#[tokio::test]
async fn another_projects_loop_is_invisible_and_a_non_member_gets_not_found() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let hidden = create_in(
        &f,
        &f.cx(member(1)),
        Some("alpha"),
        "Secret",
        sandbox_def("x"),
    )
    .await
    .unwrap();
    let outsider = f.cx(FakeProjects::scoped(member(2), &[beta], &[]));
    // Not found, the same as a loop that does not exist.
    assert_eq!(
        f.service
            .get(&outsider, &hidden.loop_.key)
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        create_in(&f, &outsider, Some("alpha"), "Intruder", sandbox_def("x"))
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        f.service
            .list(&outsider, list_query(Some("alpha")))
            .await
            .unwrap_err(),
        LoopsError::NotFound
    );
    // Listing every project shows none of it.
    assert!(names(&f, &outsider, Some("all")).await.unwrap().is_empty());
    // A member of Alpha reads it.
    let insider = f.cx(FakeProjects::scoped(member(1), &[alpha], &[]));
    assert_eq!(
        f.service
            .get(&insider, &hidden.loop_.key)
            .await
            .unwrap()
            .loop_
            .name,
        "Secret"
    );
}

#[tokio::test]
async fn a_module_switched_off_in_the_project_is_not_found_and_an_archived_one_refuses_a_create() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let made = create_in(
        &f,
        &f.cx(member(1)),
        Some("alpha"),
        "Hidden",
        sandbox_def("x"),
    )
    .await
    .unwrap();
    let off = f.cx(FakeProjects::scoped(
        member(1),
        &[alpha],
        &[("loops", alpha)],
    ));
    assert_eq!(
        f.service.get(&off, &made.loop_.key).await.unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        create_in(&f, &off, Some("alpha"), "x", sandbox_def("x"))
            .await
            .unwrap_err(),
        LoopsError::ProjectModuleDisabled
    );
    assert_eq!(
        f.service
            .list(&off, list_query(Some("alpha")))
            .await
            .unwrap_err(),
        LoopsError::ProjectModuleDisabled
    );
    assert!(names(&f, &off, Some("all")).await.unwrap().is_empty());
    f.projects.archive(alpha);
    assert_eq!(
        create_in(
            &f,
            &f.cx(member(1)),
            Some("alpha"),
            "Late",
            sandbox_def("x")
        )
        .await
        .unwrap_err(),
        LoopsError::ProjectArchived
    );
}

#[tokio::test]
async fn an_archived_project_refuses_loop_definition_writes_and_still_reads() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Triage", sandbox_def("Triage."))
        .await
        .unwrap()
        .loop_
        .key;
    f.projects.archive(alpha);
    let rename = wrapt_loops_api::UpdateLoop {
        name: Some("Renamed".into()),
        ..Default::default()
    };
    assert_eq!(
        f.service.update(&cx, &key, rename, None).await.unwrap_err(),
        LoopsError::ProjectArchived
    );
    assert_eq!(
        f.service.archive(&cx, &key, None).await.unwrap_err(),
        LoopsError::ProjectArchived
    );
    // Reads stay allowed.
    assert_eq!(f.service.get(&cx, &key).await.unwrap().loop_.name, "Triage");
}

// ----- runs ----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_run_inherits_the_loops_project_and_its_children_follow() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Digest", digest_def())
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    let run = run_now(&f, &key).await;
    f.drain().await;
    let row = sqlx::query("SELECT project_id FROM loops.run WHERE number = $1")
        .bind(run.number)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<Option<Uuid>, _>("project_id"), Some(alpha));
    // The run's graph child sits in the loop's project.
    let child: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM graph.entity WHERE id = (SELECT id FROM loops.run WHERE number = $1)",
    )
    .bind(run.number)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(child, Some(alpha));
}

#[tokio::test]
async fn a_sandbox_run_starts_its_thread_in_the_loops_project() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Triage", sandbox_def("Triage."))
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    run_now(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    assert_eq!(request.project, Some(alpha));
}

#[tokio::test]
async fn a_legacy_machine_project_name_is_accepted_and_the_run_starts_in_the_loops_project() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    // A legacy Threads project name (or a slug) never fails creation, in N and N+1.
    let def = LoopDefinition {
        machine: Some(json!({"size": "8x32", "project": "Website redesign"})),
        ..sandbox_def("Triage.")
    };
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Legacy", def)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    run_now(&f, &key).await;
    f.drain_now().await;
    let request = f.host.starts.lock().unwrap()[0].clone();
    // The loop's project governs; the stored machine is handed over untouched and the host
    // resolves a legacy value to the first project at run time (the Threads lookup).
    assert_eq!(request.project, Some(alpha));
    assert_eq!(request.machine["project"], "Website redesign");
    // A loop of the first project passes the first project (its column is NOT NULL now).
    let old = create_in(&f, &cx, None, "Old", sandbox_def("x"))
        .await
        .unwrap();
    f.publish(&old.loop_.key).await;
    f.drain().await;
    run_now(&f, &old.loop_.key).await;
    f.drain_now().await;
    let second = f.host.starts.lock().unwrap()[1].clone();
    assert_eq!(second.project, Some(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn an_archived_project_refuses_new_runs_and_started_runs_continue() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Triage", sandbox_def("Triage."))
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(f.host.start_calls(), 1);
    f.projects.archive(alpha);
    // A new run, manual or test, is refused.
    let err = f
        .service
        .run(
            &cx,
            &key,
            RunLoop {
                mode: RunMode::Normal,
                version: RunVersion::Current,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, LoopsError::ProjectArchived);
    let err = f
        .service
        .run(
            &cx,
            &key,
            RunLoop {
                mode: RunMode::Test,
                version: RunVersion::Current,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, LoopsError::ProjectArchived);
    // The started run is not touched: the host reports its end and it succeeds.
    f.service
        .sandbox_finished(
            &Ctx::system("threads", f.clock.clone()),
            "L-1/run-1",
            wrapt_loops_api::SandboxOutcome {
                succeeded: true,
                summary: Some("Done.".to_owned()),
                result: None,
                error_class: None,
                error_message: None,
                usage: None,
            },
        )
        .await
        .unwrap();
    f.drain_now().await;
    let status: String = sqlx::query_scalar("SELECT status FROM loops.run WHERE number = 1")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(
        status == "succeeded" || status == "needs_review",
        "{status}"
    );
}

#[tokio::test]
async fn a_module_switched_off_in_the_project_refuses_new_runs() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx(member(1));
    let key = create_in(&f, &cx, Some("alpha"), "Triage", sandbox_def("Triage."))
        .await
        .unwrap()
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    // The owner's principal (built by identity) has Loops off in the project.
    f.projects
        .isolate(super::support::user(1), &[alpha], &[("loops", alpha)]);
    f.deps.identity.evict_cached_user(super::support::user(1));
    let err = f
        .service
        .run(
            &cx,
            &key,
            RunLoop {
                mode: RunMode::Normal,
                version: RunVersion::Current,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err, LoopsError::ProjectModuleDisabled);
}

// ----- the rollout report ---------------------------------------------------------------------------

#[tokio::test]
async fn the_module_reports_adoption_only_when_the_backfills_are_done() {
    let f = Fx::new().await;
    let report = wrapt_loops::module_adoption(f.deps.clone());
    assert_eq!(report.module(), "loops");
    let key = published(&f, digest_def()).await;
    run_now(&f, &key).await;
    // What a release before PJ5 left behind: a loop, a run and a graph row with no project.
    pre_contract(&f, &["loop", "run"]).await;
    sqlx::query("UPDATE loops.loop SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE loops.run SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'loops'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let graph_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.entity WHERE module = 'loops'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 2 + graph_rows);
    wrapt_loops::migrate_projects::run(&f.deps).await.unwrap();
    assert!(report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 0);
    let graph: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM graph.entity WHERE module = 'loops' AND entity_type = 'loop'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(graph, Some(DEFAULT_PROJECT_ID));
}

// ----- events carry the project --------------------------------------------------------------------

#[tokio::test]
async fn the_loop_events_carry_the_loops_project_in_their_snapshot_and_activity() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let created = create_in(
        &f,
        &f.cx(member(1)),
        Some("alpha"),
        "Seen",
        sandbox_def("x"),
    )
    .await
    .unwrap();
    let rows = f.events_of("loops.loop.created").await;
    assert_eq!(rows.len(), 1);
    let acl: serde_json::Value = rows[0].get("acl");
    assert_eq!(acl["project_id"], json!(alpha), "{acl}");
    wrapt_testkit::events::drain(&f.events, f.test.db())
        .await
        .unwrap();
    // The activity row (what a member of the project sees, and another project's member does
    // not) is stamped with the same project.
    let activity: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM events.activity WHERE subject_id = $1 ORDER BY occurred_at LIMIT 1",
    )
    .bind(created.loop_.id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(activity, Some(alpha));
}
