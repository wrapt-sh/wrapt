//! A campaign's life through the REST API: create, edit with `ETag` and `If-Match`, goal, tracked
//! link, spend, the lifecycle to a closed campaign, the headline and the closed-state refusals.

use serde_json::json;

use crate::api_campaigns::client::Api;

fn spring() -> serde_json::Value {
    json!({
        "name": "Spring launch webinar", "type": "webinar", "slug": "spring-launch",
        "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin", "email"],
        "audience": "Engineering managers",
    })
}

#[tokio::test]
async fn a_campaign_goes_from_draft_to_closed() {
    let api = Api::new().await;
    api.metric().await;
    let tom = &api.tom;

    // Create: 201, Location, ETag, the owner defaults to the caller, names not ids.
    let r = api.create(tom, spring()).await;
    assert_eq!(r.status, 201, "{}", r.show());
    let key = r.body["key"].as_str().unwrap().to_owned();
    assert_eq!(key, "MC-1");
    assert_eq!(r.header("location"), "/api/v1/campaigns/MC-1");
    assert_eq!(r.header("etag"), "\"1\"");
    assert_eq!(r.body["status"], "draft");
    assert_eq!(r.body["owner"]["handle"], "@tom");
    assert!(
        r.body["allowed_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "plan")
    );

    // Edit: If-Match, a stale version is refused with the current version.
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"audience": "CTOs"})),
        )
        .await;
    assert_eq!((r.status, r.header("etag")), (200, "\"2\""), "{}", r.show());
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"1\"")],
            Some(json!({"audience": "VPs"})),
        )
        .await;
    assert_eq!(r.status, 412, "{}", r.show());
    assert_eq!(r.body["current_version"], 2);

    // Goal (a catalog metric), tracked link and spend.
    let goal = json!({"metric_key": "MET-1", "target": 120.0, "due_date": "2026-12-31"});
    let r = api.send(tom, "POST", &key, "/goals", &[], Some(goal)).await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(
        (r.body["version"].as_i64(), r.body["metric_name"].as_str()),
        (Some(1), Some("Fictional signups"))
    );
    let r = api.get(tom, &key, "/goals").await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);
    let link = json!({"destination_url": "https://www.example.com/webinar",
        "utm_source": "linkedin", "utm_medium": "social"});
    let r = api.send(tom, "POST", &key, "/links", &[], Some(link)).await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert!(
        r.body["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w == "campaigns.link_hosts_unset")
    );
    let code = r.body["code"].as_str().unwrap().to_owned();
    assert_eq!(r.body["utm_content"], code.as_str());
    let r = api.get(tom, &key, "/links").await;
    assert_eq!(r.body.as_array().unwrap().len(), 1);

    let r = api.get(tom, &key, "/spend").await;
    assert_eq!(
        (
            r.body["items"].as_array().unwrap().len(),
            r.body["total"].is_null()
        ),
        (0, true)
    );
    let spend = json!({"date": "2026-11-12", "amount": {"amount_minor": 125_000, "currency": "USD"},
        "channel": "linkedin", "note": "Sponsored posts"});
    let r = api
        .send(tom, "POST", &key, "/spend", &[], Some(spend))
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    let id = r.body["id"].as_str().unwrap().to_owned();
    assert!(r.header("location").ends_with(&id));
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            &format!("/spend/{id}"),
            &[("if-match", "\"1\"")],
            Some(json!({"amount": {"amount_minor": 130_000, "currency": "USD"}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["history"].as_array().unwrap().len(), 1);
    let r = api.get(tom, &key, "/spend").await;
    assert_eq!(
        r.body["total"],
        json!({"amount_minor": 130_000, "currency": "USD"})
    );

    // Lifecycle: plan, launch, pause, resume.
    for (action, body, status) in [
        ("plan", json!({}), "planned"),
        ("launch", json!({}), "live"),
        ("pause", json!({"note": "Waiting for the venue"}), "paused"),
        ("resume", json!({}), "live"),
    ] {
        let r = api.act(tom, &key, action, body).await;
        assert_eq!(r.status, 200, "{action}: {}", r.show());
        assert_eq!(r.body["status"], status, "{action}");
    }

    // The headline: the goal, the spend, no leads, so no cost per lead.
    let r = api.get(tom, &key, ":headline").await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["goal"]["metric_key"], "MET-1");
    assert_eq!(
        (r.body["leads"].as_i64(), r.body["cost_per_lead"].is_null()),
        (Some(0), true)
    );

    // Stop, measure; no window is due yet.
    let r = api
        .act(
            tom,
            &key,
            "stop",
            json!({"reason": "goal_met_early", "open_tasks": "keep"}),
        )
        .await;
    assert_eq!(
        (r.status, r.body["status"].as_str()),
        (200, Some("stopped")),
        "{}",
        r.show()
    );
    assert_eq!(r.body["stop"]["by"]["handle"], "@tom");
    let r = api.act(tom, &key, "measure", json!({})).await;
    assert_eq!(r.body["status"], "measuring", "{}", r.show());
    let r = api.get(tom, &key, "/readouts").await;
    assert_eq!(r.body.as_array().unwrap().len(), 4);
    assert!(
        r.body
            .as_array()
            .unwrap()
            .iter()
            .all(|w| w["state"] == "scheduled"),
        "{}",
        r.show()
    );
    let r = api
        .send(
            tom,
            "POST",
            &key,
            "/readouts/launch_30:take",
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.body["module_code"], "campaigns.window_not_ready");

    // Close needs a verdict and, with windows not due, a waiver for them.
    let verdict = json!({"met": true, "decision": "scale", "learn": "Webinars bring managers."});
    let r = api
        .act(tom, &key, "close", json!({"verdict": verdict.clone()}))
        .await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.body["module_code"], "campaigns.guard_failed");
    assert_eq!(r.body["guard"], "readouts");
    let mut waived = verdict;
    waived["waive"] = json!({"reason": "Closed early by the owner"});
    let r = api
        .act(tom, &key, "close", json!({"verdict": waived}))
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["status"], "closed");
    assert_eq!(
        r.body["verdict"]["waiver"]["reason"],
        "Closed early by the owner"
    );

    // A closed campaign refuses ordinary writes; its learning can be corrected.
    let r = api
        .send(
            tom,
            "PATCH",
            &key,
            "",
            &[("if-match", "\"99\"")],
            Some(json!({"audience": "x"})),
        )
        .await;
    assert_eq!(
        (r.status, r.body["module_code"].as_str()),
        (409, Some("campaigns.closed")),
        "{}",
        r.show()
    );
    let r = api
        .act(
            tom,
            &key,
            "correctVerdict",
            json!({"learn": "Managers, not CTOs.", "reason": "Misread"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(
        r.body["verdict"]["corrections"][0]["was"],
        "Webinars bring managers."
    );
}

#[tokio::test]
async fn the_list_filters_and_groups_by_status() {
    let api = Api::new().await;
    let (maya, tom) = (&api.maya, &api.tom);
    api.create(tom, spring()).await;
    api.create(tom, json!({"name": "Podcast tour", "type": "pr"}))
        .await;
    let r = api.act(tom, "MC-1", "plan", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.show());
    let list = "/api/v1/campaigns";
    let r = api
        .call(
            maya,
            "GET",
            list,
            "/api/v1/campaigns?q=status%3Aplanned",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let keys: Vec<_> = r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["MC-1"]);
    let r = api
        .call(
            maya,
            "POST",
            "/api/v1/campaigns:query",
            "/api/v1/campaigns:query",
            &[],
            Some(json!({"group_by": {"field": "status"}})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let groups: Vec<_> = r.body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["key"].as_str().unwrap(), g["count"].as_i64().unwrap()))
        .collect();
    assert!(
        groups.contains(&("draft", 1)) && groups.contains(&("planned", 1)),
        "{groups:?}"
    );
}

#[tokio::test]
async fn an_idempotent_create_replays_and_a_campaign_is_made_once() {
    let api = Api::new().await;
    let headers = [("idempotency-key", "create-spring-1")];
    let first = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/campaigns",
            "/api/v1/campaigns",
            &headers,
            Some(spring()),
        )
        .await;
    let again = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/campaigns",
            "/api/v1/campaigns",
            &headers,
            Some(spring()),
        )
        .await;
    assert_eq!((first.status, again.status), (201, 201), "{}", again.show());
    assert_eq!(first.body["key"], again.body["key"]);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    // The same key with another body is refused.
    let r = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/campaigns",
            "/api/v1/campaigns",
            &headers,
            Some(json!({"name": "Other"})),
        )
        .await;
    assert_eq!(
        (r.status, r.code()),
        (422, "idempotency_key_reused"),
        "{}",
        r.show()
    );
}
