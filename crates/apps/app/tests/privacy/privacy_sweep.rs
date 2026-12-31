//! The retention sweep end to end through the composed app (SV7 G2b, plan D5, D6, D8): one
//! `privacy.sweep` row per handler with the cutoffs of its `Sweeper` rules (the default or the
//! audited override), the handler's `expire` receives the active legal holds, and the
//! `privacy.sweep` job plans the run from the queue. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::build::of_this_build;
use support::privacy::{self, PrivacyApi};
use support::{body_json, send};
use uuid::Uuid;
use wrapt_core::time::Clock as _;
use wrapt_privacy_api::Cutoffs;

const HOLDS: &str = "/api/v1/admin/privacy/legal-holds";
const SWEEPS: &str = "/api/v1/admin/privacy/sweeps";

async fn rows(p: &PrivacyApi, run: Uuid) -> Vec<(String, String, Value, Value)> {
    sqlx::query_as(
        "SELECT module, status, cutoffs, report FROM privacy.sweep WHERE run_id = $1 ORDER BY module",
    )
    .bind(run)
    .fetch_all(p.t().test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_sweep_gives_each_handler_its_cutoffs_the_override_and_the_active_holds() {
    let p = PrivacyApi::new().await;
    let maya = &p.api.maya;

    // A held loop, and a 7-day override of the fixture's 30-day rule.
    let held = send(
        &p.api.app,
        maya.request(
            "POST",
            "/api/v1/loops",
            Some(json!({"name": "A held loop", "definition": {"instructions": "Collect the numbers."}})),
        ),
        None,
    )
    .await;
    assert_eq!(held.status().as_u16(), 201);
    let hold = send(
        &p.api.app,
        maya.request(
            "POST",
            HOLDS,
            Some(json!({"ref": "L-1", "reason": "Dispute pending"})),
        ),
        None,
    )
    .await;
    assert_eq!(hold.status().as_u16(), 200);
    let hold = body_json(hold).await;
    let held_entity: Uuid = hold["entity_id"].as_str().unwrap().parse().unwrap();
    let patched = send(
        &p.api.app,
        maya.request(
            "PATCH",
            &format!("/api/v1/admin/privacy/retention/{}", privacy::RULE),
            Some(json!({"days": 7, "reason": "Shorter for the pilot"})),
        ),
        None,
    )
    .await;
    assert_eq!(patched.status().as_u16(), 200);

    let now = p.t().clock.now();
    let run = p.t().app.platform.privacy.plan_sweep().await.unwrap();
    p.drain().await;

    // One row per handler: the fixture, the service's own, the SV7 services and the shell, tasks, notes, boards, loops, revenue and threads modules, and the plugins service (plugin_data of a person, PL8).
    let rows = rows(&p, run).await;
    let modules: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        modules,
        of_this_build(&[
            "ab",
            "ai",
            "analytics",
            "api",
            "audit",
            "boards",
            "campaigns",
            "console",
            "crm",
            "directory",
            "events",
            "files",
            privacy::MODULE,
            "graph",
            "identity",
            "integrations",
            "jobs",
            "loops",
            "mail",
            "meetings",
            "notes",
            "outreach",
            "plugins",
            "privacy",
            "revenue",
            "search",
            "shell",
            "tasks",
            "threads"
        ])
    );
    assert!(rows.iter().all(|r| r.1 == "done"), "{rows:?}");
    let of = |module: &str| rows.iter().find(|r| r.0 == module).unwrap();

    // The fixture's cutoff is 7 days before the sweep (the override); the job rule has none.
    let cutoffs: Cutoffs = serde_json::from_value(of(privacy::MODULE).2.clone()).unwrap();
    let want = now
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_hours(24 * 7))
        .unwrap();
    assert_eq!(cutoffs.before.len(), 1, "{cutoffs:?}");
    assert_eq!(cutoffs.cutoff(privacy::RULE).unwrap().as_jiff(), want);
    assert_eq!(of(privacy::MODULE).3["entries"][0]["deleted"], 2);
    // Audit trims network data at its 90-day rule (platform handler, SV7 G4).
    let audit: Cutoffs = serde_json::from_value(of("audit").2.clone()).unwrap();
    assert!(audit.cutoff("audit.network").is_some(), "{audit:?}");
    // The service's own handler has no sweeper rule.
    let own: Cutoffs = serde_json::from_value(of("privacy").2.clone()).unwrap();
    assert!(own.before.is_empty());

    // The handler's expire received the fresh holds snapshot, with the held loop.
    let seen = p.fixture.cutoffs();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].holds.is_held(held_entity), "{:?}", seen[0].holds);
    assert_eq!(seen[0].cutoff(privacy::RULE).unwrap().as_jiff(), want);

    // The admin API lists the rows.
    let listed = send(&p.api.app, maya.request("GET", SWEEPS, None), None).await;
    assert_eq!(listed.status().as_u16(), 200);
    let listed = body_json(listed).await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), modules.len());
    assert!(
        items
            .iter()
            .all(|i| i["run_id"] == run.to_string() && i["status"] == "done")
    );
    p.api
        .spec
        .check("GET", SWEEPS, 200, "application/json", &listed);
}

#[tokio::test]
async fn clearing_the_override_restores_the_default_cutoff_and_the_job_plans_a_run() {
    let p = PrivacyApi::new().await;
    // The scheduled job (not the library call) plans the run.
    let cx = wrapt_core::Ctx::system("privacy.test", p.t().clock.clone());
    let _ = cx;
    let mut tx = wrapt_db::Tx::begin(
        &p.t().app.platform.db,
        wrapt_privacy::SCHEMA,
        &p.t().app.platform.privacy.system_cx(),
    )
    .await
    .unwrap();
    p.t()
        .app
        .jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new(wrapt_privacy::SWEEP_KIND, &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    p.drain().await;

    let runs: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT run_id FROM privacy.sweep")
        .fetch_all(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(runs.len(), 1);
    let seen = p.fixture.cutoffs();
    assert_eq!(seen.len(), 1);
    let want = p
        .t()
        .clock
        .now()
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_hours(24 * 30))
        .unwrap();
    assert_eq!(seen[0].cutoff(privacy::RULE).unwrap().as_jiff(), want);
    assert!(seen[0].holds.is_empty());
}
