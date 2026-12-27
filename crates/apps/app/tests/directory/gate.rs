//! The shared gate of the Directory-backed reads (DR4 design D1): a caller reads the Directory
//! only while the `directory` plugin is enabled and the back-fill and the last full drift run say
//! it is ready. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_crm_api::CreateCompany;
use wrapt_directory::DriftMode;

use crate::support::{self, TestApp};

async fn app() -> (TestApp, Ctx) {
    let t = support::app_with(Vec::new()).await;
    support::sync_jobs(&t).await;
    let cx = Ctx::system("directory.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    // Two organizations, so there is something to copy and to drift on.
    let service = wrapt_app::modules::crm::service(&t.app.platform);
    for n in 1..=2 {
        let body: CreateCompany = serde_json::from_value(json!({
            "name": format!("Gate Company {n}"), "domains": [format!("gate{n}.example")]
        }))
        .unwrap();
        service.create_company(&cx, body).await.unwrap();
    }
    (t, cx)
}

async fn backfill_and_check(t: &TestApp, cx: &Ctx) -> u64 {
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    assert!(job.run(cx, 7, || false).await.unwrap().done);
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    drift.check(cx, DriftMode::Full).await.unwrap().drift
}

async fn set_state(t: &TestApp, id: &str, state: &str) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state)
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

#[tokio::test]
async fn gate_waits_for_backfill() {
    let (t, cx) = app().await;
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(!gate.serves(&cx).await, "fresh app: back-fill not done");
    assert_eq!(backfill_and_check(&t, &cx).await, 0);
    assert!(gate.serves(&cx).await, "after back-fill and a full run");
}

#[tokio::test]
async fn gate_closed_while_directory_disabled() {
    let (t, cx) = app().await;
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert_eq!(backfill_and_check(&t, &cx).await, 0);
    assert!(gate.serves(&cx).await);
    set_state(&t, "directory", "disabled").await;
    assert!(!gate.serves(&cx).await, "plugin disabled");
    set_state(&t, "directory", "enabled").await;
    assert!(gate.serves(&cx).await, "plugin enabled again");
}

#[tokio::test]
async fn gate_closed_after_drift_found() {
    let (t, cx) = app().await;
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert_eq!(backfill_and_check(&t, &cx).await, 0);
    assert!(gate.serves(&cx).await);
    // The previous binary's write: it skips the Directory.
    sqlx::query("UPDATE crm.company SET name = 'Renamed' WHERE number = 1")
        .execute(t.test.admin())
        .await
        .unwrap();
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    assert!(drift.check(&cx, DriftMode::Full).await.unwrap().drift > 0);
    assert!(!gate.serves(&cx).await, "a full run found drift");
}

#[tokio::test]
async fn gate_waits_for_rules_copy() {
    let (t, cx) = app().await;
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert_eq!(backfill_and_check(&t, &cx).await, 0);
    assert!(gate.serves(&cx).await);
    let copied: bool =
        sqlx::query_scalar("SELECT rules_copied_at IS NOT NULL FROM directory.sync_state")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(copied, "the back-fill copied the rules");
    // An installation whose row copy finished before the rules existed: complete and clean, but
    // the rules are not copied.
    sqlx::query("UPDATE directory.sync_state SET rules_copied_at = NULL")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert!(!gate.serves(&cx).await, "the rules are not copied yet");
    // The job copies the rules once and the gate opens, without a new pass over the rows.
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    let progress = job.run(&cx, 7, || false).await.unwrap();
    assert!(progress.done && progress.rows == 0, "{progress:?}");
    assert!(gate.serves(&cx).await, "the rules are copied");
}
