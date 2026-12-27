//! Merging companies and people over HTTP (CC6 D1, D9, D10): the preview, `:merge` for people
//! and agents, the error bodies, redirects from merged keys and idempotent replay.
use super::fixture::World;
use super::review::{Agents, LOOP_DIRECT, THREAD_DIRECT};
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_identity::GrantTarget;

const COMPANIES: &str = "/api/v1/companies";
const PREVIEW: &str = "/api/v1/companies/{key}/merge-preview";
const MERGE: &str = "/api/v1/companies/{key}:merge";
const PEOPLE_PREVIEW: &str = "/api/v1/people/{key}/merge-preview";
const PEOPLE_MERGE: &str = "/api/v1/people/{key}:merge";

/// C-1 "Kestrel Robotics" (survivor) and C-2 "Kestrel Robotics Ltd" (loser), each with an open
/// deal (D-1, D-2) in the same pipeline.
async fn companies(w: &World) {
    w.company(json!({"name": "Kestrel Robotics", "website": "https://kestrel-robotics.example", "deal": {}}))
        .await;
    w.company(json!({"name": "Kestrel Robotics Ltd", "website": "https://kestrel-ltd.example", "source": "Conference", "domains": ["kestrel-ltd-eu.example"], "deal": {}}))
        .await;
}

async fn grant_pii(w: &World) {
    let admin = w.cx(MAYA);
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(MAYA),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
}

/// P-1 "Ada Example" (survivor) and P-2 "Ada E. Example" (loser); needs the class first.
async fn people(w: &World) {
    grant_pii(w).await;
    for (name, email) in [
        ("Ada Example", "ada@kestrel-robotics.example"),
        ("Ada E. Example", "ada.e@kestrel-ltd.example"),
    ] {
        let (s, b) = w
            .call(
                &w.maya,
                "POST",
                "/api/v1/people",
                "/api/v1/people",
                Some(json!({"full_name": name, "emails": [{"email": email, "primary": true}]})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
    }
}

async fn preview(w: &World, who: &super::fixture::Browser, key: &str, into: &str) -> (u16, Value) {
    w.get(
        who,
        PREVIEW,
        &format!("{COMPANIES}/{key}/merge-preview?into={into}"),
    )
    .await
}

async fn merge(
    w: &World,
    key: &str,
    body: Value,
    headers: &[(&str, &str)],
) -> super::fixture::Reply {
    w.send(
        &w.maya,
        "POST",
        MERGE,
        &format!("{COMPANIES}/{key}:merge"),
        headers,
        Some(body),
    )
    .await
}

#[tokio::test]
async fn the_company_preview_lists_only_differences_conflicts_and_moves() {
    let w = World::new().await;
    companies(&w).await;
    let (s, b) = preview(&w, &w.maya, "C-2", "C-1").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["from"]["key"], "C-2", "{b}");
    assert_eq!(b["into"]["key"], "C-1");
    let keys: Vec<&str> = b["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["key"].as_str().unwrap())
        .collect();
    assert!(
        keys.contains(&"name") && keys.contains(&"website") && keys.contains(&"source"),
        "{keys:?}"
    );
    assert!(!keys.contains(&"relationship"), "{keys:?}");
    let source = b["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "source")
        .unwrap();
    assert_eq!(source["default"], "loser", "the survivor has none");
    assert_eq!(b["deal_conflicts"].as_array().unwrap().len(), 1, "{b}");
    assert_eq!(b["deal_conflicts"][0]["loser_deal"]["key"], "D-2");
    assert_eq!(b["deal_conflicts"][0]["survivor_deal"]["key"], "D-1");
    assert_eq!(b["moves"]["domains"], 2, "{b}");
    assert_eq!(b["moves"]["deals"], 0);
    assert_eq!(b["blocked"], Value::Null);
    // Nothing changed.
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(c["key"], "C-2");
    assert!(c.get("redirected_from").is_none());
    // Members are refused; so is a missing or malformed survivor.
    let (s, b) = preview(&w, &w.tom, "C-2", "C-1").await;
    assert_eq!(s, 403, "{b}");
    let (s, _) = w
        .get(&w.maya, PREVIEW, &format!("{COMPANIES}/C-2/merge-preview"))
        .await;
    assert_eq!(s, 422);
    let (s, b) = preview(&w, &w.maya, "C-2", "C-2").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["blocked"]["code"], "self");
}

#[tokio::test]
async fn a_visibility_mismatch_is_blocked_in_the_preview_and_refused_with_a_reason() {
    let w = World::new().await;
    companies(&w).await;
    sqlx::query("UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1]::uuid[] WHERE number = 2")
        .bind(MAYA.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let (s, b) = preview(&w, &w.maya, "C-2", "C-1").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["blocked"]["code"], "acl_mismatch", "{b}");
    let r = merge(&w, "C-2", json!({"into": "C-1"}), &[]).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["reason"], "acl_mismatch");
}

#[tokio::test]
async fn an_admin_merges_companies_and_old_keys_redirect() {
    let w = World::new().await;
    companies(&w).await;
    // A member cannot; a stale version is refused; an unknown field and a self merge are 422.
    let r = w
        .send(
            &w.tom,
            "POST",
            MERGE,
            &format!("{COMPANIES}/C-2:merge"),
            &[],
            Some(json!({"into": "C-1"})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = merge(&w, "C-2", json!({"into": "C-1"}), &[("if-match", "\"99\"")]).await;
    assert_eq!(r.status, 412, "{}", r.body);
    let r = merge(
        &w,
        "C-2",
        json!({"into": "C-1", "fields": {"nonsense": "loser"}}),
        &[],
    )
    .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = merge(&w, "C-2", json!({"into": "C-2"}), &[]).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/into", "{}", r.body);
    // The merge, replayed with the same Idempotency-Key.
    let key = Uuid::now_v7().to_string();
    let body = json!({"into": "C-1", "fields": {"source": "loser"}});
    let first = merge(&w, "C-2", body.clone(), &[("idempotency-key", &key)]).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["key"], "C-1");
    assert_eq!(first.body["source"], "Conference");
    let again = merge(&w, "C-2", body, &[("idempotency-key", &key)]).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.body, first.body);
    w.drain().await;
    let merged: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = 'crm.company.merged'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(merged, 1);
    // Old keys answer with the survivor and the marker.
    let (s, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(s, 200, "{c}");
    assert_eq!(c["key"], "C-1");
    assert_eq!(c["redirected_from"], "C-2");
    let (s, d) = w
        .get(&w.maya, "/api/v1/deals/{key}", "/api/v1/deals/D-2")
        .await;
    assert_eq!(s, 200, "{d}");
    assert_eq!(d["key"], "D-1");
    assert_eq!(d["redirected_from"], "D-2");
    // Writes to the merged key and a second merge say where it went.
    let (s, b) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/companies/{key}",
            "/api/v1/companies/C-2",
            Some(json!({"source": "x"})),
        )
        .await;
    assert_eq!(s, 409, "{b}");
    assert_eq!(b["reason"], "already_merged");
    assert_eq!(b["survivor"], "C-1");
    let r = merge(&w, "C-2", json!({"into": "C-1"}), &[]).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["reason"], "already_merged");
}

#[tokio::test]
async fn people_preview_and_merge_need_an_admin_with_the_class() {
    let w = World::new().await;
    people(&w).await;
    let uri = "/api/v1/people/P-2/merge-preview?into=P-1";
    let (s, b) = w.get(&w.tom, PEOPLE_PREVIEW, uri).await;
    assert_eq!(s, 403, "{b}");
    let (s, b) = w.get(&w.maya, PEOPLE_PREVIEW, uri).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["from"]["key"], "P-2");
    assert!(
        b["fields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["key"] == "full_name"),
        "{b}"
    );
    assert_eq!(b["moves"]["emails"], 1, "{b}");
    assert_eq!(b["blocked"], Value::Null);
    let r = w
        .send(
            &w.tom,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[],
            Some(json!({"into": "P-1"})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = w
        .send(
            &w.maya,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[("if-match", "\"99\"")],
            Some(json!({"into": "P-1"})),
        )
        .await;
    assert_eq!(r.status, 412, "{}", r.body);
    let r = w
        .send(
            &w.maya,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[],
            Some(json!({"into": "P-1", "fields": {"nonsense": "loser"}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = w
        .send(
            &w.maya,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[],
            Some(json!({"into": "P-1"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["key"], "P-1");
    let (s, p) = w
        .get(&w.maya, "/api/v1/people/{key}", "/api/v1/people/P-2")
        .await;
    assert_eq!(s, 200, "{p}");
    assert_eq!(p["key"], "P-1");
    assert_eq!(p["redirected_from"], "P-2");
    let r = w
        .send(
            &w.maya,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[],
            Some(json!({"into": "P-1"})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["reason"], "already_merged");
}

#[tokio::test]
async fn an_erased_person_cannot_be_merged() {
    let w = World::new().await;
    people(&w).await;
    sqlx::query("UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL, title = NULL WHERE number = 2")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let r = w
        .send(
            &w.maya,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            &[],
            Some(json!({"into": "P-1"})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["reason"], "erased");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_merge_is_a_reviewed_proposal_an_admin_approves() {
    let w = World::new().await;
    companies(&w).await;
    people(&w).await;
    let agents = Agents::new(&w).await;
    // The preview is not for agents.
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "GET",
            PREVIEW,
            "/api/v1/companies/C-2/merge-preview?into=C-1",
            None,
            None,
        )
        .await;
    assert_eq!(a.status, 403, "{}", a.body);
    // Even a direct grant, and a loop run, only propose.
    let mut keys = Vec::new();
    for token in [THREAD_DIRECT, LOOP_DIRECT] {
        let a = agents
            .call(
                &w,
                token,
                "POST",
                MERGE,
                "/api/v1/companies/C-2:merge",
                None,
                Some(json!({"into": "C-1"})),
            )
            .await;
        assert_eq!(a.status, 202, "{}", a.body);
        assert_eq!(a.body["status"], "proposed");
        keys.push(a.body["proposal"].as_str().unwrap().to_owned());
    }
    let a = agents
        .call(
            &w,
            THREAD_DIRECT,
            "POST",
            PEOPLE_MERGE,
            "/api/v1/people/P-2:merge",
            None,
            Some(json!({"into": "P-1"})),
        )
        .await;
    // A person merge touches personal values: an agent without the crm.pii class cannot even
    // propose it.
    assert_eq!(a.status, 403, "{}", a.body);
    let (s, p) = w
        .get(
            &w.tom,
            "/api/v1/review/proposals/{key}",
            &format!("/api/v1/review/proposals/{}", keys[0]),
        )
        .await;
    assert_eq!(s, 200, "{p}");
    assert_eq!(p["kind"], "crm.merge");
    assert_eq!(p["target_ref"], "C-2");
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(c["key"], "C-2", "nothing merged yet");
    // A member's approval fails and merges nothing; the administrator's applies it.
    let decide = |who: &'static str, key: String| {
        let w = &w;
        async move {
            let who = if who == "maya" { &w.maya } else { &w.tom };
            let (_, p) = w
                .get(
                    who,
                    "/api/v1/review/proposals/{key}",
                    &format!("/api/v1/review/proposals/{key}"),
                )
                .await;
            let version = p["version"].as_u64().unwrap();
            w.send(
                who,
                "POST",
                "/api/v1/review/proposals/{key}:approve",
                &format!("/api/v1/review/proposals/{key}:approve"),
                &[
                    ("if-match", &format!("\"{version}\"")),
                    ("idempotency-key", &Uuid::now_v7().to_string()),
                ],
                Some(json!({})),
            )
            .await
        }
    };
    let r = decide("tom", keys[0].clone()).await;
    assert_eq!(r.body["state"], "failed", "{}", r.body);
    assert_eq!(r.body["error"]["code"], "forbidden", "{}", r.body);
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(c["key"], "C-2", "a member's approval merged nothing");
    let r = decide("maya", keys[1].clone()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    w.drain().await;
    let (_, c) = w
        .get(&w.maya, "/api/v1/companies/{key}", "/api/v1/companies/C-2")
        .await;
    assert_eq!(c["key"], "C-1", "{c}");
    assert_eq!(c["redirected_from"], "C-2");
    let _ = TOM;
}
