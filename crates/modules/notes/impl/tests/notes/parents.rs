//! Parent keys in list summaries and the space tree follow the caller's grants: a caller whose
//! grant covers only a child page never learns the parent's key.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::Principal;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpConfig, HttpContext, layers, openapi, problems};

use crate::support::{ADMIN, Fx};

const EDITOR: u128 = 2;

fn authenticated(principal: &Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal.clone()),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

/// The module's real routes behind the standard layers, with a limited agent and a full member.
async fn list(fx: &Fx, principal: &Principal) -> Value {
    let parts = wrapt_notes::routes(fx.deps.clone()).split().unwrap();
    let doc = openapi::finish(parts.openapi);
    let router = parts
        .router
        .merge(problems::router())
        .merge(openapi::spec_route(doc));
    let auth = StaticAuthenticator::new().with_token("tok", authenticated(principal));
    let cx = Arc::new(HttpContext::new(
        HttpConfig::new("https://wrapt.example"),
        Arc::new(auth),
        fx.deps.clock.clone(),
    ));
    let app = layers::apply(router, &parts.routes, cx);
    let request = Request::get("/api/v1/notes?limit=100")
        .header(header::AUTHORIZATION, "Bearer tok")
        .body(Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), 200);
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .unwrap()
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summaries_show_only_parents_the_caller_can_read() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(ADMIN, &space, "Secret roadmap").await;
    let leaf = fx.child(ADMIN, &space, Some(&root), "Granted page").await;

    let limited = fx.agent_cx_limited(EDITOR, &[(leaf.id.as_uuid(), &leaf.key)]);
    let full = fx.cx_of(EDITOR).await;

    // The list.
    let parent_of = |body: &Value, key: &str| -> Value {
        body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["key"] == key)
            .unwrap_or_else(|| panic!("{key} not listed: {body}"))["parent"]
            .clone()
    };
    let seen = list(&fx, limited.principal()).await;
    assert_eq!(parent_of(&seen, &leaf.key), Value::Null, "{seen}");
    assert!(!seen.to_string().contains(&root.key), "{seen}");
    let seen = list(&fx, full.principal()).await;
    assert_eq!(parent_of(&seen, &leaf.key), Value::String(root.key.clone()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tree_shows_only_parents_the_caller_can_read() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let root = fx.note(ADMIN, &space, "Secret roadmap").await;
    let leaf = fx.child(ADMIN, &space, Some(&root), "Open page").await;
    // The parent is restricted to its owner; the member of the space still reads the child.
    sqlx::query(
        "UPDATE notes.note SET visibility = 'restricted', acl_principals = ARRAY[owner_id]
         WHERE id = $1",
    )
    .bind(root.id.as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();

    let member = fx.cx_of(EDITOR).await;
    let tree = fx.service.tree(&member, space.id).await.unwrap();
    let node = tree.iter().find(|n| n.key == leaf.key).unwrap();
    assert_eq!(node.parent, None, "{tree:?}");
    assert!(
        tree.iter().all(|n| n.key != root.key),
        "the restricted page is not listed"
    );
    let owner = fx.cx_of(ADMIN).await;
    let tree = fx.service.tree(&owner, space.id).await.unwrap();
    let node = tree.iter().find(|n| n.key == leaf.key).unwrap();
    assert_eq!(node.parent.as_deref(), Some(root.key.as_str()));
}
