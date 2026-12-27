//! Health, the results read and the refresh limit through the composed application (DT10 A14).
use super::fixture::World;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/ab";

async fn running(w: &World) -> String {
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({
                "title": "Annual plan first",
                "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
                "origin_task": task["key"],
                "surface": "web",
                "results_mode": "manual",
                "variants": [
                    {"key": "A", "name": "Monthly first", "description": "Today", "weight": 0.5},
                    {"key": "B", "name": "Annual first", "description": "Annual on top", "weight": 0.5}
                ],
                "metrics": [{"name": "Checkout start rate", "role": "primary"}]
            })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let key = b["key"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE experiments.experiment SET status = 'running', started_at = now(), planned_end_at = now() + interval '14 days', phase = 1 WHERE number = $1")
        .bind(key.trim_start_matches("AB-").parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    key
}

#[tokio::test]
async fn refresh_answers_the_health_once_per_ten_minutes_and_the_results_page_shows_it() {
    let w = World::new().await;
    let key = running(&w).await;
    let results = format!("/api/v1/ab/{key}/results");
    let results_template = "/api/v1/ab/{key}/results";
    let (s, b) = w.get(&w.tom, results_template, &results).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["health"], Value::Null);
    assert_eq!(b["snapshots"], json!([]));

    let refresh = format!("/api/v1/ab/{key}:refresh");
    let template = "/api/v1/ab/{key}:refresh";
    let (s, b) = w.call(&w.tom, "POST", template, &refresh, None).await;
    assert_eq!(s, 200, "{b}");
    // No exposure store is wired yet: the date checks ran.
    assert_eq!(b["exposures"], "unavailable");

    let again = w.send(&w.tom, "POST", template, &refresh, &[], None).await;
    assert_eq!(again.status, 429, "{}", again.body);
    assert_eq!(again.body["code"], "rate_limited");
    let retry: u64 = again.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=600).contains(&retry));

    let (s, b) = w.get(&w.tom, results_template, &results).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["health"]["exposures"], "unavailable");
    assert!(b["health_at"].is_string());
    assert_eq!(b["alerts"], json!([]));
}
