//! The mail feed (ML1b T5, plan Task 13): a mail a person sent from Wrapt becomes an
//! `email.sent` item on each company it concerns. The source of the mail (a meeting here, a
//! stand-in graph entity) decides who reads the subject and recipients; a reader of the company
//! who may not read the source sees a redacted stub, not a hole.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{FeedOutcome, MailFact, MailFeed};

use crate::support::{Fx, cmd, member, pii_member, user};

fn feed(fx: &Fx) -> Arc<dyn MailFeed> {
    wrapt_crm::mail_feed(fx.deps.clone())
}

struct World {
    fx: Fx,
    source: Uuid,
}

/// `C-1` Kestrel (kestrel.example) with `P-1` Jonas; `C-2` Orchid (orchid.example) with `P-2`
/// Mara; `M-60`, an org-visible meeting stand-in.
async fn world() -> World {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    for (name, domain) in [
        ("Kestrel Robotics", "kestrel.example"),
        ("Orchid Labs", "orchid.example"),
    ] {
        fx.service
            .create_company(
                &cx,
                cmd(json!({"name": name, "domains": [domain], "deal": {}})),
            )
            .await
            .unwrap();
    }
    for (name, email, company) in [
        ("Jonas Example", "jonas@kestrel.example", 1),
        ("Mara Example", "mara@orchid.example", 2),
    ] {
        let p = fx
            .service
            .create_person(
                &cx,
                cmd(json!({"full_name": name, "emails": [{"email": email}]})),
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO crm.affiliation (person_id, company_id, source) \
             SELECT $1, c.id, 'manual' FROM crm.company c WHERE c.number = $2",
        )
        .bind(p.id.as_uuid())
        .bind(company)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let source = fx.entity("M", 60, "Intro call", "org", &[]).await;
    World { fx, source }
}

fn fact(w: &World, extra: &Value) -> MailFact {
    let mut v = json!({
        "receipt_id": Uuid::now_v7(),
        "sent_at": "2026-11-03T10:00:00Z",
        "sender": {"user_key": "user-1", "name": "Fictional person"},
        "subject": "Next steps",
        "to": ["jonas@kestrel.example"],
        "cc": [],
        "source": {"kind": "meeting", "ref": "M-60"},
        "subject_refs": [],
        "visibility_ref": "M-60",
        "visibility_entity_id": w.source,
        "data_classes": [],
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    cmd(v)
}

async fn apply(w: &World, f: MailFact) -> FeedOutcome {
    feed(&w.fx).apply(&w.fx.system_cx(), f).await.unwrap()
}

async fn items(fx: &Fx) -> Vec<(String, Value)> {
    sqlx::query(
        "SELECT ti.dedupe_key, ti.payload FROM crm.timeline_item ti WHERE ti.kind = 'email.sent' \
         ORDER BY ti.dedupe_key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

#[tokio::test]
async fn an_unmatched_mail_writes_nothing_and_creates_nobody() {
    let w = world().await;
    let people = w.fx.count("person").await;
    let companies = w.fx.count("company").await;
    let out = apply(
        &w,
        fact(
            &w,
            &json!({"to": ["lena@nowhere.example"], "cc": ["x@other.example"]}),
        ),
    )
    .await;
    assert_eq!(out, FeedOutcome::Unmatched);
    assert_eq!(w.fx.count("timeline_item").await, 0);
    assert_eq!(w.fx.count("person").await, people);
    assert_eq!(w.fx.count("company").await, companies);
}

#[tokio::test]
async fn recipients_resolve_by_address_and_by_domain_one_item_per_company() {
    let w = world().await;
    let f = fact(
        &w,
        &json!({"to": ["jonas@kestrel.example", "sales@orchid.example"], "cc": ["lena@nowhere.example"]}),
    );
    let receipt = f.receipt_id;
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
    let got = items(&w.fx).await;
    assert_eq!(got.len(), 2, "{got:?}");
    let c1: Uuid =
        w.fx.scalar("SELECT id FROM crm.company WHERE number = 1")
            .await;
    let c2: Uuid =
        w.fx.scalar("SELECT id FROM crm.company WHERE number = 2")
            .await;
    let mut keys = vec![
        format!("email.sent:{receipt}:{c1}"),
        format!("email.sent:{receipt}:{c2}"),
    ];
    keys.sort();
    assert_eq!(got.iter().map(|g| g.0.clone()).collect::<Vec<_>>(), keys);
    let got: Vec<_> = {
        let mut g = got;
        g.sort_by_key(|x| !x.0.ends_with(&c1.to_string()));
        g
    };
    let kestrel = &got[0].1;
    assert_eq!(
        kestrel["sender"],
        json!({"user_key": "user-1", "name": "Fictional person"})
    );
    assert_eq!(kestrel["subject"], "Next steps");
    assert_eq!(kestrel["source"], json!({"kind": "meeting", "ref": "M-60"}));
    assert!(
        kestrel["to_names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "Jonas Example")
    );
    assert!(
        kestrel["to_names"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n == "sales@orchid.example")
    );
    assert_eq!(kestrel["cc_names"], json!(["lena@nowhere.example"]));
    assert!(kestrel.get("redacted").is_none());
    let row = sqlx::query(
        "SELECT source_module, data_class, visibility_ref, visibility_entity_id, person_id \
         FROM crm.timeline_item WHERE kind = 'email.sent' ORDER BY dedupe_key",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row[0].get::<String, _>("source_module"), "outreach");
    assert_eq!(
        row[0].get::<Option<String>, _>("data_class").as_deref(),
        Some("crm.pii")
    );
    assert_eq!(row[0].get::<String, _>("visibility_ref"), "M-60");
    assert_eq!(row[0].get::<Uuid, _>("visibility_entity_id"), w.source);
    assert!(row[0].get::<Option<Uuid>, _>("person_id").is_some());
}

#[tokio::test]
async fn subject_refs_are_resolved_before_the_recipients() {
    let w = world().await;
    // The person sent from C-2's page to an address at Kestrel: the item is C-2's alone.
    let f = fact(&w, &json!({"subject_refs": ["C-2"]}));
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-2", &[], None, None)
            .await
            .unwrap();
    assert_eq!(
        page.items.iter().filter(|i| i.kind == "email.sent").count(),
        1
    );
    let other =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    assert_eq!(
        other
            .items
            .iter()
            .filter(|i| i.kind == "email.sent")
            .count(),
        0
    );
    // A person key gives the person's company, with no recipient matching at all.
    let f = fact(
        &w,
        &json!({"subject_refs": ["P-1"], "to": ["stranger@nowhere.example"]}),
    );
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    let item = page.items.iter().find(|i| i.kind == "email.sent").unwrap();
    assert_eq!(item.person.as_deref(), Some("P-1"));
    // An unknown key falls back to the recipients.
    let f = fact(&w, &json!({"subject_refs": ["C-99"]}));
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
}

#[tokio::test]
async fn a_replayed_receipt_writes_once() {
    let w = world().await;
    let f = fact(&w, &json!({}));
    assert_eq!(apply(&w, f.clone()).await, FeedOutcome::Applied);
    assert_eq!(apply(&w, f).await, FeedOutcome::Duplicate);
    assert_eq!(items(&w.fx).await.len(), 1);
}

#[tokio::test]
async fn a_reader_who_may_not_read_the_source_sees_sender_and_time_only() {
    let w = world().await;
    sqlx::query(
        "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 WHERE id = $2",
    )
    .bind(vec![user(2).as_uuid()])
    .bind(w.source)
    .execute(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        apply(&w, fact(&w, &json!({"cc": ["lena@nowhere.example"]}))).await,
        FeedOutcome::Applied
    );
    // Stored in full.
    assert_eq!(items(&w.fx).await[0].1["subject"], "Next steps");
    // The reader of the company who is not on the source gets a stub, counted not hidden.
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    assert_eq!(page.hidden_count, 0);
    let item = page.items.iter().find(|i| i.kind == "email.sent").unwrap();
    assert_eq!(item.payload["redacted"], true);
    assert!(item.payload.get("subject").is_none(), "{}", item.payload);
    assert_eq!(item.payload["to_names"], json!([]));
    assert_eq!(item.payload["cc_names"], json!([]));
    assert!(item.payload.get("source").is_none());
    assert_eq!(item.payload["sender"]["name"], "Fictional person");
    assert!(item.subject_ref.is_none());
    let text = serde_json::to_string(&page).unwrap();
    assert!(
        !text.contains("Next steps") && !text.contains("jonas@") && !text.contains("lena@"),
        "{text}"
    );
    // A reader of the source sees everything.
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(2)), "C-1", &[], None, None)
            .await
            .unwrap();
    let item = page.items.iter().find(|i| i.kind == "email.sent").unwrap();
    assert_eq!(item.payload["subject"], "Next steps");
    assert!(item.payload.get("redacted").is_none());
    // The cross-company read redacts the same way.
    let all =
        w.fx.service
            .timeline_since(&w.fx.cx(member(1)), None, &[], None, None)
            .await
            .unwrap();
    assert!(all.items.iter().all(|i| i.payload.get("subject").is_none()));
    // Granting the source back shows it again, without a rewrite.
    sqlx::query("UPDATE graph.entity SET visibility = 'org' WHERE id = $1")
        .bind(w.source)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    assert_eq!(
        page.items
            .iter()
            .find(|i| i.kind == "email.sent")
            .unwrap()
            .payload["subject"],
        "Next steps"
    );
}

#[tokio::test]
async fn the_pii_class_of_a_mail_item_is_ordinary_contact_data_for_readers_of_the_company() {
    let w = world().await;
    apply(&w, fact(&w, &json!({}))).await;
    // Member 1 holds neither `dc:revenue` nor `dc:crm.pii`: the item is theirs to read.
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    assert!(page.items.iter().any(|i| i.kind == "email.sent"));
    assert_eq!(page.hidden_count, 0);
}

#[tokio::test]
async fn other_item_kinds_are_read_as_before() {
    let w = world().await;
    let restricted =
        w.fx.entity("M", 61, "Board call", "restricted", &[user(2)])
            .await;
    let company: Uuid =
        w.fx.scalar("SELECT id FROM crm.company WHERE number = 1")
            .await;
    for (kind, key, vis, class) in [
        ("meeting.held", "a", restricted, None),
        ("meeting.held", "b", w.source, None),
        ("web.visit", "c", w.source, Some("revenue")),
    ] {
        sqlx::query(
            "INSERT INTO crm.timeline_item (id, company_id, occurred_at, kind, source_module, \
             visibility_ref, visibility_entity_id, data_class, dedupe_key, payload, updated_at) \
             VALUES ($1, $2, now(), $3, 'tests', 'M-60', $4, $5, $6, '{\"title\":\"x\"}', now())",
        )
        .bind(Uuid::now_v7())
        .bind(company)
        .bind(kind)
        .bind(vis)
        .bind(class)
        .bind(key)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    }
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(1)), "C-1", &[], None, None)
            .await
            .unwrap();
    // One meeting item is visible; the restricted meeting and the revenue-class item stay hidden
    // and are counted; no payload was rewritten.
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.hidden_count, 2);
    assert_eq!(page.items[0].payload, json!({"title": "x"}));
}

#[tokio::test]
async fn a_mail_with_no_source_follows_the_access_of_its_company() {
    let w = world().await;
    let f = fact(
        &w,
        &json!({"source": null, "visibility_ref": null, "visibility_entity_id": null}),
    );
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
    let page =
        w.fx.service
            .timeline(&w.fx.cx(member(2)), "C-1", &[], None, None)
            .await
            .unwrap();
    let item = page.items.iter().find(|i| i.kind == "email.sent").unwrap();
    assert_eq!(item.payload["subject"], "Next steps");
    assert!(item.payload.get("source").is_none());
}

#[tokio::test]
async fn erasing_a_recipient_scrubs_their_name_and_address_from_the_email_sent_payload() {
    use wrapt_crm_api::{EraseMode, SubjectIdentifiers};
    let w = world().await;
    let f = fact(
        &w,
        &json!({
            "subject": "Next steps for Jonas Example (jonas@kestrel.example)",
            "to": ["jonas@kestrel.example", "mara@orchid.example"],
            "cc": [],
            "sender": {"user_key": "user-1", "name": "Rowan Sender"},
        }),
    );
    assert_eq!(apply(&w, f).await, FeedOutcome::Applied);
    let privacy = wrapt_crm::privacy(w.fx.deps.clone());
    privacy
        .erase(
            &w.fx.system_cx(),
            &SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-1".to_owned()],
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();
    let all = serde_json::to_string(&items(&w.fx).await)
        .unwrap()
        .to_lowercase();
    assert!(!all.contains("jonas"), "{all}");
    assert!(all.contains("mara example"), "other recipients stay: {all}");
    // The sender is a staff member, not the erased person: the sender stays named.
    assert!(all.contains("rowan sender"), "{all}");
}
