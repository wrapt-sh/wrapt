//! The admin template editor (CM7a group D, plan 2.6, decisions D6 and D8): create, patch with
//! `If-Match`, delete, who may, the limits, and what an edit does and does not reach.

use serde_json::{Value, json};
use sqlx::Row;

use crate::support::http::{Api, Reply};
use crate::support::{Fx, create, member};
use wrapt_campaigns_api::Campaign;

const LIST: &str = "/api/v1/campaigns/templates";
const ITEM: &str = "/api/v1/campaigns/templates/{id}";

fn item(id: &str) -> String {
    format!("/api/v1/campaigns/templates/{id}")
}

fn input() -> Value {
    json!({
        "type": "webinar",
        "label": "Customer webinar",
        "channels": ["Email", "Partner newsletter"],
        "funnel_emphasis": "leads",
        "goal_suggestion": {"metric_key": "MET-1"},
        "milestone_tasks": ["Book the speaker", "Send the invite"],
        "sections": ["Overview", "Leads"]
    })
}

async fn all(api: &Api) -> Vec<Value> {
    let r = api.get("tok-ann", LIST, LIST).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body.as_array().unwrap().clone()
}

async fn built_in(api: &Api, kind: &str) -> Value {
    all(api)
        .await
        .into_iter()
        .find(|t| t["type"] == kind && t["built_in"] == true)
        .unwrap()
}

async fn campaign(fx: &Fx, v: Value) -> Campaign {
    fx.service
        .create(&fx.cx(member(1)), create(v))
        .await
        .unwrap()
}

async fn make(api: &Api, body: Value) -> Reply {
    api.send("tok-admin", "POST", LIST, LIST, &[], Some(body))
        .await
}

fn etag(version: i64) -> String {
    format!("\"{version}\"")
}

async fn patch(api: &Api, token: &str, id: &str, version: i64, body: Value) -> Reply {
    api.send(
        token,
        "PATCH",
        ITEM,
        &item(id),
        &[("if-match", &etag(version))],
        Some(body),
    )
    .await
}

async fn delete(api: &Api, token: &str, id: &str) -> Reply {
    api.send(token, "DELETE", ITEM, &item(id), &[], None).await
}

#[tokio::test]
async fn an_admin_creates_a_custom_template_everyone_can_read() {
    let api = Api::new().await;
    let r = make(&api, input()).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["built_in"], false);
    assert_eq!(r.body["version"], 1);
    assert_eq!(r.body["type"], "webinar");
    assert_eq!(r.body["funnel_emphasis"], "leads");
    assert_eq!(r.body["goal_suggestion"]["metric_key"], "MET-1");
    assert!(r.body["updated_at"].is_string());
    let id = r.body["id"].as_str().unwrap();
    // A member reads the list: eleven built-in rows, built-in first within a type, the custom one after.
    let list = all(&api).await;
    assert_eq!(list.len(), 12);
    assert_eq!(list.iter().filter(|t| t["built_in"] == true).count(), 11);
    let webinars: Vec<&Value> = list.iter().filter(|t| t["type"] == "webinar").collect();
    assert_eq!(webinars.len(), 2);
    assert_eq!(webinars[0]["built_in"], true);
    assert_eq!(webinars[1]["id"], id);
    assert!(
        list.iter()
            .all(|t| t["funnel_emphasis"].is_null() || t["id"] == id)
    );
}

#[tokio::test]
async fn members_agents_and_guests_cannot_write_templates() {
    let api = Api::new().await;
    let custom = make(&api, input()).await.body;
    let id = custom["id"].as_str().unwrap();
    for token in ["tok-ann", "tok-agent"] {
        let r = api
            .send(token, "POST", LIST, LIST, &[], Some(input()))
            .await;
        assert_eq!(r.status, 403, "create {token}: {}", r.body);
        let r = patch(&api, token, id, 1, json!({"label": "Renamed"})).await;
        assert_eq!(r.status, 403, "patch {token}: {}", r.body);
        let r = delete(&api, token, id).await;
        assert_eq!(r.status, 403, "delete {token}: {}", r.body);
    }
    // Nothing changed.
    let list = all(&api).await;
    let t = list.iter().find(|t| t["id"] == custom["id"]).unwrap();
    assert_eq!(
        (t["label"].as_str(), t["version"].as_i64()),
        (Some("Customer webinar"), Some(1))
    );
    // The list stays readable by a signed-in member and by an agent.
    let r = api.get("tok-agent", LIST, LIST).await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_patch_edits_with_if_match_and_advances_the_version() {
    let api = Api::new().await;
    let id = make(&api, input()).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = patch(
        &api,
        "tok-admin",
        &id,
        1,
        json!({"label": "Partner webinar", "channels": ["Email"], "funnel_emphasis": null}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["label"], "Partner webinar");
    assert_eq!(r.body["channels"], json!(["Email"]));
    assert!(r.body["funnel_emphasis"].is_null());
    assert_eq!(r.body["version"], 2);
    // Untouched fields stay.
    assert_eq!(
        r.body["milestone_tasks"],
        json!(["Book the speaker", "Send the invite"])
    );
    assert_eq!(r.header("etag"), "\"2\"");
    // The old version is stale.
    let stale = patch(&api, "tok-admin", &id, 1, json!({"label": "Again"})).await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    // The same type is accepted, another is refused.
    let r = patch(&api, "tok-admin", &id, 2, json!({"type": "webinar"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = patch(&api, "tok-admin", &id, 3, json!({"type": "event"})).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/type");
}

#[tokio::test]
async fn an_unknown_template_is_not_found() {
    let api = Api::new().await;
    let id = uuid::Uuid::now_v7().to_string();
    let r = patch(&api, "tok-admin", &id, 1, json!({"label": "X"})).await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = delete(&api, "tok-admin", &id).await;
    assert_eq!(r.status, 404, "{}", r.body);
}

#[tokio::test]
async fn delete_is_for_custom_templates_no_campaign_uses() {
    let api = Api::new().await;
    // A built-in cannot be deleted.
    let webinar = built_in(&api, "webinar").await;
    let r = delete(&api, "tok-admin", webinar["id"].as_str().unwrap()).await;
    assert_eq!(
        (r.status, r.module()),
        (409, "campaigns.template_built_in"),
        "{}",
        r.body
    );
    // A custom one in use cannot either.
    let used = make(&api, input()).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let c = campaign(&api.fx, json!({"name": "Uses it", "template_id": used})).await;
    let r = delete(&api, "tok-admin", &used).await;
    assert_eq!(
        (r.status, r.module()),
        (409, "campaigns.template_in_use"),
        "{}",
        r.body
    );
    // An unused one goes.
    let spare = make(&api, input()).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = delete(&api, "tok-admin", &spare).await;
    assert_eq!(r.status, 204, "{}", r.body);
    assert!(all(&api).await.iter().all(|t| t["id"] != json!(spare)));
    // The campaign kept its link and its fields.
    assert_eq!(c.template_id.map(|t| t.to_string()), Some(used));
}

#[tokio::test]
async fn the_limits_and_the_metric_are_checked() {
    let api = Api::new().await;
    let bad = |mutate: fn(&mut Value)| {
        let mut v = input();
        mutate(&mut v);
        v
    };
    let cases: [(Value, &str); 6] = [
        (bad(|v| v["label"] = json!("")), "/label"),
        (bad(|v| v["label"] = json!("x".repeat(101))), "/label"),
        (
            bad(|v| v["channels"] = json!((0..21).map(|n| format!("C{n}")).collect::<Vec<_>>())),
            "/channels",
        ),
        (
            bad(|v| {
                v["milestone_tasks"] = json!((0..31).map(|n| format!("T{n}")).collect::<Vec<_>>());
            }),
            "/milestone_tasks",
        ),
        (
            bad(|v| v["funnel_emphasis"] = json!("vibes")),
            "/funnel_emphasis",
        ),
        (
            bad(|v| v["milestone_tasks"] = json!([""])),
            "/milestone_tasks/0",
        ),
    ];
    for (body, pointer) in cases {
        let r = make(&api, body).await;
        assert_eq!(r.status, 422, "{pointer}: {}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], pointer, "{}", r.body);
    }
    // An unknown type is a malformed body.
    let r = make(&api, bad(|v| v["type"] = json!("podcast"))).await;
    assert_eq!(r.status, 400, "{}", r.body);
    // The edges are fine.
    let mut edge = input();
    edge["label"] = json!("x".repeat(100));
    edge["channels"] = json!((0..20).map(|n| format!("C{n}")).collect::<Vec<_>>());
    edge["milestone_tasks"] = json!((0..30).map(|n| format!("T{n}")).collect::<Vec<_>>());
    let r = make(&api, edge).await;
    assert_eq!(r.status, 201, "{}", r.body);
    // An unknown metric answers the module's code, on create and on patch.
    let mut unknown = input();
    unknown["goal_suggestion"] = json!({"metric_key": "MET-404"});
    let r = make(&api, unknown).await;
    assert_eq!(
        (r.status, r.module()),
        (422, "campaigns.unknown_metric"),
        "{}",
        r.body
    );
    let id = r.body.get("id").and_then(Value::as_str).map(str::to_owned);
    assert!(id.is_none());
    let good = make(&api, input()).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = patch(
        &api,
        "tok-admin",
        &good,
        1,
        json!({"goal_suggestion": {"metric_key": "MET-404"}}),
    )
    .await;
    assert_eq!(
        (r.status, r.module()),
        (422, "campaigns.unknown_metric"),
        "{}",
        r.body
    );
    // The goal suggestion can be cleared.
    let r = patch(
        &api,
        "tok-admin",
        &good,
        1,
        json!({"goal_suggestion": null}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["goal_suggestion"].is_null());
}

#[tokio::test]
async fn an_edited_built_in_seeds_the_next_campaign_and_leaves_old_ones_alone() {
    let api = Api::new().await;
    let fx: &Fx = &api.fx;
    let cx = fx.cx(member(1));
    let webinar = built_in(&api, "webinar").await;
    let id = webinar["id"].as_str().unwrap();
    let before = campaign(fx, json!({"name": "Before the edit", "template_id": id})).await;
    assert_eq!(before.channels, ["Email", "LinkedIn", "Landing page"]);
    let r = patch(
        &api,
        "tok-admin",
        id,
        1,
        json!({"channels": ["Webinar platform"], "milestone_tasks": ["Pick a date"]}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["built_in"], true);
    // A campaign made from the type, even with custom templates of the same type around, takes
    // the built-in template.
    make(&api, input()).await;
    let after = campaign(
        fx,
        json!({"name": "After the edit", "template_id": id, "seed_tasks": true}),
    )
    .await;
    assert_eq!(fx.tasks.created().len(), 1);
    assert_eq!(fx.tasks.created()[0]["title"], "Pick a date");
    assert_eq!(after.channels, ["Webinar platform"]);
    campaign(
        fx,
        json!({"name": "By type", "type": "webinar", "seed_tasks": true}),
    )
    .await;
    assert_eq!(fx.tasks.created().len(), 2);
    assert_eq!(fx.tasks.created()[1]["title"], "Pick a date");
    // The earlier campaign did not change.
    let again = fx.service.campaign(&cx, &before.key).await.unwrap();
    assert_eq!(again.channels, ["Email", "LinkedIn", "Landing page"]);
    assert_eq!(again.version, before.version);
    // The built-in stays unique per type and the edit bumped the version and who edited.
    let row = sqlx::query("SELECT version, updated_by FROM campaigns.template WHERE id = $1::uuid")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<i32, _>("version"), 2);
    assert!(row.get::<Option<uuid::Uuid>, _>("updated_by").is_some());
}
