//! The lifecycle routes through the composed application (DT10 A7/A8): the checklist, submit with
//! a `422` that lists what is missing, approve, start, stop with a PRD reason, extend, re-plan,
//! QA and the A/A state of a property.
use super::fixture::World;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/ab";

fn method(name: &str, key: &str) -> (String, String) {
    (
        format!("/api/v1/ab/{{key}}:{name}"),
        format!("/api/v1/ab/{key}:{name}"),
    )
}

async fn post(
    w: &World,
    who: &super::fixture::Browser,
    name: &str,
    key: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let (template, uri) = method(name, key);
    w.call(who, "POST", &template, &uri, body).await
}

#[tokio::test]
async fn an_experiment_goes_from_draft_to_stopped_through_the_lifecycle_routes() {
    let w = World::new().await;
    let (maya, tom) = (&w.maya, &w.tom);
    let admin = w.t.test.admin();
    // The A/A item is not what this test is about.
    let (s, b) = w
        .call(
            maya,
            "PATCH",
            "/api/v1/admin/settings/{key}",
            "/api/v1/admin/settings/ab.aa_policy",
            Some(json!({"value": "none"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.t.app.platform.settings.load().await.unwrap();

    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let (s, b) = w
        .call(
            tom,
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
                    {"key": "A", "name": "Monthly first", "description": "Today's pricing page", "weight": 0.5},
                    {"key": "B", "name": "Annual first", "description": "Annual plan on top", "weight": 0.5}
                ],
                "metrics": [
                    {"name": "Upgrade rate", "role": "primary"},
                    {"name": "Refund rate", "role": "guardrail"}
                ],
                "planned_units_per_arm": 5000
            })),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let key = b["key"].as_str().unwrap().to_owned();
    assert_eq!(
        b["variants"][1]["preview_url"],
        format!("?hx_force={key}:B")
    );

    // The checklist says what is missing, and submit refuses with the same list.
    let checklist = format!("/api/v1/ab/{key}/checklist");
    let (s, b) = w.get(tom, "/api/v1/ab/{key}/checklist", &checklist).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["ready"], false);
    let missing: Vec<&str> = b["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["state"] == "missing")
        .map(|i| i["key"].as_str().unwrap())
        .collect();
    assert_eq!(missing, ["plan", "flag", "qa"], "{b}");
    let (s, b) = post(&w, tom, "submit", &key, None).await;
    assert_eq!(s, 422, "{b}");
    let pointers: Vec<&str> = b["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["pointer"].as_str().unwrap())
        .collect();
    assert_eq!(
        pointers,
        ["/checklist/plan", "/checklist/flag", "/checklist/qa"]
    );

    // Fill the gaps: the end date, a flag (Group 4 binds flags through the API), QA on both arms.
    let end = "2026-12-01T00:00:00Z";
    let (s, b) = w
        .call(
            tom,
            "PATCH",
            "/api/v1/ab/{key}",
            &format!("/api/v1/ab/{key}"),
            Some(json!({"end_at": end})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["end_at"], end);
    // The flag is created from the experiment and each arm gets its value (Group 4).
    let (s, b) = w
        .call(
            tom,
            "PATCH",
            "/api/v1/ab/{key}",
            &format!("/api/v1/ab/{key}"),
            Some(json!({
                "new_flag": {"key": "annual-first", "flag_type": "boolean", "default_value": false},
                "flag_values": {"A": false, "B": true}
            })),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["flag"], "FF-1");
    assert_eq!(b["variants"][1]["flag_value"], true);
    for arm in ["A", "B"] {
        let (s, b) = post(
            &w,
            tom,
            "qa",
            &key,
            Some(json!({"variant_key": arm, "checked": true})),
        )
        .await;
        assert_eq!(s, 200, "{b}");
    }
    let (s, b) = w.get(tom, "/api/v1/ab/{key}/checklist", &checklist).await;
    assert_eq!((s, &b["ready"]), (200, &json!(true)), "{b}");

    // Submit, then the admin approves; the owner may start, a stranger may not.
    let (s, b) = post(&w, tom, "submit", &key, None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(
        (b["status"].as_str(), b["review_state"].as_str()),
        (Some("review"), Some("pending"))
    );
    let (s, b) = post(&w, tom, "start", &key, None).await;
    assert_eq!(s, 409, "an unapproved test does not start: {b}");
    let (s, b) = post(&w, maya, "reject", &key, Some(json!({"reason": " "}))).await;
    assert_eq!(s, 422, "{b}");
    let (s, b) = post(&w, maya, "approve", &key, None).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["review_state"], "approved");
    let (s, _) = post(&w, tom, "start", &key, None).await;
    assert_eq!(s, 200);
    let (template, uri) = method("start", &key);
    let r = w
        .send(tom, "POST", &template, &uri, &[("if-match", "\"1\"")], None)
        .await;
    assert_eq!(r.status, 412, "a stale version is refused: {}", r.body);

    // Running: extend, re-plan, then stop with a reason the PRD lists.
    let (s, b) = post(
        &w,
        tom,
        "extend",
        &key,
        Some(json!({"end_at": "2026-12-15T00:00:00Z", "reason": "Traffic is low"})),
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["end_at"], "2026-12-15T00:00:00Z");
    let (s, b) = post(
        &w,
        tom,
        "replan",
        &key,
        Some(json!({"planned_units_per_arm": 8000, "reason": "Lower baseline"})),
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["planned_units_per_arm"], 8000);
    for bad in [
        json!({}),
        json!({"reason": "because"}),
        json!({"reason": null}),
    ] {
        let (s, b) = post(&w, tom, "stop", &key, Some(bad)).await;
        assert!((400..500).contains(&s) && s != 404, "{s} {b}");
    }
    let (s, b) = post(
        &w,
        tom,
        "stop",
        &key,
        Some(json!({"reason": "business", "text": "Pricing page redesign"})),
    )
    .await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["status"], "stopped");
    assert_eq!(b["stop_reason"], "business");
    let finals: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'ab.refresh' AND args->>'final' = 'true'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(finals, 1);
    w.drain().await;
}

#[tokio::test]
async fn the_aa_state_of_a_property_is_read_by_members_and_written_by_reviewers() {
    let w = World::new().await;
    // The composed analytics has no property with this slug until DT3a seeds one.
    let (s, b) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/ab/properties/{property}/aa",
            "/api/v1/ab/properties/nope/aa",
            None,
        )
        .await;
    assert_eq!(s, 404, "{b}");
    let (s, b) = w
        .call(
            &w.tom,
            "PATCH",
            "/api/v1/ab/properties/{property}/aa",
            "/api/v1/ab/properties/nope/aa",
            Some(json!({"status": "waived", "reason": "Low traffic"})),
        )
        .await;
    assert_eq!(s, 403, "{b}");
}
