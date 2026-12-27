//! Replays (plan D6): every fixture applied twice, as the same event again (dedupe) and as a
//! new event with the same payload, leaves the links, statuses and events exactly as one
//! application did.
use crate::support::github::G;
use serde_json::json;

#[tokio::test]
async fn every_fixture_is_idempotent() {
    let g = G::new().await;
    let dir = format!("{}/tests/tasks/fixtures/github", env!("CARGO_MANIFEST_DIR"));
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .trim_end_matches(".json")
                .to_owned()
        })
        .collect();
    names.sort();
    assert!(names.len() >= 14, "{names:?}");
    for (n, name) in names.iter().enumerate() {
        let task = g.task(&format!("Replay {name}")).await;
        let over = json!({"number": 1000 + n});
        let over = if name.starts_with("branch_") {
            json!({})
        } else {
            over
        };
        let payload = G::item(name, &[&task.key], &over);
        g.emit(&payload).await;
        g.drain().await;
        let once = g.world().await;

        // The same event again: the dedupe row stops it.
        wrapt_testkit::events::replay(&g.events, g.fx.test.db(), "tasks.github")
            .await
            .unwrap();
        assert_eq!(g.world().await, once, "{name}: same event id");

        // A new event with the same payload.
        g.emit(&payload).await;
        g.drain().await;
        assert_eq!(g.world().await, once, "{name}: new event id");
    }
}
