//! The fields a service-tier plugin adds to people, organizations and accounts (ADR-0126 sections
//! 4 and 7) through the assembled app: its token sets them over REST in its own namespace, with
//! `directory:write`, and nowhere else; the record shows them; the plugin's purge takes them.
//! Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::GrantTarget;
use wrapt_plugins_api::PluginsService;

use crate::plugin_service_tier::{World, as_plugin, call, install, world_of};
use crate::support;

const ID: &str = "acme-sync";

/// The plugin with four fields and `permissions`; Maya reads the people of the CRM.
async fn world(permissions: Value) -> World {
    let w = world_of(|release| {
        let release = release
            .permissions(permissions)
            .requires("directory", ">=0.1, <1");
        let mut manifest = release.manifest();
        manifest["provides"]["directory"] = json!({"attributes": [
            {"key": "acme-sync.score", "entity": "person", "label": "Fit score", "type": "number",
             "options": {"integer": true, "min": 0, "max": 100}},
            {"key": "acme-sync.stage", "entity": "person", "label": "Stage", "type": "select",
             "options": {"choices": ["new", "won"]}},
            {"key": "acme-sync.size", "entity": "organization", "label": "Team size", "type": "number"},
            {"key": "acme-sync.tier", "entity": "account", "label": "Tier", "type": "text"},
        ]});
        release.raw_manifest(manifest)
    })
    .await;
    let cx = support::session_cx(&w.t, support::MAYA, Role::Admin, 60);
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(support::MAYA),
            DataClass::CrmPii,
            "fixture",
            None,
        )
        .await
        .unwrap();
    w
}

fn permissions() -> Value {
    json!({"scopes": ["directory:read", "directory:write"], "data_classes": ["crm.pii"]})
}

async fn token(w: &World) -> String {
    install(w).await["credentials"]["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Creates a record in the CRM as Maya and returns its key.
async fn create(w: &World, path: &str, body: Value) -> String {
    let key = uuid::Uuid::now_v7().simple().to_string();
    let (status, made) = call(&w.app, w.maya.request("POST", path, Some(&body), &key)).await;
    assert_eq!(status, 201, "{made}");
    made["key"].as_str().unwrap().to_owned()
}

async fn ada(w: &World) -> String {
    create(
        w,
        "/api/v1/people",
        json!({"full_name": "Ada Vale", "emails": [{"email": "ada@vale.example", "primary": true}]}),
    )
    .await
}

async fn set(w: &World, token: &str, reference: &str, fields: Value) -> (u16, Value) {
    call(
        &w.app,
        as_plugin(
            token,
            "PATCH",
            &format!("/api/v1/directory/{reference}/attributes"),
            Some(&json!({"attributes": fields})),
        ),
    )
    .await
}

/// The record as Maya sees it.
async fn peek(w: &World, reference: &str) -> Value {
    let path = format!("/api/v1/directory/{reference}");
    let (status, body) = call(&w.app, w.maya.request("GET", &path, None, "peek")).await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn stored(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM directory.attribute")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_plugin_token_sets_fields_in_its_own_namespace_only() {
    let w = world(permissions()).await;
    let token = token(&w).await;
    let person = ada(&w).await;

    let (status, out) = set(
        &w,
        &token,
        &person,
        json!({"acme-sync.score": 80, "acme-sync.stage": "new"}),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    let shown = &out["attributes"];
    assert_eq!(shown[0]["key"], "acme-sync.score", "{out}");
    assert_eq!(shown[0]["label"], "Fit score");
    assert_eq!(shown[0]["type"], "number");
    assert_eq!(shown[0]["value"], 80);
    assert_eq!(shown[1]["value"], "new");

    // Another plugin's field, one it did not declare, one for another type of record and a wrong
    // type: 422 that names the field and stores nothing.
    let before = stored(&w).await;
    for (key, value, code) in [
        ("crm.score", json!(5), "not_declared"),
        ("acme-sync.other", json!(5), "not_declared"),
        ("acme-sync.size", json!(5), "not_declared"),
        ("acme-sync.score", json!("high"), "invalid_type"),
        ("acme-sync.score", json!(101), "out_of_range"),
    ] {
        let (status, out) = set(&w, &token, &person, json!({key: value})).await;
        assert_eq!(status, 422, "{key}: {out}");
        assert_eq!(out["errors"][0]["pointer"], format!("/attributes/{key}"));
        assert_eq!(out["errors"][0]["code"], code, "{key}: {out}");
    }
    assert_eq!(stored(&w).await, before);

    // One field changes, the other is removed.
    let (status, out) = set(
        &w,
        &token,
        &person,
        json!({"acme-sync.score": 81, "acme-sync.stage": null}),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["attributes"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["attributes"][0]["value"], 81);

    // The record shows it, with who says so. The plugin reads it back the same way.
    let seen = peek(&w, &person).await;
    assert_eq!(seen["attributes"][0]["value"], 81, "{seen}");
    assert_eq!(seen["attributes"][0]["source"]["plugin"], ID);
    assert_eq!(seen["name"], "Ada Vale", "the name shows as before");
    let path = format!("/api/v1/directory/{person}");
    let (status, own) = call(&w.app, as_plugin(&token, "GET", &path, None)).await;
    assert_eq!((status, &own["attributes"]), (200, &seen["attributes"]));

    // An unknown or malformed record is not found.
    for unknown in ["P-999", "D-1", "nowhere", "eu:ws_9"] {
        let (status, _) = set(&w, &token, unknown, json!({"acme-sync.score": 1})).await;
        assert_eq!(status, 404, "{unknown}");
    }
    // A person never sets a plugin's field, whatever their role.
    let (status, out) = call(
        &w.app,
        w.maya.request(
            "PATCH",
            &format!("/api/v1/directory/{person}/attributes"),
            Some(&json!({"attributes": {"acme-sync.score": 1}})),
            "by-hand",
        ),
    )
    .await;
    assert_eq!(status, 403, "{out}");

    // The plugin's purge takes its fields and leaves the record.
    let admin = support::session_cx(&w.t, support::MAYA, Role::Admin, 0);
    let plugins = &w.t.app.platform.plugins;
    plugins.remove(&admin, ID).await.unwrap();
    assert_eq!(stored(&w).await, 1, "a removed plugin keeps its data");
    plugins.purge(&admin, ID, ID).await.unwrap();
    assert_eq!(stored(&w).await, 0);
    let seen = peek(&w, &person).await;
    assert_eq!(seen["attributes"], json!([]));
    assert!(!seen["known_to"].to_string().contains(ID), "{seen}");
}

#[tokio::test]
async fn organizations_and_their_accounts_take_fields_too() {
    let w = world(permissions()).await;
    let token = token(&w).await;
    let company = create(
        &w,
        "/api/v1/companies",
        json!({"name": "Vale Ltd", "domains": ["vale.example"]}),
    )
    .await;
    let link = json!({"account_ref": "eu:ws_1"});
    let path = format!("/api/v1/companies/{company}/accounts");
    let (status, linked) = call(&w.app, w.maya.request("POST", &path, Some(&link), "link")).await;
    assert!(status < 300, "{linked}");

    let (status, out) = set(&w, &token, &company, json!({"acme-sync.size": 12})).await;
    assert_eq!(status, 200, "{out}");
    let (status, out) = set(&w, &token, "eu:ws_1", json!({"acme-sync.tier": "gold"})).await;
    assert_eq!(status, 200, "{out}");
    let seen = peek(&w, &company).await;
    assert_eq!(seen["attributes"][0]["value"], 12, "{seen}");
    assert_eq!(seen["accounts"][0]["value"], "eu:ws_1");
    assert_eq!(seen["accounts"][0]["attributes"][0]["value"], "gold");
}

/// The scope to write is the Directory's own: a plugin that may read, or that may write the CRM,
/// sets nothing. A record the plugin cannot open is not found.
#[tokio::test]
async fn setting_a_field_needs_directory_write_and_the_record() {
    for (scopes, restricted, want) in [
        (json!(["directory:read"]), false, 403),
        (json!(["crm:read", "crm:write"]), false, 403),
        (json!(["directory:write"]), true, 404),
    ] {
        let w = world(json!({"scopes": scopes, "data_classes": ["crm.pii"]})).await;
        let token = token(&w).await;
        let person = ada(&w).await;
        if restricted {
            sqlx::query("UPDATE directory.person SET visibility = 'restricted'")
                .execute(w.t.test.admin())
                .await
                .unwrap();
        }
        let (status, out) = set(&w, &token, &person, json!({"acme-sync.score": 5})).await;
        assert_eq!(status, want, "{scopes}: {out}");
        assert_eq!(stored(&w).await, 0);
    }
}

/// A merged-away or trashed record takes no field: the answer says which it is, so the plugin
/// asks for the survivor.
#[tokio::test]
async fn a_record_that_is_gone_takes_no_field() {
    let w = world(permissions()).await;
    let token = token(&w).await;
    let person = ada(&w).await;
    for reason in ["merged", "trashed"] {
        sqlx::query("UPDATE directory.person SET status = $1")
            .bind(reason)
            .execute(w.t.test.admin())
            .await
            .unwrap();
        let (status, out) = set(&w, &token, &person, json!({"acme-sync.score": 5})).await;
        assert_eq!(status, 409, "{out}");
        assert_eq!(out["reason"], reason, "{out}");
    }
    assert_eq!(stored(&w).await, 0);
}

/// Polls until `ready` or until a statement of this database waits for a lock of `locktype`.
async fn until_waiting(w: &World, locktype: &str, ready: impl Fn() -> bool) {
    for _ in 0..400 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = $1 AND NOT l.granted AND a.datname = current_database()",
        )
        .bind(locktype)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if waiting > 0 || ready() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("nothing waits for a {locktype} lock");
}

/// A request that found its plugin enabled and is not done yet holds the removal back, so the
/// purge that follows takes what the request wrote: nothing of the plugin comes back after it.
#[tokio::test]
async fn a_purge_leaves_nothing_of_a_request_that_was_under_way() {
    let w = world(permissions()).await;
    let token = token(&w).await;
    let person = ada(&w).await;
    let admin = support::session_cx(&w.t, support::MAYA, Role::Admin, 0);
    let plugins = &w.t.app.platform.plugins;

    // The request stops at the person's row, after it checked its plugin.
    let mut row = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM directory.person FOR UPDATE")
        .execute(&mut *row)
        .await
        .unwrap();
    let purged = std::sync::atomic::AtomicBool::new(false);
    let done = || purged.load(std::sync::atomic::Ordering::SeqCst);
    let request = set(&w, &token, &person, json!({"acme-sync.score": 5}));
    let removal = async {
        until_waiting(&w, "transactionid", || false).await;
        plugins.remove(&admin, ID).await.unwrap();
        plugins.purge(&admin, ID, ID).await.unwrap();
        purged.store(true, std::sync::atomic::Ordering::SeqCst);
    };
    let release = async {
        until_waiting(&w, "transactionid", || false).await;
        until_waiting(&w, "advisory", done).await;
        row.commit().await.unwrap();
    };
    let ((status, out), (), ()) = tokio::join!(request, removal, release);
    assert!(matches!(status, 200 | 403 | 422), "{status}: {out}");
    assert_eq!(stored(&w).await, 0, "the purge took the field: {status}");
    let sources: Vec<String> = sqlx::query_scalar("SELECT unnest(sources) FROM directory.person")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(sources, ["crm"]);
}

/// The other order: a removal that is under way is waited for, and then refuses the request.
#[tokio::test]
async fn a_request_that_waits_for_the_removal_of_its_plugin_writes_nothing() {
    let w = world(permissions()).await;
    let token = token(&w).await;
    let person = ada(&w).await;
    let mut removal = w.t.test.admin().begin().await.unwrap();
    for sql in [
        "SELECT pg_advisory_xact_lock(hashtext('plugins.install'))",
        "UPDATE plugins.plugin SET state = 'maintenance' WHERE id = 'acme-sync'",
    ] {
        sqlx::query(sql).execute(&mut *removal).await.unwrap();
    }
    let answered = std::sync::atomic::AtomicBool::new(false);
    let request = async {
        let out = set(&w, &token, &person, json!({"acme-sync.score": 5})).await;
        answered.store(true, std::sync::atomic::Ordering::SeqCst);
        out
    };
    let commit = async {
        until_waiting(&w, "advisory", || {
            answered.load(std::sync::atomic::Ordering::SeqCst)
        })
        .await;
        removal.commit().await.unwrap();
    };
    let ((status, out), ()) = tokio::join!(request, commit);
    assert_eq!(status, 403, "{out}");
    assert_eq!(stored(&w).await, 0);
}
