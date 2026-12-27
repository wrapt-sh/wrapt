//! The ad-spend import's REST surface (CM6a T5, plan D12 and D13): every `/campaigns/import/...`
//! route with its status codes and problem codes, the admin-only switch, edit rights on every
//! campaign a mapping touches, the project filter, agents refused, no secret in any answer, the
//! `409 campaigns.spend_imported` guard on imported entries, and the three import events with
//! their activity wording. Every JSON answer is also checked against the generated OpenAPI
//! document. Fictional data only.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns_api::CampaignsError;
use wrapt_integrations_api::ads::FailureKind;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::import::{
    ACCT, CONN, account, account_in, complete, discover, object_id, read, relabel, row, run_of,
    send_days, system,
};
use crate::support::http::{Api, Reply};
use crate::support::{Fx, admin_all, member};

const ACCOUNTS: &str = "/api/v1/campaigns/import/accounts";
const ACCOUNT: &str = "/api/v1/campaigns/import/accounts/{id}";
const RESYNC: &str = "/api/v1/campaigns/import/accounts/{id}:resync";
const OBJECTS: &str = "/api/v1/campaigns/import/objects";
const OBJECT: &str = "/api/v1/campaigns/import/objects/{id}";
const RUNS: &str = "/api/v1/campaigns/import/runs";
const UNATTRIBUTED: &str = "/api/v1/campaigns/import/unattributed";

const ANN: &str = "tok-ann";
const BOB: &str = "tok-bob";
const ADMIN: &str = "tok-admin";
const AGENT: &str = "tok-agent";

fn set_clock(fx: &Fx, at: &str) {
    fx.clock.set(at.parse().unwrap());
}

/// A live campaign owned by member 1 mapped to object `c1` by its slug, an unmapped object `c2`
/// and an active account, after one authoritative run.
struct World {
    api: Api,
    key: String,
    account: Uuid,
}

async fn world() -> World {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1200, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
            row("c2", "2026-11-01", 500, &["unknown"]),
        ],
    )
    .await;
    World {
        api,
        key: c.key,
        account: acct,
    }
}

fn acct_uri(id: Uuid) -> String {
    format!("/api/v1/campaigns/import/accounts/{id}")
}

fn obj_uri(id: Uuid) -> String {
    format!("/api/v1/campaigns/import/objects/{id}")
}

async fn patch(api: &Api, token: &str, template: &str, uri: &str, body: Value) -> Reply {
    api.send(token, "PATCH", template, uri, &[], Some(body))
        .await
}

fn no_secret(r: &Reply) {
    let text = r.body.to_string().to_lowercase();
    for banned in [
        "secret",
        "access_token",
        "refresh_token",
        "connection_ref",
        "bearer",
        &CONN.to_string(),
    ] {
        assert!(!text.contains(banned), "`{banned}` leaked: {text}");
    }
}

// ---- reads --------------------------------------------------------------------------------------

#[tokio::test]
async fn the_accounts_list_names_status_and_currency_and_never_a_secret() {
    let w = world().await;
    let r = w.api.get(ANN, ACCOUNTS, ACCOUNTS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let a = &items[0];
    assert_eq!(a["id"], json!(w.account));
    assert_eq!(a["platform"], "meta");
    assert_eq!(a["platform_account_id"], ACCT);
    assert_eq!(a["currency"], "USD");
    assert_eq!(a["status"], "active");
    no_secret(&r);
}

#[tokio::test]
async fn the_object_queue_lists_unmapped_objects_with_thirty_day_spend_and_first_and_last_seen() {
    let w = world().await;
    let r = w
        .api
        .get(ANN, OBJECTS, "/api/v1/campaigns/import/objects")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "the default is the queue: {}", r.body);
    let o = &items[0];
    assert_eq!(o["platform_object_id"], "c2");
    assert_eq!(o["state"], "unmapped");
    assert_eq!(o["campaign"], Value::Null);
    assert_eq!(
        o["spend_30d"],
        json!({"amount_minor": 500, "currency": "USD"})
    );
    assert!(o["first_seen_at"].is_string() && o["last_seen_at"].is_string());
    assert_eq!(r.body["truncated"], false);
    no_secret(&r);

    let mapped = w
        .api
        .get(
            ANN,
            OBJECTS,
            "/api/v1/campaigns/import/objects?state=mapped",
        )
        .await;
    assert_eq!(mapped.status, 200, "{}", mapped.body);
    let items = mapped.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["campaign"], json!(w.key));
    assert_eq!(items[0]["how"], "utm");
    assert_eq!(
        items[0]["spend_30d"],
        json!({"amount_minor": 2000, "currency": "USD"})
    );

    let all = w
        .api
        .get(ANN, OBJECTS, "/api/v1/campaigns/import/objects?state=all")
        .await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 2);
    let bad = w
        .api
        .get(ANN, OBJECTS, "/api/v1/campaigns/import/objects?state=nope")
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
}

#[tokio::test]
async fn the_runs_list_filters_by_account_and_the_unattributed_view_groups_by_platform_and_month() {
    let w = world().await;
    let other = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_2002",
        "USD",
        "UTC",
        "active",
    )
    .await;
    let r = w
        .api
        .get(
            ANN,
            RUNS,
            &format!("/api/v1/campaigns/import/runs?account={}", w.account),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let items = r.body["items"].as_array().unwrap();
    // The daily run, and the remap the rule's new mapping asked for (newest first).
    let kinds: Vec<_> = items
        .iter()
        .map(|r| (r["kind"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    assert_eq!(kinds, [("remap", "requested"), ("daily", "completed")]);
    let daily = &items[1];
    assert_eq!(daily["window_from"], "2026-11-01");
    assert_eq!(daily["days_read"], 3);
    assert!(daily.get("error_code").is_some());
    no_secret(&r);
    let none = w
        .api
        .get(
            ANN,
            RUNS,
            &format!("/api/v1/campaigns/import/runs?account={other}"),
        )
        .await;
    assert_eq!(none.body["items"].as_array().unwrap().len(), 0);
    let all = w.api.get(ANN, RUNS, "/api/v1/campaigns/import/runs").await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 2);
    assert_eq!(all.body["truncated"], false);
    let bad = w
        .api
        .get(ANN, RUNS, "/api/v1/campaigns/import/runs?account=nope")
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);

    // Only the unmapped object's spend is unattributed; the mapped one is not.
    let u = w
        .api
        .get(ANN, UNATTRIBUTED, "/api/v1/campaigns/import/unattributed")
        .await;
    assert_eq!(u.status, 200, "{}", u.body);
    assert_eq!(
        u.body["items"],
        json!([{"platform": "meta", "month": "2026-11",
                "amount": {"amount_minor": 500, "currency": "USD"}, "objects": 1}])
    );
}

// ---- the admin switch ---------------------------------------------------------------------------

#[tokio::test]
async fn only_an_administrator_switches_an_account_and_the_answer_is_the_account() {
    let w = world().await;
    let off = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_3003",
        "USD",
        "UTC",
        "off",
    )
    .await;
    let uri = acct_uri(off);
    let refused = patch(&w.api, ANN, ACCOUNT, &uri, json!({"status": "on"})).await;
    assert_eq!(refused.status, 403, "{}", refused.body);
    assert_eq!(refused.module(), "campaigns.not_admin");

    let on = patch(
        &w.api,
        ADMIN,
        ACCOUNT,
        &uri,
        json!({"status": "on", "backfill_from": "2026-10-01"}),
    )
    .await;
    assert_eq!(on.status, 200, "{}", on.body);
    assert_eq!(on.body["status"], "active");
    assert_eq!(on.body["backfill_from"], "2026-10-01");
    no_secret(&on);
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.import_run WHERE ad_account_id = $1 AND kind = 'backfill'",
    )
    .bind(off)
    .fetch_one(w.api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(runs, 1, "switching on requests the backfill");

    let down = patch(&w.api, ADMIN, ACCOUNT, &uri, json!({"status": "off"})).await;
    assert_eq!(down.status, 200, "{}", down.body);
    assert_eq!(down.body["status"], "off");
}

#[tokio::test]
async fn a_switch_in_the_wrong_currency_answers_blocked_and_bad_bodies_are_validation_errors() {
    let w = world().await;
    let eur = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_4004",
        "EUR",
        "UTC",
        "off",
    )
    .await;
    let r = patch(
        &w.api,
        ADMIN,
        ACCOUNT,
        &acct_uri(eur),
        json!({"status": "on"}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["status"], "blocked_currency");

    for body in [
        json!({}),
        json!({"status": "maybe"}),
        json!({"backfill_from": "2026-10-01"}),
        json!({"status": "on", "backfill_from": "2099-01-01"}),
        json!({"status": "on", "unknown": 1}),
    ] {
        let bad = patch(&w.api, ADMIN, ACCOUNT, &acct_uri(w.account), body.clone()).await;
        assert!(
            bad.status == 400 || bad.status == 422,
            "{body}: {} {}",
            bad.status,
            bad.body
        );
    }
    let missing = patch(
        &w.api,
        ADMIN,
        ACCOUNT,
        &acct_uri(Uuid::now_v7()),
        json!({"status": "on"}),
    )
    .await;
    assert_eq!(missing.status, 404, "{}", missing.body);
}

#[tokio::test]
async fn a_resync_request_is_for_an_administrator_or_the_owner_of_a_mapped_campaign() {
    let w = world().await;
    let uri = format!("{}:resync", acct_uri(w.account));
    let body = json!({"from": "2026-10-20", "to": "2026-11-05"});
    // Member 2 owns nothing mapped to this account.
    let stranger = w
        .api
        .send(BOB, "POST", RESYNC, &uri, &[], Some(body.clone()))
        .await;
    assert_eq!(stranger.status, 403, "{}", stranger.body);

    let key = Uuid::now_v7().to_string();
    let h = [("idempotency-key", key.as_str())];
    let first = w
        .api
        .call(ANN, "POST", RESYNC, &uri, &h, Some(body.clone()))
        .await;
    assert_eq!(first.status, 202, "{}", first.body);
    assert_eq!(first.body["kind"], "resync");
    assert_eq!(first.body["status"], "requested");
    assert_eq!(first.body["window_from"], "2026-10-20");
    assert_eq!(first.body["window_to"], "2026-11-05");
    no_secret(&first);
    // The same key does not run again: the platform answers that the original completed (an
    // answer without an entity to authorize is never replayed); a new key meets the open run.
    let replay = w
        .api
        .call(ANN, "POST", RESYNC, &uri, &h, Some(body.clone()))
        .await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    assert_eq!(replay.body["completed_status"], 202);
    assert_eq!(replay.module(), "");
    let again = w
        .api
        .send(ADMIN, "POST", RESYNC, &uri, &[], Some(body.clone()))
        .await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.module(), "campaigns.import_run_open");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.import_run WHERE kind = 'resync' AND status = 'requested'",
    )
    .fetch_one(w.api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 1);

    // An empty body takes the default window.
    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(w.api.fx.test.admin())
        .await
        .unwrap();
    let default = w
        .api
        .send(ADMIN, "POST", RESYNC, &uri, &[], Some(json!({})))
        .await;
    assert_eq!(default.status, 202, "{}", default.body);
    assert_eq!(default.body["window_to"], "2026-11-09", "yesterday");

    sqlx::query("UPDATE campaigns.import_run SET status = 'completed'")
        .execute(w.api.fx.test.admin())
        .await
        .unwrap();
    let inverted = w
        .api
        .send(
            ADMIN,
            "POST",
            RESYNC,
            &uri,
            &[],
            Some(json!({"from": "2026-11-05", "to": "2026-11-01"})),
        )
        .await;
    assert_eq!(inverted.status, 422, "{}", inverted.body);
}

#[tokio::test]
async fn a_resync_of_an_account_that_is_not_active_is_refused() {
    let w = world().await;
    let off = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_5005",
        "USD",
        "UTC",
        "off",
    )
    .await;
    let r = w
        .api
        .send(
            ADMIN,
            "POST",
            RESYNC,
            &format!("{}:resync", acct_uri(off)),
            &[],
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.module(), "campaigns.import_account_inactive");
}

// ---- mapping ------------------------------------------------------------------------------------

#[tokio::test]
async fn mapping_clearing_ignoring_and_unignoring_an_object() {
    let w = world().await;
    let c2 = object_id(&w.api.fx, "c2").await;
    let uri = obj_uri(c2);
    let other = w.api.fx.live(&member(1), "Other launch").await;

    let mapped = patch(&w.api, ANN, OBJECT, &uri, json!({"campaign": other.key})).await;
    assert_eq!(mapped.status, 200, "{}", mapped.body);
    assert_eq!(mapped.body["state"], "mapped");
    assert_eq!(mapped.body["campaign"], json!(other.key));
    assert_eq!(mapped.body["how"], "manual");
    let entries: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.spend_entry WHERE source = 'import' AND amount_minor = 500",
    )
    .fetch_one(w.api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(entries, 1, "the stored day became spend");

    let cleared = patch(&w.api, ANN, OBJECT, &uri, json!({"campaign": null})).await;
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert_eq!(cleared.body["state"], "unmapped");
    assert_eq!(cleared.body["campaign"], Value::Null);

    let no_reason = patch(&w.api, ANN, OBJECT, &uri, json!({"ignored": true})).await;
    assert_eq!(no_reason.status, 422, "{}", no_reason.body);
    let ignored = patch(
        &w.api,
        ANN,
        OBJECT,
        &uri,
        json!({"ignored": true, "ignore_reason": "Test account of the agency"}),
    )
    .await;
    assert_eq!(ignored.status, 200, "{}", ignored.body);
    assert_eq!(ignored.body["state"], "ignored");
    assert_eq!(ignored.body["ignore_reason"], "Test account of the agency");
    let queue = w
        .api
        .get(ANN, OBJECTS, "/api/v1/campaigns/import/objects")
        .await;
    assert_eq!(
        queue.body["items"].as_array().unwrap().len(),
        0,
        "ignored leaves the queue"
    );
    let listed = w
        .api
        .get(
            ANN,
            OBJECTS,
            "/api/v1/campaigns/import/objects?state=ignored",
        )
        .await;
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);

    let back = patch(&w.api, ANN, OBJECT, &uri, json!({"ignored": false})).await;
    assert_eq!(back.status, 200, "{}", back.body);
    assert_eq!(back.body["state"], "unmapped");
    assert_eq!(back.body["ignore_reason"], Value::Null);

    for body in [
        json!({}),
        json!({"campaign": other.key, "ignored": true, "ignore_reason": "x"}),
        json!({"campaign": "nonsense"}),
    ] {
        let bad = patch(&w.api, ANN, OBJECT, &uri, body.clone()).await;
        assert!(
            bad.status == 422 || bad.status == 404,
            "{body}: {} {}",
            bad.status,
            bad.body
        );
    }
}

#[tokio::test]
async fn a_remap_needs_edit_rights_on_both_campaigns_and_refuses_a_closed_one() {
    let w = world().await;
    let c1 = object_id(&w.api.fx, "c1").await;
    let uri = obj_uri(c1);
    // `c1` is mapped to member 1's campaign; member 2 owns a second campaign.
    let bobs = w.api.fx.live(&member(2), "Bob launch").await;
    // Member 2 may edit the target but not the campaign the object leaves.
    let leaving = patch(&w.api, BOB, OBJECT, &uri, json!({"campaign": bobs.key})).await;
    assert_eq!(leaving.status, 403, "{}", leaving.body);
    // Member 1 may edit the campaign the object leaves but not member 2's target.
    let arriving = patch(&w.api, ANN, OBJECT, &uri, json!({"campaign": bobs.key})).await;
    assert_eq!(arriving.status, 403, "{}", arriving.body);
    // Nothing moved.
    let still: String =
        sqlx::query_scalar("SELECT mapping_state FROM campaigns.platform_object WHERE id = $1")
            .bind(c1)
            .fetch_one(w.api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(still, "mapped");
    // An administrator edits both.
    let admin = patch(&w.api, ADMIN, OBJECT, &uri, json!({"campaign": bobs.key})).await;
    assert_eq!(admin.status, 200, "{}", admin.body);
    assert_eq!(admin.body["campaign"], json!(bobs.key));

    // A closed target is frozen.
    let c2 = object_id(&w.api.fx, "c2").await;
    w.api.fx.force_status(&bobs.key, "closed").await;
    let closed = patch(
        &w.api,
        ADMIN,
        OBJECT,
        &obj_uri(c2),
        json!({"campaign": bobs.key}),
    )
    .await;
    assert_eq!(closed.status, 409, "{}", closed.body);
    assert_eq!(closed.module(), "campaigns.closed");
}

#[tokio::test]
async fn the_project_filter_hides_another_projects_accounts_and_refuses_a_cross_project_mapping() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let (halcyon, meridian) = api.fx.two_projects().await;
    let both = admin_all(9);
    let in_meridian = api
        .fx
        .service
        .create(
            &api.fx.cx(both.clone()),
            crate::support::create(json!({"name": "Elsewhere", "project": "meridian"})),
        )
        .await
        .unwrap();
    api.fx.force_status(&in_meridian.key, "live").await;
    let acct = account_in(&api.fx, halcyon, ACCT, "USD", "UTC", "active").await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    crate::import::send_days(
        &api.fx,
        Some(halcyon),
        run,
        ACCT,
        &[row("h1", "2026-11-01", 300, &["nothing"])],
    )
    .await;
    crate::import::complete(
        &api.fx,
        Some(halcyon),
        run,
        ACCT,
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    let object = object_id(&api.fx, "h1").await;

    // A member of Halcyon sees it; a member of Meridian sees nothing and gets 404 on the id.
    let own = api.get("tok-halcyon", ACCOUNTS, ACCOUNTS).await;
    assert_eq!(own.status, 200, "{}", own.body);
    assert_eq!(own.body["items"].as_array().unwrap().len(), 1);
    let foreign = api.get("tok-meridian", ACCOUNTS, ACCOUNTS).await;
    assert_eq!(foreign.status, 200, "{}", foreign.body);
    assert_eq!(foreign.body["items"].as_array().unwrap().len(), 0);
    let objects = api
        .get(
            "tok-meridian",
            OBJECTS,
            "/api/v1/campaigns/import/objects?state=all",
        )
        .await;
    assert_eq!(objects.body["items"].as_array().unwrap().len(), 0);
    let hidden = patch(
        &api,
        "tok-meridian",
        OBJECT,
        &obj_uri(object),
        json!({"ignored": true, "ignore_reason": "Not ours"}),
    )
    .await;
    assert_eq!(hidden.status, 404, "{}", hidden.body);
    let hidden_account = patch(
        &api,
        "tok-admin-all",
        ACCOUNT,
        &acct_uri(Uuid::now_v7()),
        json!({"status": "off"}),
    )
    .await;
    assert_eq!(hidden_account.status, 404);

    // An administrator of every project still cannot map across projects.
    let cross = patch(
        &api,
        "tok-admin-all",
        OBJECT,
        &obj_uri(object),
        json!({"campaign": in_meridian.key}),
    )
    .await;
    assert_eq!(cross.status, 404, "{}", cross.body);
    let _ = meridian;
}

// ---- agents, gate, secrets ------------------------------------------------------------------------

#[tokio::test]
async fn agents_are_refused_on_every_import_route() {
    let w = world().await;
    let c2 = object_id(&w.api.fx, "c2").await;
    for (method, template, uri, body) in [
        ("GET", ACCOUNTS, ACCOUNTS.to_owned(), None),
        ("GET", OBJECTS, OBJECTS.to_owned(), None),
        ("GET", RUNS, RUNS.to_owned(), None),
        ("GET", UNATTRIBUTED, UNATTRIBUTED.to_owned(), None),
        (
            "PATCH",
            ACCOUNT,
            acct_uri(w.account),
            Some(json!({"status": "off"})),
        ),
        (
            "POST",
            RESYNC,
            format!("{}:resync", acct_uri(w.account)),
            Some(json!({})),
        ),
        (
            "PATCH",
            OBJECT,
            obj_uri(c2),
            Some(json!({"campaign": null})),
        ),
    ] {
        let r = w.api.send(AGENT, method, template, &uri, &[], body).await;
        assert_eq!(r.status, 403, "{method} {template}: {}", r.body);
        assert_eq!(
            r.module(),
            "campaigns.agent_unsupported",
            "{method} {template}"
        );
    }
}

#[tokio::test]
async fn the_module_gate_answers_503_when_campaigns_is_off() {
    let w = world().await;
    w.api.fx.gate(false).await;
    for uri in [ACCOUNTS, OBJECTS, RUNS, UNATTRIBUTED] {
        let r = w.api.get(ANN, uri, uri).await;
        assert_eq!(r.status, 503, "{uri}: {}", r.body);
    }
}

#[tokio::test]
async fn a_retried_patch_with_the_same_idempotency_key_does_not_run_twice() {
    let w = world().await;
    let off = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_6006",
        "USD",
        "UTC",
        "off",
    )
    .await;
    let key = Uuid::now_v7().to_string();
    let h = [("idempotency-key", key.as_str())];
    let uri = acct_uri(off);
    let first = w
        .api
        .call(
            ADMIN,
            "PATCH",
            ACCOUNT,
            &uri,
            &h,
            Some(json!({"status": "on"})),
        )
        .await;
    assert_eq!(first.status, 200, "{}", first.body);
    let second = w
        .api
        .call(
            ADMIN,
            "PATCH",
            ACCOUNT,
            &uri,
            &h,
            Some(json!({"status": "on"})),
        )
        .await;
    assert_eq!(second.status, 409, "{}", second.body);
    assert_eq!(second.body["completed_status"], 200);
    assert_eq!(
        w.api
            .fx
            .events("campaigns.import.account_status_changed")
            .await
            .len(),
        1,
        "the retry did not run again"
    );
    let reused = w
        .api
        .call(
            ADMIN,
            "PATCH",
            ACCOUNT,
            &uri,
            &h,
            Some(json!({"status": "off"})),
        )
        .await;
    assert_eq!(reused.status, 422, "{}", reused.body);
}

// ---- the spend guard ----------------------------------------------------------------------------

async fn import_entry(fx: &Fx, key: &str) -> Uuid {
    sqlx::query_scalar(
        "SELECT e.id FROM campaigns.spend_entry e JOIN campaigns.campaign c ON c.id = e.campaign_id \
         WHERE c.number = $1 AND e.source = 'import' ORDER BY e.spent_on LIMIT 1",
    )
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_imported_entry_refuses_edit_and_delete_through_the_ordinary_spend_routes() {
    let w = world().await;
    let id = import_entry(&w.api.fx, &w.key).await;
    let uri = format!("/api/v1/campaigns/{}/spend/{id}", w.key);
    let template = "/api/v1/campaigns/{key}/spend/{id}";
    let edit = w
        .api
        .send(
            ANN,
            "PATCH",
            template,
            &uri,
            &[("if-match", "\"1\"")],
            Some(json!({"note": "fixing it"})),
        )
        .await;
    assert_eq!(edit.status, 409, "{}", edit.body);
    assert_eq!(edit.module(), "campaigns.spend_imported");
    let del = w.api.send(ANN, "DELETE", template, &uri, &[], None).await;
    assert_eq!(del.status, 409, "{}", del.body);
    assert_eq!(del.module(), "campaigns.spend_imported");
    // An administrator is refused as well, and the entry is untouched.
    let admin_del = w.api.send(ADMIN, "DELETE", template, &uri, &[], None).await;
    assert_eq!(admin_del.status, 409, "{}", admin_del.body);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.spend_entry WHERE id = $1")
        .bind(id)
        .fetch_one(w.api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn the_service_refuses_edit_and_delete_of_imported_entries_and_leaves_hand_entries_alone() {
    let w = world().await;
    let fx = &w.api.fx;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let id = import_entry(fx, &w.key).await;
    let edit = fx
        .service
        .edit_spend(
            &cx,
            &w.key,
            id,
            crate::support::cmd(json!({"note": "x"})),
            None,
        )
        .await;
    assert!(
        matches!(edit, Err(CampaignsError::SpendImported)),
        "{edit:?}"
    );
    let del = fx.service.delete_spend(&cx, &w.key, id).await;
    assert!(matches!(del, Err(CampaignsError::SpendImported)), "{del:?}");
    // The code is a conflict with the stable module code.
    assert_eq!(
        CampaignsError::SpendImported.module_code(),
        Some("campaigns.spend_imported")
    );
    // A hand entry of the same campaign is still editable and deletable.
    let hand = fx
        .service
        .add_spend(
            &cx,
            &w.key,
            crate::support::cmd(
                json!({"date": "2026-11-03", "amount": {"amount_minor": 99, "currency": "USD"}}),
            ),
        )
        .await
        .unwrap();
    fx.service
        .edit_spend(
            &cx,
            &w.key,
            hand.id,
            crate::support::cmd(json!({"note": "ok"})),
            None,
        )
        .await
        .unwrap();
    fx.service.delete_spend(&cx, &w.key, hand.id).await.unwrap();
}

// ---- events -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_promoted_run_publishes_run_completed_with_counts_and_no_names() {
    let w = world().await;
    let events = w.api.fx.events("campaigns.import.run_completed").await;
    assert_eq!(events.len(), 1);
    let (subject, payload): (String, Value) = {
        use sqlx::Row;
        (events[0].get("subject_ref"), events[0].get("payload"))
    };
    assert!(subject.starts_with("campaigns:import_run:"), "{subject}");
    assert_eq!(payload["platform"], "meta");
    assert_eq!(payload["kind"], "daily");
    assert_eq!(payload["days_read"], 3);
    assert_eq!(payload["window_from"], "2026-11-01");
    let text = payload.to_string();
    assert!(!text.contains("Acme") && !text.contains("spring"), "{text}");
}

#[tokio::test]
async fn switching_an_account_publishes_account_status_changed_once_per_change() {
    let w = world().await;
    let off = account_in(
        &w.api.fx,
        DEFAULT_PROJECT_ID,
        "act_7007",
        "USD",
        "UTC",
        "off",
    )
    .await;
    let uri = acct_uri(off);
    patch(&w.api, ADMIN, ACCOUNT, &uri, json!({"status": "on"})).await;
    patch(&w.api, ADMIN, ACCOUNT, &uri, json!({"status": "on"})).await;
    patch(&w.api, ADMIN, ACCOUNT, &uri, json!({"status": "off"})).await;
    let events = w
        .api
        .fx
        .events("campaigns.import.account_status_changed")
        .await;
    use sqlx::Row;
    let payloads: Vec<Value> = events.iter().map(|e| e.get("payload")).collect();
    assert_eq!(payloads.len(), 2, "{payloads:?}");
    assert_eq!(payloads[0]["from"], "off");
    assert_eq!(payloads[0]["to"], "active");
    assert_eq!(payloads[1]["from"], "active");
    assert_eq!(payloads[1]["to"], "off");
    assert_eq!(payloads[0]["platform"], "meta");
    let subject: String = events[0].get("subject_ref");
    assert!(subject.starts_with("campaigns:ad_account:"), "{subject}");
}

#[tokio::test]
async fn a_mapping_change_publishes_object_mapped_on_the_campaign_and_the_rule_mapping_too() {
    let w = world().await;
    // The utm rule mapped `c1` during the run.
    use sqlx::Row;
    let by_rule = w.api.fx.events("campaigns.import.object_mapped").await;
    assert_eq!(by_rule.len(), 1, "the rule mapped c1");
    let p: Value = by_rule[0].get("payload");
    assert_eq!(p["action"], "mapped");
    assert_eq!(p["how"], "utm");
    assert_eq!(p["to"], json!(w.key));
    assert_eq!(by_rule[0].get::<String, _>("subject_ref"), w.key);

    let c2 = object_id(&w.api.fx, "c2").await;
    let r = patch(
        &w.api,
        ANN,
        OBJECT,
        &obj_uri(c2),
        json!({"campaign": w.key}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let now = w.api.fx.events("campaigns.import.object_mapped").await;
    assert_eq!(now.len(), 2);
    let p: Value = now[1].get("payload");
    assert_eq!(
        (p["action"].as_str(), p["how"].as_str()),
        (Some("mapped"), Some("manual"))
    );
    let un = patch(&w.api, ANN, OBJECT, &obj_uri(c2), json!({"campaign": null})).await;
    assert_eq!(un.status, 200);
    let after = w.api.fx.events("campaigns.import.object_mapped").await;
    let p: Value = after[2].get("payload");
    assert_eq!(p["action"], "unmapped");
    assert_eq!(p["from"], json!(w.key));
    // Clearing an object that has no mapping changes nothing and says nothing.
    patch(&w.api, ANN, OBJECT, &obj_uri(c2), json!({"campaign": null})).await;
    assert_eq!(
        w.api
            .fx
            .events("campaigns.import.object_mapped")
            .await
            .len(),
        3
    );
}

#[tokio::test]
async fn imported_spend_is_described_as_imported_from_the_platform() {
    let w = world().await;
    use sqlx::Row;
    let recorded = w.api.fx.events("campaigns.spend.recorded").await;
    assert_eq!(recorded.len(), 2);
    let p: Value = recorded[0].get("payload");
    assert_eq!(p["imported_from"], "meta");
    // A hand entry carries no source.
    let hand = w
        .api
        .fx
        .service
        .add_spend(
            &w.api.fx.cx(member(1)),
            &w.key,
            crate::support::cmd(
                json!({"date": "2026-11-03", "amount": {"amount_minor": 99, "currency": "USD"}}),
            ),
        )
        .await
        .unwrap();
    let all = w.api.fx.events("campaigns.spend.recorded").await;
    let p: Value = all[2].get("payload");
    assert!(p.get("imported_from").is_none(), "{p}");
    let _ = hand;
}

#[tokio::test]
async fn the_import_events_are_registered_and_accept_their_payloads() {
    use wrapt_campaigns_api::{
        ImportAccountStatusChangedV1, ImportObjectMappedV1, ImportRunCompletedV1,
    };
    use wrapt_db::Tx;
    use wrapt_events::{AclSnapshot, EventDraft, Subject};
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut tx = Tx::begin(fx.test.db(), wrapt_campaigns::SCHEMA, &cx)
        .await
        .unwrap();
    let subject = || Subject {
        reference: "MC-1".parse().unwrap(),
        id: Uuid::now_v7(),
        version: wrapt_core::Version::try_from(1).ok(),
    };
    let run = ImportRunCompletedV1 {
        run_id: Uuid::now_v7(),
        account_id: Uuid::now_v7(),
        platform: "meta".into(),
        kind: "daily".into(),
        window_from: "2026-11-01".parse().unwrap(),
        window_to: "2026-11-02".parse().unwrap(),
        days_read: 2,
        days_changed: 1,
        entries_written: 1,
    };
    let status = ImportAccountStatusChangedV1 {
        account_id: Uuid::now_v7(),
        platform: "meta".into(),
        from: "off".into(),
        to: "active".into(),
    };
    let mapped = ImportObjectMappedV1 {
        object_id: Uuid::now_v7(),
        platform: "meta".into(),
        object_kind: "campaign".into(),
        action: "mapped".into(),
        how: Some("manual".into()),
        from: None,
        to: Some("MC-1".into()),
    };
    for (kind, draft) in [
        (
            "campaigns.import.run_completed",
            EventDraft::new(
                "campaigns.import.run_completed",
                subject(),
                &run,
                AclSnapshot::org(),
            ),
        ),
        (
            "campaigns.import.account_status_changed",
            EventDraft::new(
                "campaigns.import.account_status_changed",
                subject(),
                &status,
                AclSnapshot::org(),
            ),
        ),
        (
            "campaigns.import.object_mapped",
            EventDraft::new(
                "campaigns.import.object_mapped",
                subject(),
                &mapped,
                AclSnapshot::org(),
            ),
        ),
    ] {
        fx.events
            .emit(&mut tx, draft.unwrap())
            .await
            .unwrap_or_else(|e| panic!("{kind}: {e}"));
    }
    tx.rollback().await.unwrap();
}

// ---- the off switch survives asynchronous results (CM6a fix M5) ----------------------------------

async fn account_status(w: &World, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM campaigns.ad_account WHERE id = $1")
        .bind(id)
        .fetch_one(w.api.fx.test.admin())
        .await
        .unwrap()
}

async fn run_row(w: &World, run: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, error_code FROM campaigns.import_run WHERE id = $1")
        .bind(run)
        .fetch_one(w.api.fx.test.admin())
        .await
        .unwrap()
}

async fn stage_rows(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM campaigns.ad_stage_day")
        .fetch_one(w.api.fx.test.admin())
        .await
        .unwrap()
}

/// An account that was switched off meanwhile (the state alone, as a racing writer leaves it) with
/// an open run.
async fn off_with_open_run(w: &World) -> Uuid {
    let run = run_of(&w.api.fx, w.account, "resync", "2026-11-01", "2026-11-02").await;
    sqlx::query("UPDATE campaigns.ad_account SET status = 'off' WHERE id = $1")
        .bind(w.account)
        .execute(w.api.fx.test.admin())
        .await
        .unwrap();
    run
}

#[tokio::test]
async fn switching_an_account_off_cancels_its_open_runs_and_drops_their_staged_rows() {
    let w = world().await;
    let run = run_of(&w.api.fx, w.account, "resync", "2026-11-01", "2026-11-02").await;
    send_days(
        &w.api.fx,
        None,
        run,
        ACCT,
        &[row("c1", "2026-11-01", 9, &["spring-launch"])],
    )
    .await;
    assert_eq!(stage_rows(&w).await, 1);
    let down = patch(
        &w.api,
        ADMIN,
        ACCOUNT,
        &acct_uri(w.account),
        json!({"status": "off"}),
    )
    .await;
    assert_eq!(down.status, 200, "{}", down.body);
    assert_eq!(
        run_row(&w, run).await,
        ("failed".to_owned(), Some("switched_off".to_owned()))
    );
    assert_eq!(stage_rows(&w).await, 0);
    // The completion that was already on its way finds a finished run and changes nothing.
    complete(
        &w.api.fx,
        None,
        run,
        ACCT,
        "2026-11-01",
        "2026-11-02",
        "ok",
        true,
        true,
    )
    .await;
    assert_eq!(account_status(&w, w.account).await, "off");
}

#[tokio::test]
async fn a_late_failure_report_does_not_move_an_off_account_to_another_status() {
    let w = world().await;
    let run = off_with_open_run(&w).await;
    let directory = wrapt_campaigns::ad_import_directory(w.api.fx.deps.clone());
    directory
        .report_failure(
            &system(&w.api.fx),
            run,
            FailureKind::TokenInvalid,
            "code 190",
        )
        .await
        .unwrap();
    assert_eq!(account_status(&w, w.account).await, "off");
    assert_eq!(run_row(&w, run).await.0, "failed");
    let run = run_of(&w.api.fx, w.account, "daily", "2026-11-01", "2026-11-02").await;
    directory
        .report_failure(&system(&w.api.fx), run, FailureKind::SchemaError, "odd")
        .await
        .unwrap();
    assert_eq!(account_status(&w, w.account).await, "off");
}

#[tokio::test]
async fn a_late_unavailable_or_needs_setup_completion_does_not_move_an_off_account() {
    let w = world().await;
    for outcome in ["account_unavailable", "needs_setup"] {
        let run = off_with_open_run(&w).await;
        complete(
            &w.api.fx,
            None,
            run,
            ACCT,
            "2026-11-01",
            "2026-11-02",
            outcome,
            false,
            false,
        )
        .await;
        assert_eq!(account_status(&w, w.account).await, "off", "{outcome}");
        assert_eq!(run_row(&w, run).await.0, "failed", "{outcome}");
        sqlx::query("UPDATE campaigns.import_run SET status = 'failed' WHERE ad_account_id = $1")
            .bind(w.account)
            .execute(w.api.fx.test.admin())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn discovery_never_turns_an_off_account_on_or_into_another_status() {
    let w = world().await;
    sqlx::query("UPDATE campaigns.ad_account SET status = 'off' WHERE id = $1")
        .bind(w.account)
        .execute(w.api.fx.test.admin())
        .await
        .unwrap();
    for status in ["active", "disabled"] {
        discover(
            &w.api.fx,
            None,
            json!([{"platform_account_id": ACCT, "name": "Acme Ads", "currency": "USD",
                "timezone": "UTC", "status": status}]),
            None,
        )
        .await;
        assert_eq!(account_status(&w, w.account).await, "off", "{status}");
    }
}

// ---- CM6d: the campaign's import summary, the suggestions and the connector list -------------------

fn summary_uri(key: &str) -> String {
    format!("/api/v1/campaigns/{key}/import")
}

const SUMMARY: &str = "/api/v1/campaigns/{key}/import";
const CONNECTORS: &str = "/api/v1/campaigns/import/connectors";

async fn summary(api: &Api, token: &str, key: &str) -> Reply {
    api.get(token, SUMMARY, &summary_uri(key)).await
}

fn source<'a>(r: &'a Reply, platform: &str) -> &'a Value {
    r.body["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["platform"] == platform)
        .unwrap_or_else(|| panic!("no {platform} source: {}", r.body))
}

async fn set_impressions(fx: &Fx, object: &str, imp: i64, clicks: i64) {
    sqlx::query(
        "UPDATE campaigns.ad_spend_day SET impressions = $2, clicks = $3 \
         WHERE platform_object_id = $1 AND superseded_at IS NULL",
    )
    .bind(object_id(fx, object).await)
    .bind(imp)
    .bind(clicks)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_campaign_without_imports_answers_empty_lists() {
    let api = Api::new().await;
    let c = api.fx.live(&member(1), "Spring launch").await;
    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body, json!({"sources": [], "reach": [], "overlaps": []}));
}

#[tokio::test]
async fn two_platforms_sum_the_applied_entries_and_a_superseded_version_is_not_counted() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let meta = account(&api.fx).await;
    let google = account_in(
        &api.fx,
        DEFAULT_PROJECT_ID,
        "act_2002",
        "USD",
        "UTC",
        "active",
    )
    .await;
    let first = run_of(&api.fx, meta, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &api.fx,
        first,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1000, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
        ],
    )
    .await;
    // A restatement: version 2 of the first day; version 1 is superseded.
    let again = run_of(&api.fx, meta, "resync", "2026-11-01", "2026-11-02").await;
    read(
        &api.fx,
        again,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1300, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
        ],
    )
    .await;
    let run = run_of(&api.fx, google, "daily", "2026-11-01", "2026-11-01").await;
    send_days(
        &api.fx,
        None,
        run,
        "act_2002",
        &[row("g1", "2026-11-01", 500, &["spring-launch"])],
    )
    .await;
    complete(
        &api.fx,
        None,
        run,
        "act_2002",
        "2026-11-01",
        "2026-11-01",
        "ok",
        true,
        true,
    )
    .await;
    relabel(&api.fx, google, "google").await;
    set_impressions(&api.fx, "g1", 7000, 70).await;

    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let sources = r.body["sources"].as_array().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|s| s["platform"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["google", "meta"]
    );
    let meta = source(&r, "meta");
    assert_eq!(
        meta["spend"],
        json!({"amount_minor": 2100, "currency": "USD"})
    );
    assert_eq!(
        (meta["impressions"].as_i64(), meta["clicks"].as_i64()),
        (Some(2000), Some(20))
    );
    assert_eq!(meta["first_day"], "2026-11-01");
    assert_eq!(meta["objects"], 1);
    assert_eq!(meta["status"], "active");
    assert_eq!(meta["stale_since"], Value::Null);
    let google = source(&r, "google");
    assert_eq!(
        google["spend"],
        json!({"amount_minor": 500, "currency": "USD"})
    );
    assert_eq!(
        (google["impressions"].as_i64(), google["clicks"].as_i64()),
        (Some(7000), Some(70))
    );
    // The sums equal the Spend total the page shows.
    let total: i64 = sources
        .iter()
        .map(|s| s["spend"]["amount_minor"].as_i64().unwrap())
        .sum();
    let spend = api
        .get(
            ANN,
            "/api/v1/campaigns/{key}/spend",
            &format!("/api/v1/campaigns/{}/spend", c.key),
        )
        .await;
    assert_eq!(spend.body["total"]["amount_minor"], total, "{}", spend.body);
    no_secret(&r);
}

#[tokio::test]
async fn a_split_mapping_takes_the_ad_set_out_of_the_parent_for_spend_impressions_and_clicks() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let spring = api.fx.live(&member(1), "Spring launch").await;
    let summer = api.fx.live(&member(1), "Summer sale").await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "camp",
                "campaign",
                None,
                "Camp",
                &["spring-launch"],
                "2026-11-01",
                1000,
            ),
            (
                "setA",
                "adset",
                Some("camp"),
                "A",
                &["summer-sale"],
                "2026-11-01",
                300,
            ),
            ("setB", "adset", Some("camp"), "B", &[], "2026-11-01", 200),
        ],
    )
    .await;
    set_impressions(&api.fx, "camp", 10000, 100).await;
    set_impressions(&api.fx, "setA", 3000, 30).await;
    set_impressions(&api.fx, "setB", 2000, 20).await;

    let r = summary(&api, ANN, &spring.key).await;
    let meta = source(&r, "meta");
    assert_eq!(
        meta["spend"]["amount_minor"], 700,
        "1000 less the 300 mapped elsewhere"
    );
    assert_eq!(
        (meta["impressions"].as_i64(), meta["clicks"].as_i64()),
        (Some(7000), Some(70))
    );
    assert_eq!(meta["objects"], 1);
    let other = summary(&api, ANN, &summer.key).await;
    let meta = source(&other, "meta");
    assert_eq!(meta["spend"]["amount_minor"], 300);
    assert_eq!(
        (meta["impressions"].as_i64(), meta["clicks"].as_i64()),
        (Some(3000), Some(30))
    );
}

#[tokio::test]
async fn imported_through_is_the_earliest_account_coverage_and_a_failed_run_does_not_count() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let one = account(&api.fx).await;
    let two = account_in(
        &api.fx,
        DEFAULT_PROJECT_ID,
        "act_2002",
        "USD",
        "UTC",
        "active",
    )
    .await;
    let run = run_of(&api.fx, one, "daily", "2026-11-01", "2026-11-05").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-05",
        &[row("c1", "2026-11-01", 100, &["spring-launch"])],
    )
    .await;
    let run = run_of(&api.fx, two, "daily", "2026-11-01", "2026-11-03").await;
    send_days(
        &api.fx,
        None,
        run,
        "act_2002",
        &[row("d1", "2026-11-01", 50, &["spring-launch"])],
    )
    .await;
    complete(
        &api.fx,
        None,
        run,
        "act_2002",
        "2026-11-01",
        "2026-11-03",
        "ok",
        true,
        true,
    )
    .await;
    // A later run of the first account failed: it must not move the coverage.
    let failed = run_of(&api.fx, one, "resync", "2026-11-06", "2026-11-09").await;
    sqlx::query("UPDATE campaigns.import_run SET status = 'failed', error_code = 'token_invalid' WHERE id = $1")
        .bind(failed)
        .execute(api.fx.test.admin())
        .await
        .unwrap();

    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(source(&r, "meta")["imported_through"], "2026-11-03");
    assert_eq!(source(&r, "meta")["objects"], 2);

    // With the second account complete to the 7th, the first account's 5th is the earliest.
    let run = run_of(&api.fx, two, "resync", "2026-11-01", "2026-11-07").await;
    send_days(
        &api.fx,
        None,
        run,
        "act_2002",
        &[row("d1", "2026-11-01", 50, &["spring-launch"])],
    )
    .await;
    complete(
        &api.fx,
        None,
        run,
        "act_2002",
        "2026-11-01",
        "2026-11-07",
        "ok",
        true,
        true,
    )
    .await;
    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(source(&r, "meta")["imported_through"], "2026-11-05");
}

#[tokio::test]
async fn an_account_that_needs_reauth_marks_the_source_stale_since_its_last_success() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-02",
        &[row("c1", "2026-11-01", 100, &["spring-launch"])],
    )
    .await;
    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(source(&r, "meta")["stale_since"], Value::Null);
    assert_eq!(source(&r, "meta")["status"], "active");
    sqlx::query(
        "UPDATE campaigns.ad_account SET status = 'needs_reauth', last_success_at = '2026-11-04T10:00:00Z' WHERE id = $1",
    )
    .bind(acct)
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    let r = summary(&api, ANN, &c.key).await;
    assert_eq!(source(&r, "meta")["stale_since"], "2026-11-04");
    assert_eq!(source(&r, "meta")["status"], "needs_reauth");
    // The spend stays: stale data is never zero.
    assert_eq!(source(&r, "meta")["spend"]["amount_minor"], 100);
}

#[tokio::test]
async fn restated_days_of_a_closed_campaign_are_counted_as_pending_and_the_spend_is_untouched() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let acct = account(&api.fx).await;
    let both = |first: i64| {
        [
            row("c1", "2026-11-01", first, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
        ]
    };
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(&api.fx, run, "2026-11-01", "2026-11-02", &both(1000)).await;
    assert_eq!(
        source(&summary(&api, ANN, &c.key).await, "meta")["pending_restatements"],
        0
    );
    api.fx.force_status(&c.key, "closed").await;
    let run = run_of(&api.fx, acct, "resync", "2026-11-01", "2026-11-02").await;
    read(&api.fx, run, "2026-11-01", "2026-11-02", &both(1500)).await;
    let r = summary(&api, ANN, &c.key).await;
    let meta = source(&r, "meta");
    assert_eq!(meta["pending_restatements"], 1, "{}", r.body);
    assert_eq!(
        meta["spend"]["amount_minor"], 1800,
        "the entries stay as they were"
    );
}

async fn reach(fx: &Fx, object: &str, from: &str, to: &str, reach: i64, approx: bool) {
    sqlx::query(
        "INSERT INTO campaigns.ad_reach_window (id, platform_object_id, window_from, window_to, version, reach, approximate, created_at) \
         VALUES ($1,$2,$3::date,$4::date,1,$5,$6,$7)",
    )
    .bind(Uuid::now_v7())
    .bind(object_id(fx, object).await)
    .bind(from)
    .bind(to)
    .bind(reach)
    .bind(approx)
    .bind(fx.deps.clock.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn reach_is_one_row_per_object_never_summed_and_a_parent_with_an_ad_set_override_reports_none()
 {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let spring = api.fx.live(&member(1), "Spring launch").await;
    let summer = api.fx.live(&member(1), "Summer sale").await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "camp",
                "campaign",
                None,
                "Camp",
                &["spring-launch"],
                "2026-11-01",
                1000,
            ),
            (
                "setA",
                "adset",
                Some("camp"),
                "A",
                &["summer-sale"],
                "2026-11-01",
                300,
            ),
            (
                "solo",
                "campaign",
                None,
                "Solo",
                &["spring-launch"],
                "2026-11-01",
                100,
            ),
            (
                "solo2",
                "campaign",
                None,
                "Solo two",
                &["spring-launch"],
                "2026-11-01",
                100,
            ),
        ],
    )
    .await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-30", 9000, false).await;
    reach(&api.fx, "setA", "2026-11-01", "2026-11-30", 2500, true).await;
    reach(&api.fx, "solo", "2026-11-01", "2026-11-30", 4000, false).await;
    reach(&api.fx, "solo2", "2026-11-01", "2026-11-30", 4000, false).await;

    let r = summary(&api, ANN, &spring.key).await;
    let rows = r.body["reach"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        3,
        "one per mapped object, none summed: {}",
        r.body
    );
    let by = |name: &str| rows.iter().find(|x| x["object"] == name).unwrap();
    assert_eq!(by("Solo")["reach"], 4000);
    assert_eq!(by("Solo two")["reach"], 4000);
    assert_eq!(by("Solo")["available"], true);
    assert_eq!(by("Solo")["reason"], Value::Null);
    assert_eq!(by("Solo")["platform"], "meta");
    assert_eq!(by("Solo")["window_from"], "2026-11-01");
    let parent = by("Camp");
    assert_eq!(parent["available"], false);
    assert_eq!(parent["reason"], "ad_set_override");
    assert_eq!(parent["reach"], 0, "the whole-campaign reach is not shown");
    // The ad set's own reach stays, on its own campaign.
    let r = summary(&api, ANN, &summer.key).await;
    let rows = r.body["reach"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0]["object"].as_str(),
            rows[0]["reach"].as_i64(),
            rows[0]["approximate"].as_bool()
        ),
        (Some("A"), Some(2500), Some(true))
    );
    assert_eq!(rows[0]["available"], true);
}

/// Sets dates on a campaign (`start_date`, `end_date`) behind the service, as an edit would.
async fn set_dates(fx: &Fx, key: &str, assignments: &str) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE campaigns.campaign SET {assignments} WHERE number = $1"
    )))
    .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// One ad campaign `camp` mapped to a live campaign by its slug.
async fn reach_world(api: &Api, name: &str) -> String {
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), name).await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[(
            "camp",
            "campaign",
            None,
            "Camp",
            &["spring-launch"],
            "2026-11-01",
            1000,
        )],
    )
    .await;
    c.key
}

#[tokio::test]
async fn reach_after_consecutive_daily_runs_is_the_latest_window_only() {
    let api = Api::new().await;
    let key = reach_world(&api, "Spring launch").await;
    // The importer supersedes only an identical range, so each daily run adds a longer window.
    reach(&api.fx, "camp", "2026-11-01", "2026-11-07", 7000, false).await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-08", 8000, false).await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-09", 9000, true).await;
    let r = summary(&api, ANN, &key).await;
    let rows = r.body["reach"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "one row per object: {}", r.body);
    assert_eq!(rows[0]["reach"], 9000);
    assert_eq!(rows[0]["window_to"], "2026-11-09");
    assert_eq!(rows[0]["approximate"], true);
}

#[tokio::test]
async fn reach_of_windows_outside_the_campaigns_current_dates_is_not_shown() {
    let api = Api::new().await;
    let key = reach_world(&api, "Spring launch").await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-07", 7000, false).await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-09", 9000, false).await;
    // The end moves earlier: the longer window now reaches past the campaign.
    set_dates(&api.fx, &key, "end_date = '2026-11-08'").await;
    let r = summary(&api, ANN, &key).await;
    let rows = r.body["reach"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{}", r.body);
    assert_eq!(
        (rows[0]["reach"].as_i64(), rows[0]["window_to"].as_str()),
        (Some(7000), Some("2026-11-07"))
    );
    // The start moves: windows that began on the old start answer another question.
    set_dates(&api.fx, &key, "start_date = '2026-11-03'").await;
    let r = summary(&api, ANN, &key).await;
    assert_eq!(r.body["reach"], json!([]), "{}", r.body);
    reach(&api.fx, "camp", "2026-11-03", "2026-11-08", 5000, false).await;
    let r = summary(&api, ANN, &key).await;
    let rows = r.body["reach"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{}", r.body);
    assert_eq!(rows[0]["reach"], 5000);
    assert_eq!(rows[0]["window_from"], "2026-11-03");
}

#[tokio::test]
async fn reach_follows_a_remap_to_the_new_campaigns_own_dates() {
    let api = Api::new().await;
    let spring = reach_world(&api, "Spring launch").await;
    let summer = api.fx.live(&member(1), "Summer sale").await;
    reach(&api.fx, "camp", "2026-11-01", "2026-11-09", 9000, false).await;
    set_dates(&api.fx, &summer.key, "start_date = '2026-11-05'").await;
    sqlx::query(
        "UPDATE campaigns.ad_mapping SET campaign_id = (SELECT id FROM campaigns.campaign WHERE number = $1)",
    )
    .bind(summer.key.trim_start_matches("MC-").parse::<i64>().unwrap())
    .execute(api.fx.test.admin())
    .await
    .unwrap();
    let r = summary(&api, ANN, &summer.key).await;
    assert_eq!(
        r.body["reach"],
        json!([]),
        "the old range is not this campaign's: {}",
        r.body
    );
    let r = summary(&api, ANN, &spring).await;
    assert_eq!(r.body["reach"], json!([]), "{}", r.body);
    reach(&api.fx, "camp", "2026-11-05", "2026-11-09", 3000, false).await;
    let r = summary(&api, ANN, &summer.key).await;
    assert_eq!(r.body["reach"][0]["reach"], 3000, "{}", r.body);
}

#[tokio::test]
async fn a_hand_entry_on_an_imported_day_of_the_named_platform_is_an_overlap() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let owner = member(1);
    let c = api.fx.live(&owner, "Spring launch").await;
    let cx = api.fx.cx(owner.clone());
    let mut ids = Vec::new();
    for (day, channel, amount) in [
        ("2026-11-01", "meta", 250),
        ("2026-11-02", " Meta Ads ", 300),
        ("2026-11-01", "Print", 400),
        ("2026-11-09", "Meta Ads", 500),
        ("2026-11-01", "Google Ads", 600),
    ] {
        let e = api
            .fx
            .service
            .add_spend(
                &cx,
                &c.key,
                serde_json::from_value(json!({"date": day, "amount": {"amount_minor": amount, "currency": "USD"}, "channel": channel})).unwrap(),
            )
            .await
            .unwrap();
        ids.push(e.id);
    }
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-02").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-02",
        &[
            row("c1", "2026-11-01", 1000, &["spring-launch"]),
            row("c1", "2026-11-02", 800, &["spring-launch"]),
        ],
    )
    .await;
    let r = summary(&api, ANN, &c.key).await;
    let overlaps = r.body["overlaps"].as_array().unwrap();
    assert_eq!(overlaps.len(), 2, "{}", r.body);
    assert_eq!(overlaps[0]["entry_id"], json!(ids[0]));
    assert_eq!(overlaps[0]["date"], "2026-11-01");
    assert_eq!(
        overlaps[0]["amount"],
        json!({"amount_minor": 250, "currency": "USD"})
    );
    assert_eq!(overlaps[0]["channel"], "meta");
    assert_eq!(overlaps[0]["platform"], "meta");
    assert_eq!(overlaps[1]["entry_id"], json!(ids[1]));
}

#[tokio::test]
async fn the_summary_is_for_people_with_read_access_to_the_campaign_in_their_project() {
    let w = world().await;
    // An agent is refused on both new routes before anything else.
    for (template, uri) in [
        (SUMMARY, summary_uri(&w.key)),
        (SUMMARY, summary_uri("MC-999")),
        (CONNECTORS, CONNECTORS.to_owned()),
    ] {
        let r = w.api.get(AGENT, template, &uri).await;
        assert_eq!(r.status, 403, "{template}: {}", r.body);
        assert_eq!(r.module(), "campaigns.agent_unsupported");
    }
    assert_eq!(summary(&w.api, ANN, &w.key).await.status, 200);
    assert_eq!(summary(&w.api, ANN, "MC-999").await.status, 404);
    assert_eq!(summary(&w.api, ANN, "nope").await.status, 404);

    // A restricted campaign is not found for a person who cannot read it.
    let secret = w
        .api
        .fx
        .service
        .create(
            &w.api.fx.cx(member(1)),
            crate::support::create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    assert_eq!(summary(&w.api, ANN, &secret.key).await.status, 200);
    assert_eq!(summary(&w.api, BOB, &secret.key).await.status, 404);
}

#[tokio::test]
async fn another_projects_campaign_is_not_found_in_the_summary() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let (_halcyon, _meridian) = api.fx.two_projects().await;
    let both = admin_all(9);
    let c = api
        .fx
        .service
        .create(
            &api.fx.cx(both),
            crate::support::create(json!({"name": "Elsewhere", "project": "halcyon"})),
        )
        .await
        .unwrap();
    assert_eq!(summary(&api, "tok-halcyon", &c.key).await.status, 200);
    let r = summary(&api, "tok-meridian", &c.key).await;
    assert_eq!(r.status, 404, "{}", r.body);
}

fn objects_of(r: &Reply) -> &Vec<Value> {
    r.body["items"].as_array().unwrap()
}

fn queued<'a>(r: &'a Reply, object: &str) -> &'a Value {
    objects_of(r)
        .iter()
        .find(|o| o["platform_object_id"] == object)
        .unwrap_or_else(|| panic!("{object} not queued: {}", r.body))
}

#[tokio::test]
async fn a_suggestion_exists_only_for_a_key_valued_utm_in_another_case() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let c = api.fx.live(&member(1), "Spring launch").await;
    let lower = c.key.to_lowercase();
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            row("key-case", "2026-11-01", 10, &[&lower]),
            row("typo", "2026-11-01", 10, &["spring-launc"]),
            row("joined", "2026-11-01", 10, &["springlaunch"]),
            row("underscore", "2026-11-01", 10, &["spring_launch"]),
            row("none", "2026-11-01", 10, &[]),
        ],
    )
    .await;
    let r = api.get(ANN, OBJECTS, OBJECTS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let hit = queued(&r, "key-case");
    assert_eq!(
        hit["suggestion"],
        json!({"campaign": c.key, "reason": format!("utm_campaign \"{lower}\" is the key {} in another case", c.key)})
    );
    assert_eq!(hit["utm_values"], json!([lower]));
    for name in ["typo", "joined", "underscore", "none"] {
        assert_eq!(queued(&r, name)["suggestion"], Value::Null, "{name}");
    }
    assert_eq!(queued(&r, "typo")["utm_values"], json!(["spring-launc"]));
    assert_eq!(queued(&r, "none")["utm_values"], json!([]));
    // A slug in another case is mapped by the importer, never suggested.
    let run = run_of(&api.fx, acct, "resync", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("slug-case", "2026-11-01", 10, &["Spring-Launch"])],
    )
    .await;
    let mapped = api
        .get(
            ANN,
            OBJECTS,
            "/api/v1/campaigns/import/objects?state=mapped",
        )
        .await;
    let m = objects_of(&mapped)
        .iter()
        .find(|o| o["platform_object_id"] == "slug-case")
        .unwrap();
    assert_eq!(m["suggestion"], Value::Null);
    assert_eq!(m["state"], "mapped");
}

#[tokio::test]
async fn a_campaign_the_caller_cannot_read_is_never_suggested_or_named() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    let secret = api
        .fx
        .service
        .create(
            &api.fx.cx(member(2)),
            crate::support::create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let lower = secret.key.to_lowercase();
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[row("hidden", "2026-11-01", 10, &[&lower])],
    )
    .await;
    let ann = api.get(ANN, OBJECTS, OBJECTS).await;
    assert_eq!(queued(&ann, "hidden")["suggestion"], Value::Null);
    let text = ann.body.to_string();
    assert!(
        !text.contains(&secret.key) && !text.contains("Secret"),
        "{text}"
    );
    // Its owner, who can read it, does get the suggestion.
    let bob = api.get(BOB, OBJECTS, OBJECTS).await;
    assert_eq!(
        queued(&bob, "hidden")["suggestion"]["campaign"],
        json!(secret.key)
    );
}

#[tokio::test]
async fn an_ambiguous_object_lists_its_values_and_an_ad_set_names_its_mapped_parent() {
    let api = Api::new().await;
    set_clock(&api.fx, "2026-11-10T12:00:00Z");
    api.fx.live(&member(1), "Spring launch").await;
    api.fx.live(&member(1), "Summer sale").await;
    let acct = account(&api.fx).await;
    let run = run_of(&api.fx, acct, "daily", "2026-11-01", "2026-11-01").await;
    read(
        &api.fx,
        run,
        "2026-11-01",
        "2026-11-01",
        &[
            (
                "both",
                "campaign",
                None,
                "Both",
                &["spring-launch", "summer-sale", "spring-launch"],
                "2026-11-01",
                100,
            ),
            (
                "camp",
                "campaign",
                None,
                "Parent campaign",
                &["spring-launch"],
                "2026-11-01",
                500,
            ),
            (
                "child",
                "adset",
                Some("camp"),
                "Child set",
                &[],
                "2026-11-01",
                100,
            ),
        ],
    )
    .await;
    let r = api.get(ANN, OBJECTS, OBJECTS).await;
    let both = queued(&r, "both");
    assert_eq!(both["state"], "ambiguous");
    assert_eq!(
        both["utm_values"],
        json!(["spring-launch", "summer-sale"]),
        "distinct, in order"
    );
    assert_eq!(both["parent_name"], Value::Null);
    let child = queued(&r, "child");
    assert_eq!(child["parent_name"], "Parent campaign");
    assert!(
        objects_of(&r)
            .iter()
            .all(|o| o["platform_object_id"] != "camp"),
        "the parent is mapped, so it is not in the queue page: {}",
        r.body
    );
}

#[test]
fn an_object_answer_of_before_the_summary_still_deserialises() {
    let old = json!({
        "id": Uuid::nil(), "account_id": Uuid::nil(), "platform": "meta", "platform_object_id": "c1",
        "kind": "campaign", "name": "Camp", "parent_id": null, "state": "unmapped", "campaign": null,
        "how": null, "ignore_reason": null, "spend_30d": null,
        "first_seen_at": "2026-11-01T00:00:00Z", "last_seen_at": "2026-11-01T00:00:00Z",
    });
    let o: wrapt_campaigns_api::AdObject = serde_json::from_value(old).unwrap();
    assert!(o.utm_values.is_empty() && o.suggestion.is_none() && o.parent_name.is_none());
}

struct Catalog(Vec<wrapt_integrations_api::ads::AdConnector>);

#[async_trait::async_trait]
impl wrapt_integrations_api::ads::AdConnectorCatalog for Catalog {
    async fn ad_connectors(
        &self,
        _cx: &wrapt_core::Ctx,
    ) -> Result<
        Vec<wrapt_integrations_api::ads::AdConnector>,
        wrapt_integrations_api::IntegrationsError,
    > {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn the_connector_list_is_empty_unbound_and_names_installed_and_connected_when_bound() {
    use wrapt_integrations_api::ads::AdConnector;
    let api = Api::new().await;
    let unbound = api.get(ANN, CONNECTORS, CONNECTORS).await;
    assert_eq!(unbound.status, 200, "{}", unbound.body);
    assert_eq!(unbound.body, json!({"items": []}));

    let ad = |provider: &str, name: &str, platform: &str, installed, connected| AdConnector {
        provider: provider.into(),
        name: name.into(),
        platform: platform.into(),
        installed,
        connected,
    };
    assert!(
        api.fx
            .deps
            .ad_connectors
            .set(std::sync::Arc::new(Catalog(vec![
                ad("meta_ads", "Meta Ads", "meta", true, true),
                ad("google_ads", "Google Ads", "google", true, false),
                ad("linkedin_ads", "LinkedIn Ads", "linkedin", false, false),
            ])))
    );
    let r = api.get(BOB, CONNECTORS, CONNECTORS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        r.body,
        json!({"items": [
            {"provider": "meta_ads", "name": "Meta Ads", "platform": "meta", "installed": true, "connected": true},
            {"provider": "google_ads", "name": "Google Ads", "platform": "google", "installed": true, "connected": false},
            {"provider": "linkedin_ads", "name": "LinkedIn Ads", "platform": "linkedin", "installed": false, "connected": false},
        ]})
    );
    no_secret(&r);
}
