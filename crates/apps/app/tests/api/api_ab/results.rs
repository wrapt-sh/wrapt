//! The planner, manual results, import and decisions through the composed application (DT10
//! A15 and A16), against the real Tasks module.
use super::fixture::World;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/ab";

async fn experiment(w: &World, task: &str) -> String {
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            LIST,
            LIST,
            Some(json!({
                "title": "Annual plan first",
                "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
                "origin_task": task,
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
    b["key"].as_str().unwrap().to_owned()
}

async fn stop(w: &World, key: &str) {
    sqlx::query("UPDATE experiments.experiment SET status = 'stopped', stopped_at = now(), started_at = now() - interval '14 days', stop_reason = 'end_date' WHERE number = $1")
        .bind(key.trim_start_matches("AB-").parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
}

fn ab14() -> Value {
    json!({"metrics": [{
        "metric": "Checkout start rate", "role": "primary",
        "arms": [
            {"variant_key": "A", "units": 4812, "conversions": 196},
            {"variant_key": "B", "units": 4790, "conversions": 221}
        ]
    }]})
}

#[tokio::test]
async fn the_planner_answers_the_prd_example_and_a_catalog_metric_is_unavailable() {
    let w = World::new().await;
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab:plan",
            "/api/v1/ab:plan",
            Some(
                json!({"metric_type": "conversion", "baseline": 0.0407, "mde_rel": 0.13,
                        "eligible_units_per_day": 690}),
            ),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["duration_days"], 70);
    assert_eq!(b["exceeds_max_duration"], true);
    let per_arm = b["units_per_arm"][0].as_u64().unwrap();
    assert!((22_800..=23_600).contains(&per_arm), "{per_arm}");
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab:plan",
            "/api/v1/ab:plan",
            Some(json!({"metric_type": "conversion", "baseline": 0.0407, "mde_rel": 0.13})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert!(b["duration_days"].is_null() && b["weeks"].is_null(), "{b}");
    assert!(b["total_units"].as_u64().unwrap() > 40_000, "{b}");

    // An unknown catalog metric is a 404; a real one takes its baseline from C3.
    let plan = |key: &str| json!({"metric": {"key": key, "version": 1}, "mde_rel": 0.1, "eligible_units_per_day": 690});
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab:plan",
            "/api/v1/ab:plan",
            Some(plan("MET-1")),
        )
        .await;
    assert_eq!(s, 404, "{b}");
    let catalog = "/api/v1/analytics/catalog/metrics";
    let spec = json!({"slug": "signups", "name": "Fictional signups", "source": "product",
        "namespace": "toucan", "type": "unique", "unit": "visitor", "event": "workspace_created"});
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            catalog,
            catalog,
            Some(json!({"spec": spec})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab:plan",
            "/api/v1/ab:plan",
            Some(plan("MET-1")),
        )
        .await;
    // A `unique` metric has no per-unit variance in C3: a field error, not a guess.
    assert_eq!(s, 422, "{b}");
    assert!(b.to_string().contains("baseline_unavailable"), "{b}");

    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab:plan",
            "/api/v1/ab:plan",
            Some(json!({"metric_type": "conversion", "mde_rel": 0.1})),
        )
        .await;
    assert_eq!(s, 422, "{b}");
}

#[tokio::test]
async fn manual_results_then_a_decision_create_the_follow_up_task() {
    let w = World::new().await;
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let key = experiment(&w, task["key"].as_str().unwrap()).await;
    let results = format!("/api/v1/ab/{key}/manual-results");
    let template = "/api/v1/ab/{key}/manual-results";

    // Still a draft: no results yet.
    let (s, _) = w
        .call(&w.tom, "PATCH", template, &results, Some(ab14()))
        .await;
    assert_eq!(s, 409);
    stop(&w, &key).await;
    let (s, b) = w
        .call(&w.tom, "PATCH", template, &results, Some(ab14()))
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["kind"], "manual");
    let lift = b["stats"]["primary"]["lift"].as_f64().unwrap();
    assert!((lift - 0.13).abs() < 0.01, "{lift}");

    // The list shows the number.
    let (s, page) = w
        .get(
            &w.tom,
            LIST,
            &format!("{LIST}?origin_task={}", task["key"].as_str().unwrap()),
        )
        .await;
    assert_eq!(s, 200, "{page}");
    assert!(
        page["items"][0]["primary_result"]["lift"]
            .as_f64()
            .is_some(),
        "{page}"
    );

    // Deciding: the rationale is required; the other member cannot decide.
    let decide = format!("/api/v1/ab/{key}:decide");
    let template = "/api/v1/ab/{key}:decide";
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            template,
            &decide,
            Some(json!({"outcome": "ship", "variant_key": "B", "rationale": " "})),
        )
        .await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/rationale");
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            template,
            &decide,
            Some(json!({"outcome": "ship", "variant_key": "B",
                        "rationale": "Annual first is safe to roll out."})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["experiment"]["status"], "decided");
    assert_eq!(b["decision"]["outcome"], "ship");
    assert_eq!(b["decision"]["verdict"], "inconclusive");
    // No flag is bound, so only the rollout task exists.
    let tasks = b["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{b}");
    assert_eq!(
        tasks[0]["title"],
        format!("Roll out {key} variant B to 100%")
    );
    let rollout = tasks[0]["key"].as_str().unwrap();
    let (s, t) = w
        .get(
            &w.tom,
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{rollout}"),
        )
        .await;
    assert_eq!(s, 200, "{t}");
    assert_eq!(t["source"]["ref"], key);

    // The detail carries the decision, and a second decision is a conflict.
    let (s, e) = w
        .get(&w.tom, "/api/v1/ab/{key}", &format!("/api/v1/ab/{key}"))
        .await;
    assert_eq!(s, 200, "{e}");
    assert_eq!(e["decision"]["outcome"], "ship");
    assert!(
        e["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "follow_up")
    );
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            template,
            &decide,
            Some(json!({"outcome": "rollback", "rationale": "Changed my mind."})),
        )
        .await;
    assert_eq!(s, 409, "{b}");

    // Iterating makes a draft with the same origin.
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab/{key}:iterate",
            &format!("/api/v1/ab/{key}:iterate"),
            Some(json!({})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["status"], "draft");
    assert_eq!(b["origin_task"]["key"], task["key"]);
}

#[tokio::test]
async fn an_srm_alert_blocks_until_acknowledged_through_the_route() {
    let w = World::new().await;
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let key = experiment(&w, task["key"].as_str().unwrap()).await;
    stop(&w, &key).await;
    let n: i64 = key.trim_start_matches("AB-").parse().unwrap();
    let alert: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO experiments.alert (id, experiment_id, kind, opened_at)
         SELECT gen_random_uuid(), id, 'srm', now() FROM experiments.experiment WHERE number = $1 RETURNING id",
    )
    .bind(n)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    let decide = format!("/api/v1/ab/{key}:decide");
    let body = json!({"outcome": "rollback", "rationale": "Keep the control.",
                      "early_decision_reason": "Board deadline."});
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab/{key}:decide",
            &decide,
            Some(body.clone()),
        )
        .await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/alerts");
    let ack = format!("/api/v1/ab/{key}/alerts/{alert}:acknowledge");
    let template = "/api/v1/ab/{key}/alerts/{id}:acknowledge";
    let (s, b) = w
        .call(&w.tom, "POST", template, &ack, Some(json!({})))
        .await;
    assert_eq!(s, 422, "{b}");
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            template,
            &ack,
            Some(json!({"reason": "Bot filter fixed."})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert!(b["resolved_at"].is_string());
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/ab/{key}:decide",
            &decide,
            Some(body),
        )
        .await;
    assert_eq!(s, 200, "{b}");
}

#[tokio::test]
async fn the_import_dry_run_writes_nothing_and_the_commit_creates_the_experiments() {
    let w = World::new().await;
    let header = "title,task_key,hypothesis,metric,variants,units_A,conv_A,units_B,conv_B,start,end,decision,rationale";
    let csv = format!(
        "{header}\nAnnual first,,If annual first then upgrades rise because it is cheaper.,Checkout start rate,Control|Annual first,4812,196,4790,221,2026-09-01,2026-09-21,ship B,Rolled out\n\
         Broken,,x,Signups,Control|Variant,100,150,100,20,2026-09-01,2026-09-21,,\n"
    );
    let dry = w
        .send(
            &w.tom,
            "POST",
            "/api/v1/ab:import",
            "/api/v1/ab:import",
            &[],
            Some(json!({"csv": csv})),
        )
        .await;
    assert_eq!(dry.status, 200, "{}", dry.body);
    assert_eq!(dry.body["committed"], false);
    assert_eq!(
        (dry.body["valid"].as_u64(), dry.body["invalid"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(
        dry.body["rows"][1]["errors"][0]["pointer"],
        "/rows/3/conv_A"
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM experiments.experiment")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);

    // A commit with a problem is refused whole.
    let refused = w
        .send(
            &w.tom,
            "POST",
            "/api/v1/ab:import",
            "/api/v1/ab:import?commit=true",
            &[],
            Some(json!({"csv": csv})),
        )
        .await;
    assert_eq!(refused.status, 422, "{}", refused.body);
    let good = csv.lines().take(2).collect::<Vec<_>>().join("\n");
    let done = w
        .send(
            &w.tom,
            "POST",
            "/api/v1/ab:import",
            "/api/v1/ab:import?commit=true",
            &[],
            Some(json!({"csv": good})),
        )
        .await;
    assert_eq!(done.status, 200, "{}", done.body);
    let experiment = done.body["rows"][0]["experiment"].as_str().unwrap();
    let task = done.body["rows"][0]["task"].as_str().unwrap();
    let (s, e) = w
        .get(
            &w.tom,
            "/api/v1/ab/{key}",
            &format!("/api/v1/ab/{experiment}"),
        )
        .await;
    assert_eq!(s, 200, "{e}");
    assert_eq!(e["status"], "decided");
    assert_eq!(e["origin_task"]["key"], task);
    let (s, t) = w
        .get(
            &w.tom,
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{task}"),
        )
        .await;
    assert_eq!(s, 200, "{t}");
    assert_eq!(t["type"], "ab");
}
