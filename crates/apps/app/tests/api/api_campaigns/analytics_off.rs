//! A launch whose annotation job runs while the Analytics plugin is off (PL7): the launch
//! annotation is not written (Analytics is off, so it takes no write from another module), the
//! durable job waits instead of failing, and the annotation appears once Analytics is enabled
//! again.

use serde_json::json;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::api_campaigns::client::Api;

async fn set_analytics(api: &Api, state: &str) {
    sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'analytics'")
        .bind(state)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    api.t
        .app
        .platform
        .plugin_gate
        .refresh(&api.t.app.platform.plugins)
        .await
        .unwrap();
}

async fn annotations(api: &Api) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM analytics.annotation WHERE source = 'auto'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_launch_with_analytics_off_writes_no_annotation_and_the_job_waits_for_the_enable() {
    let api = Api::new().await;
    api.metric().await;
    let tom = &api.tom;
    let r = api
        .create(
            tom,
            json!({"name": "Autumn webinar", "type": "webinar", "slug": "autumn",
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["email"]}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let key = r.body["key"].as_str().unwrap().to_owned();
    let goal = json!({"metric_key": "MET-1", "target": 120.0, "due_date": "2026-12-31"});
    let r = api.send(tom, "POST", &key, "/goals", &[], Some(goal)).await;
    assert_eq!(r.status, 200, "{}", r.show());
    let link = json!({"destination_url": "https://www.example.com/autumn",
        "utm_source": "email", "utm_medium": "newsletter"});
    let r = api.send(tom, "POST", &key, "/links", &[], Some(link)).await;
    assert_eq!(r.status, 201, "{}", r.show());
    let r = api.act(tom, &key, "plan", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.show());
    let r = api.act(tom, &key, "launch", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.show());
    // The launch job is queued; the plugin is turned off before it runs.
    set_analytics(&api, "disabled").await;
    api.drain().await;
    let report = drain_until_idle(&api.t.app.jobs, api.t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(report.retried, 0, "{report:?}");
    assert_eq!(
        annotations(&api).await,
        0,
        "Analytics is off: nothing written"
    );
    // Enabled again: the waiting job writes the annotation.
    set_analytics(&api, "enabled").await;
    let report = drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(annotations(&api).await, 1, "{report:?}");
}
