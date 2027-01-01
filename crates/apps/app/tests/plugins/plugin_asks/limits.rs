//! A program that asks without end takes nothing away from people.

use std::time::{Duration, Instant};

use futures_util::future::join_all;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::reads::connect;
use super::world::{ALL, Program, Who, World};
use crate::support::TOM;
use crate::support::integrations::{Api, Github, borrowed, master_key};

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_holds_few_places_and_not_for_long() {
    let github = Github::start().await;
    // An answer that does not come.
    Mock::given(method("GET"))
        .and(path("/repos/acme-example/api/pulls/8"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(60)))
        .mount(&github.server)
        .await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    connect(&api).await;
    let w = World::of(api).await;
    let program = Program::new(&w.api, ALL, &[]);

    let started = Instant::now();
    let question = json!({"repository": "acme-example/api", "number": 8});
    let asked = (0..8).map(|_| program.ask(Who::Itself, "github/pull_request", question.clone()));
    let people = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        // Every other question of the plugin waits too, and nobody else does.
        let projects = json!({"ids": [w.here]});
        let (status, body) = program
            .ask(Who::Itself, "projects/find_many", projects)
            .await;
        assert_eq!((status, &body["code"]), (429, &json!("rate_limited")));
        let tasks = w
            .rest(&w.api.tom, "GET", "/api/v1/tasks?project=here", json!(null))
            .await;
        assert!(tasks["items"].is_array(), "{tasks}");
        assert!(started.elapsed() < Duration::from_secs(15));
    };
    let (answers, ()) = tokio::join!(join_all(asked), people);
    let with = |status: u16| answers.iter().filter(|(s, _)| *s == status).count();
    assert_eq!((with(429), with(504)), (2, 6), "{answers:?}");
    assert!(started.elapsed() < Duration::from_secs(40));
    // The places are free again.
    let projects = json!({"ids": [w.here]});
    let found = program
        .ok(Who::Itself, "projects/find_many", projects)
        .await;
    assert_eq!(found.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_question_has_a_size() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let tom = w.cx(TOM).await;
    let long = json!({"handles": ["x".repeat(300 * 1024)]});
    let refused = program.refused(Who::Asking(&tom), "people/by_handle", long);
    assert_eq!(refused.await, (413, "payload_too_large".to_owned()));
}
