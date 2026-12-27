//! Cross-module saved-view reads preserve the query/layout split and caller visibility.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{Fx, http::Api};

async fn create(api: &Api, token: &str, collection: &str, name: &str, shared: bool) -> Value {
    let reply = api.call(token, "POST", "/api/v1/views", "/api/v1/views", Some(json!({
        "collection": collection, "name": name, "shared": shared,
        "query": {"filter":{"field":"priority","op":"eq","value":"high"},
            "text":"checkout", "sort":[{"field":"due","dir":"asc"}],
            "group_by":{"field":"status"}},
        "layout": {"view":"list","base_view":"my_assigned","completed_window":"all", "include_suggested":true}
    }))).await;
    assert_eq!(reply.status, 201, "{}", reply.body);
    reply.body
}

#[tokio::test]
async fn own_view_by_id_and_name_preserves_query_and_layout() {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let view = create(&api, "u1-session", "tasks", "Checkout", false).await;
    let reader = wrapt_shell::saved_view_reader(fx.deps.db.clone());
    for selector in [view["id"].as_str().unwrap(), "Checkout"] {
        let found = reader
            .read(&fx.ctx(1), "tasks", selector)
            .await
            .unwrap()
            .unwrap();
        let query: wrapt_core::query::QueryRequest =
            serde_json::from_value(view["query"].clone()).unwrap();
        assert_eq!(found.query, query);
        assert_eq!(found.layout, view["layout"]);
    }
}

#[tokio::test]
async fn shared_private_collection_and_guest_visibility() {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let shared = create(&api, "u1-session", "tasks", "Team", true).await;
    let private = create(&api, "u1-session", "tasks", "Private", false).await;
    let reader = wrapt_shell::saved_view_reader(fx.deps.db.clone());
    for selector in [shared["id"].as_str().unwrap(), "Team"] {
        assert!(
            reader
                .read(&fx.ctx(2), "tasks", selector)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            reader
                .read(&fx.ctx(2), "notes", selector)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            reader
                .read(&fx.ctx(9), "tasks", selector)
                .await
                .unwrap()
                .is_none()
        );
    }
    for selector in [private["id"].as_str().unwrap(), "Private"] {
        assert!(
            reader
                .read(&fx.ctx(2), "tasks", selector)
                .await
                .unwrap()
                .is_none()
        );
    }
    let guest = create(&api, "u9-session", "tasks", "Guest", false).await;
    assert!(
        reader
            .read(&fx.ctx(9), "tasks", guest["id"].as_str().unwrap())
            .await
            .unwrap()
            .is_none()
    );
}
