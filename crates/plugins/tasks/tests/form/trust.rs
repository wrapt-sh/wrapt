//! The same Tasks from a marketplace that is not ours: a loop has to name each of its tools.

use serde_json::json;

use crate::loops_world::{Options, World, failed};
use crate::packages::MARKET;
use crate::tasks_form::{self, Tasks};

#[tokio::test]
async fn a_loop_does_not_get_the_tools_of_somebody_elses_plugin_unless_it_names_them() {
    let w = World::on(tasks_form::database().await, Options::default()).await;
    let _tasks = Tasks::start(&w.t).await;
    let (_, up) = w.running(w.definition(&json!({}))).await;
    let create = |key: &str| json!({"title": "Fix the login error", "idempotency_key": key});
    let trust = async |trust: &str| {
        sqlx::query("UPDATE plugins.marketplace SET trust = $2 WHERE id = $1")
            .bind(MARKET)
            .bind(trust)
            .execute(w.t.test.admin())
            .await
            .unwrap();
    };
    for other in ["verified", "unverified"] {
        trust(other).await;
        for (tool, arguments) in [
            ("tasks_create", create(other)),
            ("tasks_search", json!({"text": "login"})),
        ] {
            let refused = w.agent_call(&up, tool, arguments).await;
            assert!(failed(&refused), "{other}: {tool}: {refused}");
            let said = refused.to_string();
            assert!(said.contains("not declared by this loop"), "{said}");
        }
    }
    assert_eq!(w.task_count().await, 0);

    // The run has not ended, and with our marketplace the same call goes through.
    trust("first-party").await;
    let wrote = w.agent_call(&up, "tasks_create", create("ours")).await;
    assert!(!failed(&wrote), "{wrote}");
    assert_eq!(w.task_count().await, 1);
}
