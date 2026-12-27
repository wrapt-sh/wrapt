//! Shared helpers for the query follow-up regressions.
use super::{http::Api, http::Reply, member};
use serde_json::Value;
use wrapt_tasks_api::Task;

pub async fn create(app: &Api, input: Value) -> Task {
    app.fx
        .service
        .create(
            &app.fx.cx(member(1)),
            serde_json::from_value(input).unwrap(),
        )
        .await
        .unwrap()
}

pub async fn query(app: &Api, token: &str, body: Value) -> Reply {
    let uri = "/api/v1/tasks:query";
    app.call(token, "POST", uri, uri, &[], Some(body)).await
}

pub async fn ok(app: &Api, token: &str, body: Value) -> Value {
    let reply = query(app, token, body).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.body
}

pub fn keys(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["key"].as_str().unwrap().to_owned())
        .collect()
}
