//! Catalog metrics in `GET /api/v1/search` (plan DT6 I1, contract C12): a `MET-n` row is found by
//! name, key and description by a member; a token without the product scope does not find it; a
//! revenue metric needs the `revenue` data class, as the catalog list does; a rename moves the
//! index. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::integrations::{Api, Session};
use support::session_cx;
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{CatalogService, CreateMetric};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, DataClassSet, Role};

fn spec(slug: &str, name: &str, description: &str) -> Value {
    json!({
        "slug": slug, "name": name, "description": description, "source": "product",
        "namespace": "toucan", "type": "unique", "unit": "account",
        "event": "workspace_created", "grain": "week",
    })
}

async fn settle(api: &Api) {
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
}

/// What `GET /search` finds for `q` among metrics, as `(ref, title)`.
async fn find(api: &Api, who: &Session, q: &str) -> Vec<(String, String)> {
    let uri = format!("/api/v1/search?q={q}&kinds=metric");
    let (status, _, body) = api.call(Some(who), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| {
            (
                h["ref"].as_str().unwrap().to_owned(),
                h["title"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn has(hits: &[(String, String)], key: &str) -> bool {
    hits.iter().any(|h| h.0 == key)
}

async fn create(api: &Api, who: &Session, body: Value) -> String {
    let (status, _, made) = api
        .call(
            Some(who),
            "POST",
            "/api/v1/analytics/catalog/metrics",
            Some(&json!({"spec": body})),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    made["key"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_metric_is_found_by_name_key_and_description_and_the_index_follows_a_rename() {
    let api = Api::new_relaxed(&[]).await;
    let key = create(
        &api,
        &api.tom,
        spec(
            "zeppelin_active",
            "Zeppelin weekly actives",
            "quokka-heavy cohort",
        ),
    )
    .await;
    settle(&api).await;
    assert_eq!(key, "MET-1");
    for q in ["Zeppelin", "quokka-heavy", "MET-1"] {
        let hits = find(&api, &api.maya, q).await;
        assert!(has(&hits, &key), "{q}: {hits:?}");
    }
    let hits = find(&api, &api.maya, "Zeppelin").await;
    assert_eq!(hits[0].1, "Zeppelin weekly actives");

    // A display rename moves the index: the old term no longer finds it.
    let (status, body, _) = api
        .call_with(
            Some(&api.tom),
            "PATCH",
            &format!("/api/v1/analytics/catalog/metrics/{key}"),
            Some(&json!({"name": "Hammock weekly actives"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    settle(&api).await;
    assert!(!has(&find(&api, &api.maya, "Zeppelin").await, &key));
    assert!(has(&find(&api, &api.maya, "Hammock").await, &key));
}

fn analytics_deps(api: &Api) -> AnalyticsDeps {
    let p = &api.t.app.platform;
    AnalyticsDeps {
        db: p.db.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        clickhouse: p.clickhouse.clone(),
        archive: None,
        jobs: wrapt_jobs::LateJobs::new(),
    }
}

#[tokio::test]
async fn a_revenue_metric_needs_the_revenue_class_in_search_as_in_the_catalog() {
    let api = Api::new_relaxed(&[]).await;
    let cx = session_cx(&api.t, support::TOM, Role::Member, 60);
    let cx = Ctx::builder(
        cx.actor().clone(),
        cx.principal()
            .clone()
            .with_data_classes(DataClassSet::from_iter([DataClass::Revenue])),
        api.t.clock.clone(),
    )
    .build()
    .unwrap();
    let service = Arc::new(wrapt_analytics::service(analytics_deps(&api)));
    let made = CatalogService::create(
        &*service,
        &cx,
        CreateMetric {
            spec: Some(
                serde_json::from_value(json!({
                    "slug": "mrr_new", "name": "Zeppelin new MRR", "source": "revenue",
                    "namespace": "toucan", "type": "sum", "unit": "account",
                    "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                             "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
                }))
                .unwrap(),
            ),
            yaml: None,
        },
    )
    .await
    .unwrap();
    settle(&api).await;
    // A session without the class finds nothing, for a member and for an admin.
    for who in [&api.tom, &api.maya] {
        let hits = find(&api, who, "Zeppelin").await;
        assert!(!has(&hits, &made.key), "{hits:?}");
    }
    // The catalog list shows it to nobody without the class either.
    let (status, _, list) = api
        .call(
            Some(&api.maya),
            "GET",
            "/api/v1/analytics/catalog/metrics",
            None,
        )
        .await;
    assert_eq!(status, 200, "{list}");
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["key"] != json!(made.key)),
        "{list}"
    );
}
