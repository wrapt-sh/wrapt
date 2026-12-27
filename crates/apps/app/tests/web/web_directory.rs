//! `PropertyDirectory` (plan DT5 D1): the in-process property read the web module uses. A member
//! reads a property the analytics admin API would refuse them; an unknown slug is `NotFound`; the
//! `analytics.enabled` gate still applies. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{MAYA, TOM, app_with, load_fixture_people, session_cx};
use wrapt_analytics::{AnalyticsDeps, service};
use wrapt_analytics_api::{AnalyticsError, CreateProperty, PropertyDirectory, PropertyKind};
use wrapt_core::principal::Role;

#[tokio::test]
async fn directory_reads_for_a_member_and_reports_unknown_slugs() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let p = &t.app.platform;
    let analytics = service(AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: p.late_jobs.clone(),
    });
    let admin = session_cx(&t, MAYA, Role::Admin, 0);
    let member = session_cx(&t, TOM, Role::Member, 0);

    let create: CreateProperty = serde_json::from_value(serde_json::json!({
        "slug": "shop",
        "name": "Shop",
        "kind": "web",
        "hosts": [{"host": "www.shop.example", "environment": "production"}],
    }))
    .unwrap();
    assert_eq!(create.kind, PropertyKind::Web);
    analytics.create(&admin, create).await.unwrap();

    // The admin routes refuse a member; the directory does not.
    assert_eq!(
        analytics.get(&member, "shop").await.unwrap_err(),
        AnalyticsError::Forbidden
    );
    let one = PropertyDirectory::property(&analytics, &member, "shop")
        .await
        .unwrap();
    assert_eq!(one.slug, "shop");
    assert_eq!(one.hosts[0].host, "www.shop.example");
    let all = PropertyDirectory::properties(&analytics, &member)
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(
        PropertyDirectory::property(&analytics, &member, "nope")
            .await
            .unwrap_err(),
        AnalyticsError::NotFound
    );
}
