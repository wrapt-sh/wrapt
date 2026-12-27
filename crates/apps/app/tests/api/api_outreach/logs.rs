//! The logs of a sent mail (ML1b T5): a real send through the fake Gmail, then the events, lead to
//! the CRM `email.sent` item (read through the CRM timeline API) and, for a partner source, to the
//! partner's `mail_sent` history entry. A reader who may not read the source sees a stub.

use serde_json::{Value, json};

use crate::api_outreach::client::{MESSAGES, World, key, world};
use crate::api_outreach::send::set_enabled;
use crate::support::TOM;

const TIMELINE: &str = "/api/v1/companies/{key}/timeline";

async fn drain(w: &World) {
    for _ in 0..2 {
        wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
            .await
            .unwrap();
    }
}

async fn create(w: &World, uri: &str, body: Value) -> Value {
    let (status, value, _) = w
        .api
        .call_with(Some(&w.api.maya), "POST", uri, Some(&body), &[])
        .await;
    assert_eq!(status, 201, "{uri}: {value}");
    value
}

/// `C-1` Acme (acme.example) and the person `P-1`.
async fn acme(w: &World) -> (String, String) {
    let company = create(
        w,
        "/api/v1/companies",
        json!({"name": "Acme Example", "domains": ["acme.example"]}),
    )
    .await;
    let person = create(w, "/api/v1/people", json!({"full_name": "Ana Example"})).await;
    (
        company["key"].as_str().unwrap().to_owned(),
        person["key"].as_str().unwrap().to_owned(),
    )
}

async fn timeline(
    w: &World,
    who: &crate::support::integrations::Session,
    company: &str,
) -> Vec<Value> {
    let r = w
        .get(
            who,
            &format!("/api/v1/companies/{company}/timeline"),
            TIMELINE,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "email.sent")
        .cloned()
        .collect()
}

fn from(source: Value) -> Value {
    let mut b = crate::api_outreach::client::body();
    b["source_ref"] = source;
    b
}

#[tokio::test]
async fn a_send_from_a_crm_person_lands_on_the_company_timeline() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let b = from(json!({"kind": "crm_person", "ref": person}));
    let sent = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    drain(&w).await;
    let items = timeline(&w, &w.api.tom, &company).await;
    assert_eq!(items.len(), 1, "{items:?}");
    let item = &items[0];
    assert_eq!(item["source_module"], "outreach");
    assert_eq!(
        item["payload"],
        json!({
            "sender": {"user_key": TOM.as_uuid().to_string(), "name": "Tom Becker"},
            "subject": "Hello from the example team",
            "to_names": ["ana@acme.example"],
            "cc_names": [],
            "source": {"kind": "crm_person", "ref": person},
        })
    );
    // A replay of the events writes nothing more.
    drain(&w).await;
    assert_eq!(timeline(&w, &w.api.tom, &company).await.len(), 1);
}

#[tokio::test]
async fn the_log_keeps_working_while_outreach_is_switched_off() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let b = from(json!({"kind": "crm_person", "ref": person}));
    assert_eq!(w.send(&w.api.tom, &key(), &b).await.status, 201);
    set_enabled(&w, false).await;
    drain(&w).await;
    assert_eq!(timeline(&w, &w.api.tom, &company).await.len(), 1);
}

#[tokio::test]
async fn an_unmatched_send_logs_nothing_and_stays_in_the_sent_list() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let mut b = from(json!({"kind": "crm_person", "ref": person}));
    b["to"] = json!(["lena@nowhere.example"]);
    let sent = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    drain(&w).await;
    assert!(timeline(&w, &w.api.tom, &company).await.is_empty());
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.timeline_item WHERE kind = 'email.sent'")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 0);
    let list = w.get(&w.api.tom, MESSAGES, MESSAGES).await;
    assert_eq!(list.status, 200, "{}", list.show());
    assert_eq!(list.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(list.body["items"][0]["status"], "sent");
}

#[tokio::test]
async fn a_partner_send_writes_the_partner_history_and_names_the_campaign() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let campaign = create(
        &w,
        "/api/v1/campaigns",
        json!({"name": "Podcast tour", "type": "pr"}),
    )
    .await;
    let mc = campaign["key"].as_str().unwrap().to_owned();
    let partner = create(
        &w,
        &format!("/api/v1/campaigns/{mc}/partners"),
        json!({"person_key": person, "outlet": "Fictional Blog"}),
    )
    .await;
    let id = partner["id"].as_str().unwrap().to_owned();
    let b = from(json!({"kind": "campaign_partner", "ref": id}));
    let sent = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(sent.status, 201, "{}", sent.show());
    drain(&w).await;

    let template = "/api/v1/campaigns/{key}/partners/{id}";
    let r = w
        .get(
            &w.api.tom,
            &format!("/api/v1/campaigns/{mc}/partners/{id}"),
            template,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let mails: Vec<&Value> = r.body["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "mail_sent")
        .collect();
    assert_eq!(mails.len(), 1, "{}", r.body);
    assert_eq!(mails[0]["detail"], "Mail sent by Tom Becker");
    assert!(!mails[0].to_string().contains("Hello from the example team"));

    let items = timeline(&w, &w.api.tom, &company).await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(
        items[0]["payload"]["source"],
        json!({"kind": "campaign_partner", "ref": id, "campaign_ref": mc})
    );
    // Written once, however often the events are seen.
    drain(&w).await;
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.partner_event WHERE kind = 'mail_sent'")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn a_reader_who_loses_the_source_sees_sender_and_time_only() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let b = from(json!({"kind": "crm_person", "ref": person}));
    assert_eq!(w.send(&w.api.tom, &key(), &b).await.status, 201);
    drain(&w).await;
    // Maya reads the company and, for now, the person: she sees everything.
    let seen = timeline(&w, &w.api.maya, &company).await;
    assert_eq!(seen[0]["payload"]["subject"], "Hello from the example team");
    // The person becomes Tom's alone; the company stays open to Maya.
    let number: i64 = person.trim_start_matches("P-").parse().unwrap();
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 \
         WHERE prefix = 'P' AND number = $1",
    )
    .bind(number)
    .bind(vec![TOM.as_uuid()])
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    let stub = timeline(&w, &w.api.maya, &company).await;
    assert_eq!(stub.len(), 1, "a stub, not a hole");
    let payload = &stub[0]["payload"];
    assert_eq!(payload["redacted"], true);
    assert!(payload.get("subject").is_none(), "{payload}");
    assert_eq!(payload["to_names"], json!([]));
    assert_eq!(payload["sender"]["name"], "Tom Becker");
    assert!(!stub[0].to_string().contains("ana@acme.example"));
    // Tom still reads it in full.
    let own = timeline(&w, &w.api.tom, &company).await;
    assert_eq!(own[0]["payload"]["subject"], "Hello from the example team");
}

#[tokio::test]
async fn many_identical_sends_before_the_events_are_consumed_are_all_logged() {
    let w = world().await;
    let (company, person) = acme(&w).await;
    let b = from(json!({"kind": "crm_person", "ref": person}));
    for _ in 0..7 {
        let sent = w.send(&w.api.tom, &key(), &b).await;
        assert_eq!(sent.status, 201, "{}", sent.show());
    }
    drain(&w).await;
    assert_eq!(timeline(&w, &w.api.tom, &company).await.len(), 7);
}
