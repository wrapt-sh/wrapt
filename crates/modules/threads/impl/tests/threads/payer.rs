//! Who pays for AI (OV5d, ADR-0125 section 7): `GET` and `PATCH /admin/ai-payer`, the stored
//! choice, its audit row, the acceptance of pooled seats it may record, and the erasure of the
//! person who chose. The choice never writes a bucket.

use serde_json::{Value, json};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_threads::ThreadsPrivacy;
use wrapt_threads_api::{BucketAction, BucketSharing};

use crate::support::http::{Api, Reply};
use crate::support::pooling::{TOKEN_A, TOKEN_B};
use crate::support::*;

const PATH: &str = "/api/v1/admin/ai-payer";

async fn get(api: &Api, token: &str) -> Reply {
    api.call(token, "GET", PATH, PATH, &[], None).await
}

async fn patch(api: &Api, token: &str, body: Value) -> Reply {
    api.call(token, "PATCH", PATH, PATH, &[], Some(body)).await
}

async fn patch_session(api: &Api, session: &str, body: Value) -> Reply {
    api.call_as_session(session, "PATCH", PATH, PATH, &[], Some(body))
        .await
}

fn acceptance() -> Value {
    json!({"note": "Decided by the owner (fictional).", "reference": "N-1"})
}

async fn count(api: &Api, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

/// Every bucket row as text, to compare before and after.
async fn buckets_text(api: &Api) -> Vec<String> {
    sqlx::query_scalar("SELECT b::text FROM threads.capacity_bucket b ORDER BY b.id")
        .fetch_all(api.fx.test.admin())
        .await
        .unwrap()
}

fn option<'a>(body: &'a Value, choice: &str) -> &'a Value {
    body["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["choice"] == choice)
        .unwrap_or_else(|| panic!("no option {choice}: {body}"))
}

#[tokio::test]
async fn payer_choice_is_admin_only() {
    let api = Api::pooled(false).await;
    for token in ["tok-ann", "tok-bob", "tok-guest", "tok-agent"] {
        assert_eq!(get(&api, token).await.status, 403, "{token} GET");
        let r = patch(&api, token, json!({"choice": "company_account"})).await;
        assert_eq!(r.status, 403, "{token} PATCH: {}", r.body);
    }
    let r = get(&api, "tok-admin").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["choice"], Value::Null);
    assert_eq!(r.body["chosen_by"], Value::Null);
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.ai_payer").await,
        0
    );
}

#[tokio::test]
async fn payer_bring_your_own_not_selectable() {
    let api = Api::pooled(false).await;
    let r = get(&api, "tok-admin").await;
    let byo = option(&r.body, "bring_your_own");
    assert_eq!(byo["selectable"], false);
    assert!(
        byo["reason"].as_str().unwrap().contains("Coming later"),
        "{byo}"
    );
    let r = patch(&api, "tok-admin", json!({"choice": "bring_your_own"})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "not_available_yet");
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.ai_payer").await,
        0
    );
    // An unknown choice is not a choice.
    let r = patch(&api, "tok-admin", json!({"choice": "someone_else"})).await;
    assert!(r.status == 400 || r.status == 422, "{}", r.status);
}

#[tokio::test]
async fn payer_company_requires_org_seat() {
    let api = Api::pooled(false).await;
    let r = get(&api, "tok-admin").await;
    assert_eq!(option(&r.body, "company_account")["selectable"], false);
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "no_organization_seat");
    // A pooled or personal seat is not an organization seat.
    api.fx
        .seat("pool-1", BucketSharing::Pooled, None, 1, TOKEN_A)
        .await;
    api.fx
        .seat("dana", BucketSharing::Personal, Some(4), 1, TOKEN_B)
        .await;
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.reason(), "no_organization_seat");
    // An organization seat that is switched off does not count either.
    let org = api
        .fx
        .seat(
            "company-claude",
            BucketSharing::OrgSeat,
            Some(4),
            1,
            TOKEN_A,
        )
        .await;
    api.fx
        .pool_service()
        .bucket_action(&api.fx.admin_cx(), org.id, BucketAction::Disable)
        .await
        .unwrap();
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.reason(), "no_organization_seat");
    api.fx
        .pool_service()
        .bucket_action(&api.fx.admin_cx(), org.id, BucketAction::Enable)
        .await
        .unwrap();
    let r = get(&api, "tok-admin").await;
    assert_eq!(option(&r.body, "company_account")["selectable"], true);
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["choice"], "company_account");
}

#[tokio::test]
async fn payer_pooled_requires_recorded_acceptance() {
    let api = Api::pooled(false).await;
    // No acceptance recorded and none given: refused, nothing stored.
    let r = patch_session(&api, "sess-admin", json!({"choice": "pooled_seats"})).await;
    assert_eq!(r.status, 422, "{}", r.body);
    // An acceptance needs a recent sign-in: a token and an old session are refused, and the
    // refusal leaves neither an acceptance nor a choice behind.
    let body = json!({"choice": "pooled_seats", "acceptance": acceptance()});
    for r in [
        patch(&api, "tok-admin", body.clone()).await,
        patch_session(&api, "sess-admin-old", body.clone()).await,
    ] {
        assert_eq!(r.status, 403, "{}", r.body);
        assert_eq!(r.code(), "step_up_required");
    }
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.pooled_acceptance").await,
        0
    );
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.ai_payer").await,
        0
    );
    // With the acceptance and a fresh sign-in the choice and the acceptance are recorded together.
    let r = patch_session(&api, "sess-admin", body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["choice"], "pooled_seats");
    assert_eq!(
        r.body["acceptance"]["note"],
        "Decided by the owner (fictional)."
    );
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.pooled_acceptance").await,
        1
    );
    let stored: bool = sqlx::query_scalar(
        "SELECT p.acceptance_id = a.id FROM threads.ai_payer p, threads.pooled_acceptance a",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert!(stored);
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.pooled_accepted'"
        )
        .await,
        1
    );
    // A later switch reuses the recorded acceptance: no step-up and no second row.
    api.fx
        .seat(
            "company-claude",
            BucketSharing::OrgSeat,
            Some(4),
            1,
            TOKEN_A,
        )
        .await;
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["acceptance"], Value::Null);
    let r = patch(&api, "tok-admin", json!({"choice": "pooled_seats"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["choice"], "pooled_seats");
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.pooled_acceptance").await,
        1
    );
}

#[tokio::test]
async fn payer_choice_never_pools_personal_seat() {
    let api = Api::pooled(false).await;
    api.fx
        .seat("dana", BucketSharing::Personal, Some(4), 1, TOKEN_A)
        .await;
    api.fx
        .seat("ann", BucketSharing::Personal, Some(1), 1, TOKEN_B)
        .await;
    api.fx
        .seat(
            "company-claude",
            BucketSharing::OrgSeat,
            Some(4),
            1,
            TOKEN_A,
        )
        .await;
    let before = buckets_text(&api).await;
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(buckets_text(&api).await, before);
    let r = patch_session(
        &api,
        "sess-admin",
        json!({"choice": "pooled_seats", "acceptance": acceptance()}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(buckets_text(&api).await, before);
    let personal = count(
        &api,
        "SELECT count(*) FROM threads.capacity_bucket WHERE sharing = 'personal' AND holder_id IS NOT NULL",
    )
    .await;
    assert_eq!(personal, 2);
}

#[tokio::test]
async fn payer_choice_is_audited_and_changeable() {
    let api = Api::pooled(false).await;
    api.fx
        .seat(
            "company-claude",
            BucketSharing::OrgSeat,
            Some(4),
            1,
            TOKEN_A,
        )
        .await;
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // The chooser shows by name, never by id.
    assert_eq!(r.body["chosen_by"], "Fictional person");
    assert!(r.body["chosen_at"].is_string());
    assert!(!r.body.to_string().contains(&user(4).as_uuid().to_string()));
    let r = patch_session(
        &api,
        "sess-admin",
        json!({"choice": "pooled_seats", "acceptance": acceptance()}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let acceptance_id = r.body["acceptance"]["id"].as_str().unwrap().to_owned();
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = get(&api, "tok-admin").await;
    assert_eq!(r.body["choice"], "company_account");

    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT category, details FROM audit.entry WHERE action = 'threads.ai_payer_set' ORDER BY id",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0].0, "security");
    assert_eq!(
        rows[0].1,
        json!({"from": null, "to": "company_account", "acceptance_id": null})
    );
    assert_eq!(
        rows[1].1,
        json!({"from": "company_account", "to": "pooled_seats", "acceptance_id": acceptance_id})
    );
    assert_eq!(
        rows[2].1,
        json!({"from": "pooled_seats", "to": "company_account", "acceptance_id": null})
    );
    // A repeat of the stored choice changes nothing and writes no second audit row.
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        count(
            &api,
            "SELECT count(*) FROM audit.entry WHERE action = 'threads.ai_payer_set'"
        )
        .await,
        3
    );
}

#[tokio::test]
async fn payer_chooser_erasure_keeps_the_choice() {
    let api = Api::pooled(false).await;
    api.fx
        .seat(
            "company-claude",
            BucketSharing::OrgSeat,
            Some(4),
            1,
            TOKEN_A,
        )
        .await;
    let r = patch(&api, "tok-admin", json!({"choice": "company_account"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![user(4).as_uuid()];
    let subject = subject.normalized();
    let handler = ThreadsPrivacy::new(api.fx.deps.clone());
    let cx = PrivacyCtx::system("threads", api.fx.clock.clone(), LegalHolds::empty(), None);
    // Found before, in the staff records.
    let found = handler.find(&cx, &subject).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "threads.ai_payer" && f.count == 1),
        "{found:?}"
    );
    for mode in [EraseMode::Pseudonymize, EraseMode::Delete] {
        handler.erase(&cx, &subject, mode).await.unwrap();
        let (choice, by): (String, Option<uuid::Uuid>) =
            sqlx::query_as("SELECT choice, chosen_by FROM threads.ai_payer")
                .fetch_one(api.fx.test.admin())
                .await
                .unwrap();
        assert_eq!(choice, "company_account");
        assert!(by.is_none());
    }
    let r = get(&api, "tok-admin").await;
    assert_eq!(r.body["choice"], "company_account");
    assert_eq!(r.body["chosen_by"], Value::Null);
}

#[tokio::test]
async fn payer_overlapping_first_saves_record_one_acceptance_and_one_audit_entry() {
    let api = Api::pooled(false).await;
    let body = json!({"choice": "pooled_seats", "acceptance": acceptance()});
    // Two first saves race on a table with no row yet: nothing exists to lock but the singleton.
    let (a, b) = tokio::join!(
        patch_session(&api, "sess-admin", body.clone()),
        patch_session(&api, "sess-admin", body.clone()),
    );
    assert_eq!(a.status, 200, "{}", a.body);
    assert_eq!(b.status, 200, "{}", b.body);
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.pooled_acceptance").await,
        1
    );
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.ai_payer").await,
        1
    );
    let from: Vec<Value> = sqlx::query_scalar(
        "SELECT details->'from' FROM audit.entry WHERE action = 'threads.ai_payer_set'",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(from, vec![Value::Null], "one entry, from null");
}

#[tokio::test]
async fn payer_save_waits_for_the_table_lock_before_reading_the_singleton() {
    let api = Api::pooled(false).await;
    // Someone holds the table's transaction lock: a save must wait for it, because until the
    // singleton row exists `FOR UPDATE` has nothing to lock.
    let mut holder = api.fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('threads.ai_payer'))")
        .execute(&mut *holder)
        .await
        .unwrap();
    let body = json!({"choice": "pooled_seats", "acceptance": acceptance()});
    let save = patch_session(&api, "sess-admin", body);
    tokio::pin!(save);
    let early = tokio::time::timeout(std::time::Duration::from_millis(800), &mut save).await;
    assert!(early.is_err(), "the save did not wait for the table lock");
    holder.commit().await.unwrap();
    let r = save.await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        count(&api, "SELECT count(*) FROM threads.pooled_acceptance").await,
        1
    );
}
