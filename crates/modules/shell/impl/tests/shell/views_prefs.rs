//! Saved views and preferences over HTTP (plan D12, D13): who sees what, preconditions,
//! validation, and the exported `preferences_for`. Every JSON response is validated against the
//! router's OpenAPI document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::http::{Api, Reply};
use support::{Fx, user};

const VIEWS: &str = "/api/v1/views";
const VIEW: &str = "/api/v1/views/{id}";
const PREFS: &str = "/api/v1/me/preferences";

async fn setup() -> (Fx, Api) {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    (fx, api)
}

async fn create(api: &Api, token: &str, body: Value) -> Reply {
    api.call(token, "POST", VIEWS, VIEWS, Some(body)).await
}

async fn views(api: &Api, token: &str, query: &str) -> Reply {
    let uri = if query.is_empty() {
        VIEWS.to_owned()
    } else {
        format!("{VIEWS}?{query}")
    };
    api.call(token, "GET", VIEWS, &uri, None).await
}

async fn update(api: &Api, token: &str, id: &str, body: Value, headers: &[(&str, &str)]) -> Reply {
    api.call_with(
        token,
        "PATCH",
        VIEW,
        &format!("{VIEWS}/{id}"),
        Some(body),
        "application/merge-patch+json",
        headers,
    )
    .await
}

async fn remove(api: &Api, token: &str, id: &str) -> Reply {
    api.call(token, "DELETE", VIEW, &format!("{VIEWS}/{id}"), None)
        .await
}

fn view_body(name: &str) -> Value {
    json!({
        "collection": "tasks",
        "name": name,
        "query": {"text": "overdue", "sort": [{"field": "due", "dir": "asc"}]},
        "layout": {"columns": ["title", "due"]},
    })
}

fn names(r: &Reply) -> Vec<String> {
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_document_names_the_operations() {
    let (_fx, api) = setup().await;
    let ids = api.spec.operation_ids();
    for id in [
        "views_list",
        "views_create",
        "views_update",
        "views_delete",
        "preferences_get",
        "preferences_update",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id} in {ids:?}");
    }
}

#[tokio::test]
async fn a_view_is_created_listed_and_echoes_its_query_and_layout() {
    let (_fx, api) = setup().await;
    let r = create(&api, "u1-session", view_body("Overdue")).await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.headers["etag"], "\"1\"");
    assert_eq!(r.body["owner_id"], user(1).to_string());
    assert_eq!(r.body["shared"], false);
    assert_eq!(r.body["rank"], 0);
    assert_eq!(r.body["version"], 1);
    assert_eq!(r.body["query"]["text"], "overdue");
    assert_eq!(r.body["layout"]["columns"][1], "due");
    let l = views(&api, "u1-session", "collection=tasks").await;
    assert_eq!(l.status, 200);
    assert_eq!(names(&l), ["Overdue"]);
    assert!(l.body["next_cursor"].is_null());
    // a different collection is filtered out; no filter lists all
    assert!(names(&views(&api, "u1-session", "collection=notes").await).is_empty());
    assert_eq!(names(&views(&api, "u1-session", "").await), ["Overdue"]);
    // layout defaults to {}
    let mut bare = view_body("Bare");
    bare.as_object_mut().unwrap().remove("layout");
    let r = create(&api, "u1-session", bare).await;
    assert_eq!(r.body["layout"], json!({}));
}

#[tokio::test]
async fn views_order_by_rank_and_shared_views_reach_members_and_admins_but_not_guests() {
    let (_fx, api) = setup().await;
    let mut shared = view_body("Team view");
    shared["shared"] = json!(true);
    shared["rank"] = json!(2);
    assert_eq!(create(&api, "u1-session", shared).await.status, 201);
    let mut mine = view_body("My view");
    mine["rank"] = json!(1);
    assert_eq!(create(&api, "u2-session", mine).await.status, 201);
    assert_eq!(
        create(&api, "u9-session", view_body("Guest view"))
            .await
            .status,
        201
    );
    // user 2: her own (rank 1) then the shared one (rank 2); never the guest's private view
    assert_eq!(
        names(&views(&api, "u2-session", "collection=tasks").await),
        ["My view", "Team view"]
    );
    // the owner sees her shared view, not the other private ones
    assert_eq!(
        names(&views(&api, "u1-session", "collection=tasks").await),
        ["Team view"]
    );
    // an admin sees shared views too
    assert_eq!(
        names(&views(&api, "u8-admin", "collection=tasks").await),
        ["Team view"]
    );
    // the guest sees only her own
    assert_eq!(
        names(&views(&api, "u9-session", "collection=tasks").await),
        ["Guest view"]
    );
}

#[tokio::test]
async fn bad_views_are_422() {
    let (_fx, api) = setup().await;
    let bad = |f: &dyn Fn(&mut Value)| {
        let mut v = view_body("x");
        f(&mut v);
        v
    };
    let cases = [
        bad(&|v| v["collection"] = json!("Tasks")),
        bad(&|v| v["collection"] = json!("1tasks")),
        bad(&|v| v["collection"] = json!("a".repeat(65))),
        bad(&|v| v["name"] = json!("")),
        bad(&|v| v["name"] = json!("n".repeat(121))),
        bad(&|v| v["query"] = json!({"bogus": 1})),
        bad(&|v| v["query"] = json!({"limit": "many"})),
        bad(&|v| v["query"] = json!("text")),
        bad(&|v| v["layout"] = json!({"blob": "x".repeat(16_400)})),
        bad(&|v| v["layout"] = json!([1, 2])),
    ];
    for body in cases {
        let r = create(&api, "u1-session", body.clone()).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{body}: {:?}",
            r.body
        );
    }
    // a layout of exactly the limit is fine
    let ok = bad(&|v| v["layout"] = json!({"blob": "x".repeat(16_300)}));
    assert_eq!(create(&api, "u1-session", ok).await.status, 201);
    let unknown = bad(&|v| v["extra"] = json!(1));
    assert_eq!(create(&api, "u1-session", unknown).await.status, 400);
    let r = views(&api, "u1-session", "collection=BAD").await;
    assert_eq!((r.status, r.code()), (400, "invalid_query"));
}

#[tokio::test]
async fn only_the_owner_updates_with_if_match() {
    let (_fx, api) = setup().await;
    let mut shared = view_body("Shared");
    shared["shared"] = json!(true);
    let id = create(&api, "u1-session", shared).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let private = create(&api, "u1-session", view_body("Private")).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // a member who can see it may not change it; one who cannot see it gets 404
    let r = update(&api, "u2-session", &id, json!({"name": "mine"}), &[]).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    let r = update(&api, "u2-session", &private, json!({"name": "mine"}), &[]).await;
    assert_eq!(r.status, 404);
    let r = update(&api, "u9-session", &id, json!({"name": "mine"}), &[]).await;
    assert_eq!(r.status, 404, "guests never see shared views");
    // the owner patches with If-Match; the version moves and unsent fields stay
    let ok = update(
        &api,
        "u1-session",
        &id,
        json!({"name": "Renamed", "rank": 5}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(ok.status, 200, "{:?}", ok.body);
    assert_eq!(ok.headers["etag"], "\"2\"");
    assert_eq!(ok.body["name"], "Renamed");
    assert_eq!(ok.body["rank"], 5);
    assert_eq!(ok.body["shared"], true);
    assert_eq!(ok.body["query"]["text"], "overdue");
    let stale = update(
        &api,
        "u1-session",
        &id,
        json!({"name": "again"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    // unshare, change query and layout
    let ok = update(
        &api,
        "u1-session",
        &id,
        json!({"shared": false, "query": {"text": "later"}, "layout": {"a": 1}, "expected_version": 2}),
        &[],
    )
    .await;
    assert_eq!(ok.status, 200, "{:?}", ok.body);
    // the query and layout merge (RFC 7396): what the patch does not name stays
    assert_eq!(
        ok.body["query"],
        json!({"text": "later", "sort": [{"field": "due", "dir": "asc"}]})
    );
    assert_eq!(
        ok.body["layout"],
        json!({"columns": ["title", "due"], "a": 1})
    );
    assert_eq!(ok.body["shared"], false);
    // now user 2 cannot see it at all
    let r = update(&api, "u2-session", &id, json!({"name": "x"}), &[]).await;
    assert_eq!(r.status, 404);
    // validation applies to patches
    let r = update(&api, "u1-session", &id, json!({"query": {"bogus": 1}}), &[]).await;
    assert_eq!(r.status, 422);
    let r = update(&api, "u1-session", &id, json!({"name": ""}), &[]).await;
    assert_eq!(r.status, 422);
    let r = update(
        &api,
        "u1-session",
        &uuid::Uuid::now_v7().to_string(),
        json!({"name": "x"}),
        &[],
    )
    .await;
    assert_eq!(r.status, 404);
    let r = update(&api, "u1-session", "nope", json!({"name": "x"}), &[]).await;
    assert_eq!(r.status, 404);
}

#[tokio::test]
async fn delete_by_the_owner_or_an_admin() {
    let (_fx, api) = setup().await;
    let mut shared = view_body("Shared");
    shared["shared"] = json!(true);
    let sid = create(&api, "u1-session", shared).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pid = create(&api, "u1-session", view_body("Private")).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(remove(&api, "u2-session", &sid).await.status, 403);
    assert_eq!(remove(&api, "u2-session", &pid).await.status, 404);
    // an admin removes a shared view, but private ones are not hers to see
    assert_eq!(remove(&api, "u8-admin", &pid).await.status, 404);
    let r = remove(&api, "u8-admin", &sid).await;
    assert_eq!(r.status, 204, "{:?}", r.body);
    assert_eq!(remove(&api, "u1-session", &pid).await.status, 204);
    assert_eq!(remove(&api, "u1-session", &pid).await.status, 404);
    assert!(names(&views(&api, "u1-session", "").await).is_empty());
}

#[tokio::test]
async fn views_take_sessions_and_wrapt_tokens_but_never_agents() {
    let (_fx, api) = setup().await;
    // a token needs harness:read to read and harness:write to write
    assert_eq!(views(&api, "u1-hr", "").await.status, 200);
    assert_eq!(create(&api, "u1-hr", view_body("x")).await.status, 403);
    assert_eq!(create(&api, "u1-hw", view_body("x")).await.status, 201);
    assert_eq!(views(&api, "u1-hw", "").await.status, 200);
    assert_eq!(views(&api, "u1-tasks", "").await.status, 403);
    assert_eq!(create(&api, "u1-tasks", view_body("x")).await.status, 403);
    // an unscoped token of the user (a PAT without scopes) is the user
    assert_eq!(views(&api, "u1", "").await.status, 200);
    // agents never, whatever they hold
    assert_eq!(views(&api, "agent-v", "").await.status, 403);
    assert_eq!(create(&api, "agent-v", view_body("x")).await.status, 403);
    let id = create(&api, "u1-session", view_body("y")).await.body["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        update(
            &api,
            "agent-v",
            &id,
            json!({"name": "z"}),
            &[("if-match", "\"1\"")]
        )
        .await
        .status,
        403
    );
    assert_eq!(remove(&api, "agent-v", &id).await.status, 403);
}

// ------------------------------------------------------------------------ preferences

async fn get_prefs(api: &Api, token: &str) -> Reply {
    api.call(token, "GET", PREFS, PREFS, None).await
}

async fn patch_prefs(api: &Api, token: &str, body: Value, headers: &[(&str, &str)]) -> Reply {
    api.call_with(
        token,
        "PATCH",
        PREFS,
        PREFS,
        Some(body),
        "application/merge-patch+json",
        headers,
    )
    .await
}

#[tokio::test]
async fn preferences_default_when_no_row_exists() {
    let (fx, api) = setup().await;
    let r = get_prefs(&api, "u1-session").await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.headers["etag"], "\"1\"");
    assert_eq!(
        r.body,
        json!({
            "theme": "system",
            "single_key_shortcuts": true,
            "time_zone": null,
            "working_days": [1, 2, 3, 4, 5],
            "digest_time": "08:30",
            "quiet_hours": null,
            "recent_refs": [],
            "notifications": {},
            "version": 1,
        })
    );
    // reading makes no row
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.user_pref")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

#[tokio::test]
async fn a_merge_patch_changes_only_what_it_names() {
    let (fx, api) = setup().await;
    let r = patch_prefs(&api, "u1-session", json!({"theme": "dark"}), &[]).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["theme"], "dark");
    assert_eq!(r.body["single_key_shortcuts"], true);
    assert_eq!(r.body["version"], 2);
    assert_eq!(r.headers["etag"], "\"2\"");
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"single_key_shortcuts": false, "time_zone": "Europe/Berlin", "working_days": [6, 1, 3], "digest_time": "07:45"}),
        &[("if-match", "\"2\"")],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["theme"], "dark", "unsent fields stay");
    assert_eq!(r.body["single_key_shortcuts"], false);
    assert_eq!(r.body["time_zone"], "Europe/Berlin");
    assert_eq!(r.body["working_days"], json!([1, 3, 6]));
    assert_eq!(r.body["digest_time"], "07:45");
    assert_eq!(r.body["version"], 3);
    // null clears the nullable members
    let r = patch_prefs(&api, "u1-session", json!({"time_zone": null}), &[]).await;
    assert_eq!(r.body["time_zone"], Value::Null);
    // reading answers the same; another user is untouched
    let g = get_prefs(&api, "u1-session").await;
    assert_eq!(g.body["theme"], "dark");
    assert_eq!(g.body["version"], 4);
    assert_eq!(get_prefs(&api, "u2-session").await.body["theme"], "system");
    // the exported function the bootstrap calls agrees
    let p = wrapt_shell::preferences_for(&fx.deps.db, user(1))
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&p).unwrap(), g.body);
    let d = wrapt_shell::preferences_for(&fx.deps.db, user(2))
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(&d).unwrap()["theme"], "system");
    // an empty patch changes nothing
    let r = patch_prefs(&api, "u1-session", json!({}), &[]).await;
    assert_eq!(r.body["version"], 4);
    // the SPA's provisional shape is a subset: `{theme}` in, `theme` out
    let r = patch_prefs(&api, "u1-session", json!({"theme": "light"}), &[]).await;
    assert_eq!(r.body["theme"], "light");
}

#[tokio::test]
async fn preferences_honour_if_match() {
    let (_fx, api) = setup().await;
    assert_eq!(
        patch_prefs(
            &api,
            "u1-session",
            json!({"theme": "dark"}),
            &[("if-match", "\"1\"")]
        )
        .await
        .status,
        200
    );
    let stale = patch_prefs(
        &api,
        "u1-session",
        json!({"theme": "light"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    let ok = patch_prefs(
        &api,
        "u1-session",
        json!({"theme": "light"}),
        &[("if-match", "\"2\"")],
    )
    .await;
    assert_eq!(ok.status, 200);
}

#[tokio::test]
async fn bad_preferences_are_422() {
    let (_fx, api) = setup().await;
    let bad = [
        json!({"theme": "neon"}),
        json!({"time_zone": "Mars/Olympus"}),
        json!({"working_days": []}),
        json!({"working_days": [0]}),
        json!({"working_days": [8]}),
        json!({"working_days": [1, 1]}),
        json!({"digest_time": "25:00"}),
        json!({"digest_time": "9:5"}),
        json!({"digest_time": "08:30:00"}),
        json!({"quiet_hours": {"start": "22:00"}}),
        json!({"quiet_hours": {"start": "22:00", "end": "late"}}),
        json!({"recent_refs": ["t-205"]}),
        json!({"recent_refs": ["not a ref"]}),
        json!({"recent_refs": (1..=51).map(|i| format!("T-{i}")).collect::<Vec<_>>()}),
        json!({"notifications": {"mention": {"in_app": false}}}),
        json!({"notifications": {"mention": {"carrier_pigeon": true}}}),
        json!({"notifications": {"gossip": {"push": true}}}),
        json!({"notifications": {"nope.nothing": {"push": true}}}),
    ];
    for body in bad {
        let r = patch_prefs(&api, "u1-session", body.clone(), &[]).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{body}: {:?}",
            r.body
        );
    }
    let r = patch_prefs(&api, "u1-session", json!({"colour": "red"}), &[]).await;
    assert_eq!(r.status, 400);
    // nothing above was applied
    assert_eq!(get_prefs(&api, "u1-session").await.body["version"], 1);
}

#[tokio::test]
async fn recent_refs_keep_up_to_fifty_canonical_references_in_order() {
    let (_fx, api) = setup().await;
    let refs: Vec<String> = (1..=50).map(|i| format!("T-{i}")).collect();
    let r = patch_prefs(&api, "u1-session", json!({"recent_refs": refs}), &[]).await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["recent_refs"].as_array().unwrap().len(), 50);
    assert_eq!(r.body["recent_refs"][0], "T-1");
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"recent_refs": ["tx:A-1", "T-9"]}),
        &[],
    )
    .await;
    assert_eq!(r.body["recent_refs"], json!(["tx:A-1", "T-9"]));
}

#[tokio::test]
async fn quiet_hours_set_and_clear() {
    let (_fx, api) = setup().await;
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"quiet_hours": {"start": "22:00", "end": "07:00"}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(
        r.body["quiet_hours"],
        json!({"start": "22:00", "end": "07:00"})
    );
    let r = patch_prefs(&api, "u1-session", json!({"quiet_hours": null}), &[]).await;
    assert_eq!(r.body["quiet_hours"], Value::Null);
}

#[tokio::test]
async fn notification_choices_merge_and_in_app_stays_on() {
    let (fx, api) = setup().await;
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"notifications": {"mention": {"email_immediate": false}, "comments.reply": {"push": true}}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(
        r.body["notifications"],
        json!({"mention": {"email_immediate": false}, "comments.reply": {"push": true}})
    );
    // a second patch merges into the first; null removes a choice
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"notifications": {"mention": {"email_digest": true, "email_immediate": null}}}),
        &[],
    )
    .await;
    assert_eq!(
        r.body["notifications"],
        json!({"mention": {"email_digest": true}, "comments.reply": {"push": true}})
    );
    // the choices decide the channels a type reaches
    let channels = wrapt_shell::effective_channels(&fx.deps, user(1), "comments.mention")
        .await
        .unwrap();
    assert_eq!(
        channels,
        [
            wrapt_shell_api::Channel::InApp,
            wrapt_shell_api::Channel::EmailImmediate,
            wrapt_shell_api::Channel::EmailDigest,
        ]
    );
    // and in_app on is accepted but never stored as an override
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"notifications": {"mention": {"in_app": true}}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.body["notifications"]["mention"].get("in_app").is_none());
}

#[tokio::test]
async fn preferences_take_sessions_and_wrapt_tokens_but_never_agents() {
    let (_fx, api) = setup().await;
    assert_eq!(get_prefs(&api, "u1-hr").await.status, 200);
    assert_eq!(
        patch_prefs(&api, "u1-hr", json!({"theme": "dark"}), &[])
            .await
            .status,
        403
    );
    assert_eq!(
        patch_prefs(&api, "u1-hw", json!({"theme": "dark"}), &[])
            .await
            .status,
        200
    );
    assert_eq!(get_prefs(&api, "u1-tasks").await.status, 403);
    assert_eq!(get_prefs(&api, "agent-v").await.status, 403);
    assert_eq!(
        patch_prefs(
            &api,
            "agent-v",
            json!({"theme": "dark"}),
            &[("if-match", "\"1\"")]
        )
        .await
        .status,
        403
    );
}

/// `{class or type id: {channel: on}}` as the document spells it: a map of maps of booleans, the
/// inner keys limited to the channel wire names (an open map with documented keys, since
/// OpenAPI cannot key a map by an enum).
fn assert_notifications_schema(schema: &Value, nullable_leaf: bool) {
    let outer = &schema["additionalProperties"];
    let object = |t: &Value| t == "object" || t == &json!(["object", "null"]);
    assert!(object(&schema["type"]), "{schema}");
    assert_eq!(outer["type"], "object", "{schema}");
    let leaf = &outer["additionalProperties"];
    let types = &leaf["type"];
    let ok = if nullable_leaf {
        // `null` removes a choice, so the patch's leaf is nullable
        types == &json!(["boolean", "null"])
    } else {
        types == "boolean"
    };
    assert!(ok, "inner values are booleans: {schema}");
    let text = schema.to_string();
    for channel in ["in_app", "email_immediate", "email_digest", "push", "slack"] {
        assert!(text.contains(channel), "{channel} is documented: {schema}");
    }
}

#[tokio::test]
async fn the_document_types_notifications_as_a_map_of_maps_of_booleans() {
    let (_fx, api) = setup().await;
    let prefs = api.spec.schema("Preferences");
    assert_notifications_schema(&prefs["properties"]["notifications"], false);
    let patch = api.spec.schema("PreferencesPatchBody");
    let n = &patch["properties"]["notifications"];
    let n = n["oneOf"]
        .as_array()
        .and_then(|v| v.iter().find(|s| s["type"] != "null"))
        .unwrap_or(n);
    assert_notifications_schema(n, true);
}

#[tokio::test]
async fn a_notifications_patch_round_trips_through_get() {
    let (_fx, api) = setup().await;
    let r = patch_prefs(
        &api,
        "u1-session",
        json!({"notifications": {"mention": {"email_immediate": false}}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    let g = get_prefs(&api, "u1-session").await;
    assert_eq!(
        g.body["notifications"],
        json!({"mention": {"email_immediate": false}})
    );
}

async fn view_json(api: &Api, id: &str) -> Value {
    let all = views(api, "u1-session", "").await;
    all.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == id)
        .unwrap()
        .clone()
}

async fn made(api: &Api, layout: Value) -> String {
    let mut body = view_body("Merge");
    body["layout"] = layout;
    let r = create(api, "u1-session", body).await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    r.body["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_view_patch_merges_the_query_member_by_member() {
    let (_fx, api) = setup().await;
    let id = made(&api, json!({})).await;
    let r = update(
        &api,
        "u1-session",
        &id,
        json!({"query": {"limit": 25}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["query"]["limit"], 25);
    assert_eq!(r.body["query"]["text"], "overdue", "{:?}", r.body);
    assert_eq!(r.body["query"]["sort"][0]["field"], "due");
    // null removes one member and keeps the others
    let r = update(
        &api,
        "u1-session",
        &id,
        json!({"query": {"sort": null}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["query"], json!({"text": "overdue", "limit": 25}));
}

#[tokio::test]
async fn a_view_patch_whose_merged_query_is_invalid_changes_nothing() {
    let (_fx, api) = setup().await;
    let id = made(&api, json!({})).await;
    let before = view_json(&api, &id).await;
    for bad in [
        json!({"bogus": 1}),
        json!({"limit": "many"}),
        json!({"sort": 3}),
    ] {
        let r = update(&api, "u1-session", &id, json!({"query": bad}), &[]).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{:?}",
            r.body
        );
    }
    assert_eq!(view_json(&api, &id).await, before);
}

#[tokio::test]
async fn a_view_patch_merges_the_layout_and_checks_the_merged_size() {
    let (_fx, api) = setup().await;
    let big = "a".repeat(10_000);
    let id = made(
        &api,
        json!({"columns": ["title"], "note": big, "nested": {"x": 1, "y": 2}}),
    )
    .await;
    let r = update(
        &api,
        "u1-session",
        &id,
        json!({"layout": {"density": "compact", "nested": {"x": null, "z": 3}}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{:?}", r.body);
    assert_eq!(r.body["layout"]["columns"], json!(["title"]));
    assert_eq!(r.body["layout"]["density"], "compact");
    assert_eq!(r.body["layout"]["nested"], json!({"y": 2, "z": 3}));
    let r = update(
        &api,
        "u1-session",
        &id,
        json!({"layout": {"columns": null}}),
        &[],
    )
    .await;
    assert!(r.body["layout"].get("columns").is_none(), "{:?}", r.body);
    // each fragment is small; together they exceed the limit
    let before = view_json(&api, &id).await;
    let r = update(
        &api,
        "u1-session",
        &id,
        json!({"layout": {"other": "b".repeat(10_000)}}),
        &[],
    )
    .await;
    assert_eq!(
        (r.status, r.code()),
        (422, "validation_failed"),
        "{:?}",
        r.body
    );
    assert_eq!(view_json(&api, &id).await, before);
}

#[tokio::test]
async fn view_delete_honours_if_match() {
    let (_fx, api) = setup().await;
    let id = made(&api, json!({})).await;
    let ok = update(&api, "u1-session", &id, json!({"rank": 3}), &[]).await;
    assert_eq!(ok.headers["etag"], "\"2\"");
    let headers = |tag: &'static str| [("if-match", tag)];
    let call = |tag: &'static str, id: String| {
        let api = &api;
        async move {
            api.call_with(
                "u1-session",
                "DELETE",
                VIEW,
                &format!("{VIEWS}/{id}"),
                None,
                "application/json",
                &headers(tag),
            )
            .await
        }
    };
    let stale = call("\"1\"", id.clone()).await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    assert_eq!(view_json(&api, &id).await["rank"], 3);
    assert_eq!(call("\"2\"", id.clone()).await.status, 204);
    // no header: a session deletes without a precondition
    let other = made(&api, json!({})).await;
    assert_eq!(remove(&api, "u1-session", &other).await.status, 204);
}
