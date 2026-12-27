//! The registry routes through the composed application (DT10 A6): create, read, patch with
//! `If-Match`, the list views and filters, and the role rules of D18.
use super::fixture::World;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/ab";
const ONE: &str = "/api/v1/ab/{key}";

fn keys(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap_or_else(|| panic!("not a page: {page}"))
        .iter()
        .map(|i| i["key"].as_str().unwrap().to_owned())
        .collect()
}

fn body(task: &str) -> Value {
    json!({
        "title": "Annual plan first",
        "hypothesis": "If the annual plan is shown first then more teams upgrade because it is cheaper per month.",
        "origin_task": task,
        "surface": "web"
    })
}

#[tokio::test]
async fn the_registry_routes_create_read_patch_and_list() {
    let w = World::new().await;
    let m = &w.maya;
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let task_key = task["key"].as_str().unwrap().to_owned();

    // Create.
    let r = w
        .send(m, "POST", LIST, LIST, &[], Some(body(&task_key)))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("location"), Some("/api/v1/ab/AB-1"));
    assert_eq!(r.header("etag"), Some("\"1\""));
    assert_eq!(r.body["key"], "AB-1");
    assert_eq!(r.body["status"], "draft");
    assert_eq!(r.body["origin_task"]["key"], task_key);
    assert_eq!(r.body["origin_task"]["title"], "Test the pricing page");
    assert!(
        r.body["owner"]["name"]
            .as_str()
            .is_some_and(|n| !n.is_empty())
    );
    assert_eq!(r.body["variants"].as_array().unwrap().len(), 2);

    // The origin is mandatory and must exist.
    let mut missing = body(&task_key);
    missing.as_object_mut().unwrap().remove("origin_task");
    let (s, b) = w.call(m, "POST", LIST, LIST, Some(missing)).await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/origin_task");
    let (s, b) = w.call(m, "POST", LIST, LIST, Some(body("T-999"))).await;
    assert_eq!(s, 422, "{b}");
    // An unknown member is a 400, not silently ignored.
    let mut unknown = body(&task_key);
    unknown["nope"] = json!(1);
    let (s, _) = w.call(m, "POST", LIST, LIST, Some(unknown)).await;
    assert_eq!(s, 400);

    // A catalog metric that does not exist is a field error on its key (the catalog is wired).
    let mut with_metric = body(&task_key);
    with_metric["metrics"] = json!([{"key": "signup_rate", "version": 1, "role": "primary"}]);
    let (s, b) = w.call(m, "POST", LIST, LIST, Some(with_metric)).await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/metrics/0/key");

    // Read, patch, stale patch.
    let (s, b) = w.get(m, ONE, "/api/v1/ab/AB-1").await;
    assert_eq!(s, 200, "{b}");
    let r = w
        .send(
            m,
            "PATCH",
            ONE,
            "/api/v1/ab/AB-1",
            &[("if-match", "\"1\"")],
            Some(json!({"title": "Annual plan default", "coverage": 0.5})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("etag"), Some("\"2\""));
    assert_eq!(r.body["title"], "Annual plan default");
    let r = w
        .send(
            m,
            "PATCH",
            ONE,
            "/api/v1/ab/AB-1",
            &[("if-match", "\"1\"")],
            Some(json!({"title": "Stale"})),
        )
        .await;
    assert_eq!(r.status, 412, "{}", r.body);
    let (s, _) = w.get(m, ONE, "/api/v1/ab/AB-404").await;
    assert_eq!(s, 404);

    // Lists: views, the named filters and the task summaries.
    let second = w.task(json!({"title": "Second idea"})).await;
    let r = w
        .send(
            m,
            "POST",
            LIST,
            LIST,
            &[],
            Some(body(second["key"].as_str().unwrap())),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let (s, page) = w.get(m, LIST, "/api/v1/ab?view=drafts").await;
    assert_eq!(s, 200, "{page}");
    let mut got = keys(&page);
    got.sort();
    assert_eq!(got, ["AB-1", "AB-2"]);
    let (_, page) = w.get(m, LIST, "/api/v1/ab?view=running").await;
    assert!(keys(&page).is_empty());
    let (_, page) = w
        .get(m, LIST, &format!("/api/v1/ab?origin_task={task_key}"))
        .await;
    assert_eq!(keys(&page), ["AB-1"]);
    assert_eq!(
        page["items"][0]["origin_task"]["title"],
        "Test the pricing page"
    );
    assert!(page["items"][0]["primary_result"].is_null());
    let (_, page) = w.get(m, LIST, "/api/v1/ab?surface=product").await;
    assert!(keys(&page).is_empty());
    let (_, page) = w.get(m, LIST, "/api/v1/ab?needs_decision=true").await;
    assert!(keys(&page).is_empty());
    let (_, page) = w.get(m, LIST, "/api/v1/ab?q=owner:@me").await;
    assert_eq!(keys(&page).len(), 2);
    let (s, _) = w.get(m, LIST, "/api/v1/ab?view=bogus").await;
    assert_eq!(s, 400);
    let (s, _) = w.get(m, LIST, "/api/v1/ab?has_alert=maybe").await;
    assert_eq!(s, 400);
}

#[tokio::test]
async fn members_edit_their_own_drafts_and_admins_edit_any() {
    let w = World::new().await;
    let task = w.task(json!({"title": "Pricing"})).await;
    let task_key = task["key"].as_str().unwrap();
    // Tom (a member) creates; Maya (an admin) creates.
    let r = w
        .send(&w.tom, "POST", LIST, LIST, &[], Some(body(task_key)))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = w
        .send(&w.maya, "POST", LIST, LIST, &[], Some(body(task_key)))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let rename = json!({"title": "Renamed"});
    let (s, b) = w
        .call(
            &w.tom,
            "PATCH",
            ONE,
            "/api/v1/ab/AB-1",
            Some(rename.clone()),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .call(
            &w.tom,
            "PATCH",
            ONE,
            "/api/v1/ab/AB-2",
            Some(rename.clone()),
        )
        .await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            ONE,
            "/api/v1/ab/AB-1",
            Some(json!({"title": "Admin edit"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
}

fn catalog_spec(slug: &str, unit: &str) -> Value {
    json!({
        "slug": slug, "name": format!("Fictional {slug}"), "source": "product",
        "namespace": "toucan", "type": "unique", "unit": unit,
        "event": "workspace_created",
        "experiment": {"window": {"from": "exposure", "length": "14d"}},
    })
}

#[tokio::test]
async fn a_real_catalog_metric_is_pinned_copied_and_checked_against_the_unit() {
    let w = World::new().await;
    let m = &w.maya;
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let task_key = task["key"].as_str().unwrap().to_owned();
    let catalog = "/api/v1/analytics/catalog/metrics";
    for (slug, unit) in [
        ("visitors_who_sign_up", "visitor"),
        ("accounts_created", "account"),
    ] {
        let (s, b) = w
            .call(
                m,
                "POST",
                catalog,
                catalog,
                Some(json!({"spec": catalog_spec(slug, unit)})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
    let attach = |key: &str, version: u32| {
        let mut b = body(&task_key);
        b["metrics"] = json!([{"key": key, "version": version, "role": "primary"}]);
        b
    };
    // MET-1 is per visitor, like the web experiment: pinned, with its name, unit and type.
    let r = w
        .send(m, "POST", LIST, LIST, &[], Some(attach("MET-1", 1)))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let metric = &r.body["metrics"][0];
    assert_eq!(metric["key"], "MET-1");
    assert_eq!(metric["version"], 1);
    assert_eq!(metric["name"], "Fictional visitors_who_sign_up");
    assert_eq!(metric["unit"], "visitor");
    assert_eq!(metric["metric_type"], "unique");
    // MET-2 counts accounts: refused on a visitor experiment (ABT-FR-16).
    let (s, b) = w
        .call(m, "POST", LIST, LIST, Some(attach("MET-2", 1)))
        .await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/metrics/0/key");
    // An unknown version and an unknown metric are field errors too.
    for (key, version) in [("MET-1", 9), ("MET-77", 1)] {
        let (s, b) = w
            .call(m, "POST", LIST, LIST, Some(attach(key, version)))
            .await;
        assert_eq!(s, 422, "{b}");
        assert_eq!(b["errors"][0]["pointer"], "/metrics/0/key");
    }
}

#[tokio::test]
async fn guardrail_margin_capping_and_auto_stop_round_trip_over_http() {
    let w = World::new().await;
    let m = &w.maya;
    let task = w.task(json!({"title": "Test the pricing page"})).await;
    let task_key = task["key"].as_str().unwrap().to_owned();
    let catalog = "/api/v1/analytics/catalog/metrics";
    let (s, b) = w
        .call(
            m,
            "POST",
            catalog,
            catalog,
            Some(json!({"spec": catalog_spec("visitors_who_sign_up", "visitor")})),
        )
        .await;
    assert_eq!(s, 201, "{b}");
    let mut req = body(&task_key);
    req["auto_stop_on_breach"] = json!(true);
    req["metrics"] = json!([{
        "key": "MET-1", "version": 1, "role": "guardrail",
        "ni_margin": 0.03, "capping": {"percentile": 95.0}
    }]);
    let r = w.send(m, "POST", LIST, LIST, &[], Some(req)).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["auto_stop_on_breach"], true);
    assert_eq!(r.body["metrics"][0]["ni_margin"], 0.03);
    assert_eq!(r.body["metrics"][0]["capping"], json!({"percentile": 95.0}));
    let key = r.body["key"].as_str().unwrap().to_owned();
    let one = format!("/api/v1/ab/{key}");
    let (s, b) = w.get(m, ONE, &one).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["auto_stop_on_breach"], true);
    assert_eq!(b["metrics"][0]["ni_margin"], 0.03);
    assert_eq!(b["metrics"][0]["capping"], json!({"percentile": 95.0}));
    // A margin on a non-guardrail is a field error; "none" is a capping value.
    let mut bad = body(&task_key);
    bad["metrics"] = json!([{"key": "MET-1", "version": 1, "role": "primary", "ni_margin": 0.03}]);
    let (s, b) = w.call(m, "POST", LIST, LIST, Some(bad)).await;
    assert_eq!(s, 422, "{b}");
    assert_eq!(b["errors"][0]["pointer"], "/metrics/0/ni_margin");
    let mut none = body(&task_key);
    none["metrics"] = json!([{"key": "MET-1", "version": 1, "role": "primary", "capping": "none"}]);
    let (s, b) = w.call(m, "POST", LIST, LIST, Some(none)).await;
    assert_eq!(s, 201, "{b}");
    assert_eq!(b["metrics"][0]["capping"], "none");
}
