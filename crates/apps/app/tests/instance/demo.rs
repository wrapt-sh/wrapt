//! The demo dataset's plumbing (OS6f T1): the registry, `Dataset::Demo` and the admin routes,
//! over stub demo triples. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use support::admin::{advance, audit_count, check, post};
use support::settings::{Browser, SettingsApi};
use support::spec::Spec;
use support::{
    MAYA, TestApp, app_with, build_on, config, grant_platform_roles, http_app, load_fixture_people,
    session_cx, sync_jobs,
};
use wrapt_app::ProcessRole;
use wrapt_app::demo::{self, DemoApplied, DemoRemoved, DemoSeeder};
use wrapt_app::seed::{self, Dataset, SeedError};
use wrapt_core::principal::Role;
use wrapt_plugins_api::PluginsService;
use wrapt_testkit::TestDb;

type Log = Arc<Mutex<Vec<String>>>;

/// A stub triple that logs `<name>:apply`, `<name>:remove` and `<name>:status`, creates `created`
/// records and removes `removed`, or fails with `fail` on apply and remove.
fn stub(log: &Log, name: &'static str, created: u32, fail: Option<&'static str>) -> DemoSeeder {
    let (a, r, s) = (log.clone(), log.clone(), log.clone());
    DemoSeeder::new(
        move |_, _| {
            let a = a.clone();
            Box::pin(async move {
                a.lock().unwrap().push(format!("{name}:apply"));
                match fail {
                    Some(message) => Err(message.to_owned()),
                    None => Ok(DemoApplied {
                        created,
                        skipped: None,
                    }),
                }
            })
        },
        move |_, _| {
            let r = r.clone();
            Box::pin(async move {
                r.lock().unwrap().push(format!("{name}:remove"));
                match fail {
                    Some(message) => Err(message.to_owned()),
                    None => Ok(DemoRemoved {
                        removed: created,
                        kept: 1,
                    }),
                }
            })
        },
        move |_, _| {
            let s = s.clone();
            Box::pin(async move {
                s.lock().unwrap().push(format!("{name}:status"));
                Ok(u64::from(created))
            })
        },
    )
}

fn entries(list: &[(&str, DemoSeeder)]) -> Vec<(String, DemoSeeder)> {
    list.iter()
        .map(|(n, d)| ((*n).to_owned(), d.clone()))
        .collect()
}

fn admin(t: &TestApp) -> wrapt_core::Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().unwrap())
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn apply_runs_in_the_explicit_order_and_remove_in_reverse() {
    let t = app_with(vec![]).await;
    let log = Log::default();
    // Registered in a scrambled order, with one name the list does not know (it goes last).
    let list = entries(&[
        ("meetings", stub(&log, "meetings", 1, None)),
        ("extra", stub(&log, "extra", 1, None)),
        ("tasks", stub(&log, "tasks", 2, None)),
        ("loops", stub(&log, "loops", 1, None)),
        ("crm", stub(&log, "crm", 1, None)),
        ("boards", stub(&log, "boards", 1, None)),
        ("notes", stub(&log, "notes", 1, None)),
    ]);
    let report = demo::apply_in(&t.app.platform, &admin(&t), &list).await;
    let order = [
        "tasks", "notes", "crm", "boards", "loops", "meetings", "extra",
    ];
    assert_eq!(
        report.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(),
        order
    );
    assert_eq!(
        taken(&log),
        order.map(|m| format!("{m}:apply")).to_vec(),
        "apply order"
    );
    assert_eq!(report[0].created, 2);

    let report = demo::remove_in(&t.app.platform, &admin(&t), &list).await;
    let reverse: Vec<_> = order.iter().rev().collect();
    assert_eq!(
        report.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(),
        reverse.iter().map(|m| **m).collect::<Vec<_>>()
    );
    assert_eq!(
        taken(&log),
        reverse
            .iter()
            .map(|m| format!("{m}:remove"))
            .collect::<Vec<_>>(),
        "remove order"
    );
    assert!(report.iter().all(|m| m.removed >= 1 && m.kept == 1));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_disabled_module_is_skipped_and_reported_never_failing() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    t.app
        .platform
        .plugins
        .disable(&admin(&t), "boards")
        .await
        .unwrap();
    let log = Log::default();
    let list = entries(&[
        ("tasks", stub(&log, "tasks", 1, None)),
        ("boards", stub(&log, "boards", 1, None)),
    ]);
    let report = demo::apply_in(&t.app.platform, &admin(&t), &list).await;
    assert_eq!(taken(&log), ["tasks:apply"], "boards never ran");
    assert_eq!(report[0].created, 1);
    assert_eq!(report[1].module, "boards");
    assert_eq!(report[1].skipped.as_deref(), Some("not_enabled"));
    assert_eq!(report[1].error, None);

    let report = demo::remove_in(&t.app.platform, &admin(&t), &list).await;
    assert_eq!(taken(&log), ["tasks:remove"]);
    assert_eq!(report[0].module, "boards");
    assert_eq!(report[0].skipped.as_deref(), Some("not_enabled"));

    let status = demo::status_in(&t.app.platform, &admin(&t), &list).await;
    assert_eq!(status[0].module, "tasks");
    assert_eq!(status[0].tagged, 1);
    assert!(status[0].enabled);
    assert_eq!(status[1].module, "boards");
    assert!(!status[1].enabled);
    assert_eq!(status[1].tagged, 0);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_failing_module_is_reported_and_does_not_stop_the_others() {
    let t = app_with(vec![]).await;
    let log = Log::default();
    let list = entries(&[
        ("tasks", stub(&log, "tasks", 1, None)),
        ("notes", stub(&log, "notes", 1, Some("no luck"))),
        ("crm", stub(&log, "crm", 1, Some("unavailable"))),
        ("boards", stub(&log, "boards", 3, None)),
    ]);
    let report = demo::apply_in(&t.app.platform, &admin(&t), &list).await;
    assert_eq!(
        taken(&log),
        ["tasks:apply", "notes:apply", "crm:apply", "boards:apply"]
    );
    assert_eq!(report[0].created, 1);
    assert_eq!(report[1].error.as_deref(), Some("no luck"));
    assert_eq!(report[1].skipped, None);
    // A module that answers `unavailable` is fenced (purged): skipped, not failed.
    assert_eq!(report[2].skipped.as_deref(), Some("not_enabled"));
    assert_eq!(report[2].error, None);
    assert_eq!(report[3].created, 3);

    let report = demo::remove_in(&t.app.platform, &admin(&t), &list).await;
    assert_eq!(
        taken(&log),
        [
            "boards:remove",
            "crm:remove",
            "notes:remove",
            "tasks:remove"
        ]
    );
    assert_eq!(report[2].error.as_deref(), Some("no luck"));
    assert_eq!(report[3].removed, 1);
}

async fn demo_api(log: &Log) -> SettingsApi {
    let log = log.clone();
    let adapter: support::Adapter = Box::new(move |app| {
        let triple = stub(&log, "stub-demo", 4, None);
        app.demo_seeder(
            "stub-demo",
            {
                let t = triple.clone();
                move |p, cx| (t.apply)(p, cx)
            },
            {
                let t = triple.clone();
                move |p, cx| (t.remove)(p, cx)
            },
            move |p, cx| (triple.status)(p, cx),
        );
    });
    let t = app_with(vec![adapter]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = Browser::login(&t, &app, MAYA).await;
    let tom = Browser::login(&t, &app, support::TOM).await;
    SettingsApi {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

fn module<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["module"] == name)
        .unwrap_or_else(|| panic!("no {name} in {body}"))
}

const STATUS: &str = "/api/v1/admin/demo";
const APPLY: &str = "/api/v1/admin/demo:apply";
const REMOVE: &str = "/api/v1/admin/demo:remove";

#[tokio::test]
async fn the_admin_routes_need_an_admin_and_a_recent_sign_in() {
    let log = Log::default();
    let api = demo_api(&log).await;
    for (method, path) in [("GET", STATUS), ("POST", APPLY), ("POST", REMOVE)] {
        if method == "GET" {
            check(&api, support::get(path), path, 401).await;
        }
        let tom = api.tom.request(method, path, None);
        check(&api, tom, path, 403).await;
    }
    assert!(taken(&log).is_empty(), "nothing ran for a refused caller");
    assert_eq!(audit_count(&api, "demo.applied").await, 0);

    advance(&api);
    for path in [APPLY, REMOVE] {
        let body = check(&api, post(&api, path, None), path, 403).await;
        assert_eq!(body["code"], "step_up_required");
    }
    assert!(taken(&log).is_empty(), "nothing ran without the step-up");
    assert_eq!(audit_count(&api, "demo.applied").await, 0);
    assert_eq!(audit_count(&api, "demo.removed").await, 0);
    // Reading the status needs no step-up.
    check(&api, api.maya.request("GET", STATUS, None), STATUS, 200).await;
}

#[tokio::test]
async fn apply_and_remove_answer_the_report_and_write_one_counts_only_audit_event_each() {
    let log = Log::default();
    let api = demo_api(&log).await;
    let body = check(&api, api.maya.request("GET", STATUS, None), STATUS, 200).await;
    let stub = module(&body, "stub-demo");
    assert_eq!(stub["tagged"], 4);
    assert_eq!(stub["enabled"], true);
    taken(&log);

    let body = check(&api, post(&api, APPLY, None), APPLY, 200).await;
    let stub = module(&body, "stub-demo");
    assert_eq!(stub["created"], 4);
    assert_eq!(stub["skipped"], Value::Null);
    assert_eq!(taken(&log), ["stub-demo:apply"]);
    assert_eq!(audit_count(&api, "demo.applied").await, 1);

    let body = check(&api, post(&api, REMOVE, None), REMOVE, 200).await;
    let stub = module(&body, "stub-demo");
    assert_eq!(
        (stub["removed"].clone(), stub["kept"].clone()),
        (json!(4), json!(1))
    );
    assert_eq!(taken(&log), ["stub-demo:remove"]);
    assert_eq!(audit_count(&api, "demo.removed").await, 1);

    let details: Vec<Value> = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action IN ('demo.applied','demo.removed')",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(details.len(), 2);
    for d in details {
        let text = d.to_string();
        assert!(!text.contains("stub-demo"), "{text}");
        for (key, value) in d.as_object().unwrap() {
            assert!(value.is_number(), "{key} is not a count: {text}");
        }
    }
}

// ---- Dataset::Demo -------------------------------------------------------------------------

/// An app in a `production` environment and one stub demo
/// triple registered through the builder.
async fn production(log: &Log, with_admin: bool) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let log = log.clone();
    let adapter: support::Adapter = Box::new(move |app| {
        let triple = stub(&log, "stub-demo", 2, None);
        let (a, r) = (triple.clone(), triple.clone());
        app.demo_seeder(
            "stub-demo",
            move |p, cx| (a.apply)(p, cx),
            move |p, cx| (r.remove)(p, cx),
            move |p, cx| (triple.status)(p, cx),
        );
    });
    let mut t = build_on(test, config, ProcessRole::Worker, vec![adapter]).await;
    t.app.platform.env_name = "production".to_owned();
    sync_jobs(&t).await;
    if with_admin {
        load_fixture_people(&t).await;
    }
    t
}

async fn user_count(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_demo_dataset_runs_in_production_and_creates_no_users() {
    let log = Log::default();
    let t = production(&log, true).await;
    let before = user_count(&t).await;
    // The sample dataset stays refused here.
    let refused = seed::run(&t.app, Dataset::Sample).await.unwrap_err();
    assert!(
        matches!(refused, SeedError::NotDevelopment { .. }),
        "{refused}"
    );
    assert!(taken(&log).is_empty());

    seed::run(&t.app, Dataset::Demo).await.unwrap();
    assert_eq!(taken(&log), ["stub-demo:apply"]);
    assert_eq!(user_count(&t).await, before, "no user was created");
    // Idempotence is each module's; the runner just runs again.
    seed::run(&t.app, Dataset::Demo).await.unwrap();
    assert_eq!(taken(&log), ["stub-demo:apply"]);
}

#[tokio::test]
async fn the_demo_dataset_fails_clearly_with_no_admin() {
    let log = Log::default();
    let t = production(&log, false).await;
    let error = seed::run(&t.app, Dataset::Demo).await.unwrap_err();
    assert!(matches!(error, SeedError::NoAdmin), "{error}");
    assert!(error.to_string().contains("admin"), "{error}");
    assert!(taken(&log).is_empty());
    assert_eq!(user_count(&t).await, 0);
}

#[tokio::test]
async fn the_demo_dataset_reports_a_failing_module_as_an_error() {
    let log = Log::default();
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    let adapter: support::Adapter = Box::new(move |app| {
        app.demo_seeder(
            "stub-demo",
            |_, _| Box::pin(async { Err("no luck".to_owned()) }),
            |_, _| {
                Box::pin(async {
                    Ok(DemoRemoved {
                        removed: 0,
                        kept: 0,
                    })
                })
            },
            |_, _| Box::pin(async { Ok(0) }),
        );
    });
    let t = build_on(test, config, ProcessRole::Worker, vec![adapter]).await;
    sync_jobs(&t).await;
    load_fixture_people(&t).await;
    let error = seed::run(&t.app, Dataset::Demo).await.unwrap_err();
    assert!(
        matches!(&error, SeedError::Module { module, message } if module == "stub-demo" && message == "no luck"),
        "{error}"
    );
    drop(log);
}

// ---- the real registrations (T3, T4) -------------------------------------------------------------

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_real_registrations_match_the_explicit_order() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    // `status` lists the registrations in `ORDER` first and any name the list does not know after
    // them: equality means every module registered a triple and none is missing from the list.
    let status = demo::status(&t.app.platform, &admin(&t)).await;
    assert_eq!(
        status.iter().map(|m| m.module.as_str()).collect::<Vec<_>>(),
        demo::ORDER
    );
    assert!(
        status.iter().all(|m| m.enabled && m.error.is_none()),
        "{status:?}"
    );
}

/// Lets the plugin gate read the plugin states the test just changed.
async fn refresh(t: &TestApp) {
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

/// Switches the optional modules on (a test app starts with them off); Loops is a core plugin.
async fn enable_all(t: &TestApp, cx: &wrapt_core::Ctx) {
    for module in ["tasks", "notes", "crm", "boards", "meetings"] {
        t.app.platform.plugins.enable(cx, module).await.unwrap();
    }
    refresh(t).await;
}

/// The admin as the routes and the CLI hand it to the modules: restricted to the first project
/// once isolation is on.
fn first_project_admin(t: &TestApp) -> wrapt_core::Ctx {
    let base = admin(t);
    let principal = demo::in_first_project(&t.app.platform, base.principal().clone());
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = t.clock.clone();
    wrapt_core::Ctx::builder(base.actor().clone(), principal, clock)
        .build()
        .unwrap()
}

/// What `seed::run(Dataset::Demo)` applied, as the reports of the second call on the same
/// platform say (the first run syncs the graph registry and acts as the first admin).
async fn demo_run(t: &TestApp) {
    seed::run(&t.app, Dataset::Demo).await.unwrap();
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_real_dataset_applies_twice_and_removes_cleanly() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let cx = first_project_admin(&t);
    enable_all(&t, &cx).await;
    demo_run(&t).await;
    let status = demo::status(&t.app.platform, &cx).await;
    assert!(status.iter().all(|m| m.error.is_none()), "{status:?}");
    for module in ["tasks", "notes", "crm", "boards", "meetings"] {
        let m = status.iter().find(|m| m.module == module).unwrap();
        assert!(m.tagged > 0, "{module} tagged nothing: {status:?}");
    }
    let before: Vec<u64> = status.iter().map(|m| m.tagged).collect();
    // A second apply creates nothing.
    let again = demo::apply(&t.app.platform, &cx).await;
    assert!(
        again.iter().all(|m| m.created == 0 && m.error.is_none()),
        "{again:?}"
    );
    let after: Vec<u64> = demo::status(&t.app.platform, &cx)
        .await
        .iter()
        .map(|m| m.tagged)
        .collect();
    assert_eq!(before, after);
    let removed = demo::remove(&t.app.platform, &cx).await;
    assert!(
        removed.iter().all(|m| m.error.is_none() && m.kept == 0),
        "{removed:?}"
    );
    let status = demo::status(&t.app.platform, &cx).await;
    assert!(status.iter().all(|m| m.tagged == 0), "{status:?}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn applying_with_notes_and_meetings_disabled_skips_them_without_failing() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let cx = first_project_admin(&t);
    enable_all(&t, &cx).await;
    for module in ["notes", "meetings"] {
        t.app.platform.plugins.disable(&cx, module).await.unwrap();
    }
    refresh(&t).await;
    demo_run(&t).await;
    let status = demo::status(&t.app.platform, &cx).await;
    assert!(status.iter().all(|m| m.error.is_none()), "{status:?}");
    let tagged = |name: &str| status.iter().find(|m| m.module == name).unwrap().tagged;
    assert_eq!(
        (tagged("notes"), tagged("meetings"), tagged("loops")),
        (0, 0, 0)
    );
    assert!(tagged("tasks") > 0 && tagged("crm") > 0);
    // Loops is a core plugin that needs a Notes space: without Notes it skips, with a reason.
    let report = demo::apply(&t.app.platform, &cx).await;
    let loops = report.iter().find(|m| m.module == "loops").unwrap();
    assert_eq!(
        (loops.created, loops.skipped.as_deref()),
        (0, Some("no_space"))
    );
    let meetings = report.iter().find(|m| m.module == "meetings").unwrap();
    assert_eq!(meetings.skipped.as_deref(), Some("not_enabled"));
    assert!(report.iter().all(|m| m.error.is_none()), "{report:?}");
    // Enabled again later, the modules take their part.
    for module in ["notes", "meetings"] {
        t.app.platform.plugins.enable(&cx, module).await.unwrap();
    }
    refresh(&t).await;
    let later = demo::apply(&t.app.platform, &cx).await;
    assert!(later.iter().all(|m| m.error.is_none()), "{later:?}");
    assert!(
        later
            .iter()
            .find(|m| m.module == "meetings")
            .unwrap()
            .created
            > 0,
        "{later:?}"
    );
    assert!(
        later.iter().find(|m| m.module == "notes").unwrap().created > 0,
        "{later:?}"
    );
}
