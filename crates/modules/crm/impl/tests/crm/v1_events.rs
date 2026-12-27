//! The v1 events of the CRM stay exactly as they were when the Directory takes the writes (DR5b,
//! ADR-0126 sections 12 and 15), and the Directory's own events accompany them.
//!
//! * `v1_events_unchanged` runs one fixture flow through the CRM service (create a company, add
//!   and remove a domain, create people, link and unlink a product account, update, merge two
//!   people, merge two companies) and compares every `crm.*` event (type, subject, payload with
//!   ids and timestamps replaced) with the list frozen in `v1_events_unchanged.json`. The list
//!   was recorded on the commit before the Directory took over, so it is a regression guard, not
//!   a failing-first test. `WRAPT_RECORD_V1_EVENTS=<path>` writes the current list to `<path>`.
//! * `creating_through_the_crm_emits_the_directory_events` shows that a create emits
//!   `directory.person.created` and `directory.organization.created` with the CRM as the source
//!   and module `directory`.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::signals_rules::{account, apply, id, world};
use crate::support::{Fx, cmd, pii_admin};

const FROZEN: &str = include_str!("v1_events_unchanged.json");

/// Ids and timestamps vary between runs; everything else in an event is part of its contract.
fn normalise(v: &Value) -> Value {
    match v {
        Value::String(s) if Uuid::parse_str(s).is_ok() => json!("<uuid>"),
        Value::String(s) if s.len() >= 20 && s.parse::<wrapt_core::Timestamp>().is_ok() => {
            json!("<timestamp>")
        }
        Value::Array(a) => Value::Array(a.iter().map(normalise).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), normalise(v))).collect())
        }
        other => other.clone(),
    }
}

async fn crm_events(fx: &Fx) -> Vec<Value> {
    sqlx::query(
        "SELECT type, payload, subject_ref FROM events.outbox WHERE type LIKE 'crm.%' \
         ORDER BY occurred_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        json!({
            "type": r.get::<String, _>("type"),
            "subject": r.get::<String, _>("subject_ref"),
            "payload": normalise(&r.get::<Value, _>("payload")),
        })
    })
    .collect()
}

fn admins(account: &Value, domain: &str) -> wrapt_crm_api::CompanyFact {
    cmd(json!({
        "kind": "product_account", "fact_id": id(),
        "account": account, "name": "Kestrel QA", "created": false,
        "admin_domains": [{"domain": domain, "admins": 3}], "members": 9,
        "occurred_at": "2026-10-28T09:00:00Z",
    }))
}

async fn flow() -> Fx {
    let (fx, _) = world("inbound", None).await;
    let cx = fx.cx(pii_admin(1));
    let svc = &fx.service;
    let second = svc
        .create_company(
            &cx,
            cmd(
                json!({"name": "Northwind Logistics", "website": "northwind.example",
                       "domains": ["northwind.example"], "deal": {}}),
            ),
        )
        .await
        .unwrap();
    // The world's company is C-1: a domain comes and goes.
    svc.add_domain(
        &cx,
        "C-1",
        cmd(json!({"domain": "kestrel-two.example"})),
        None,
    )
    .await
    .unwrap();
    svc.remove_domain(&cx, "C-1", "kestrel-two.example", None)
        .await
        .unwrap();
    // People: two duplicates, one affiliated by add_contact.
    let ada = svc
        .create_person(
            &cx,
            cmd(json!({"full_name": "Ada Example",
                       "emails": [{"email": "ada@kestrel-robotics.example", "primary": true}]})),
        )
        .await
        .unwrap();
    let dup = svc
        .create_person(
            &cx,
            cmd(json!({"full_name": "Ada E. Example",
                       "emails": [{"email": "ada.e@northwind.example", "primary": true}]})),
        )
        .await
        .unwrap();
    svc.add_contact(&cx, "C-1", cmd(json!({"person": ada.key, "title": "CTO"})))
        .await
        .unwrap();
    // A product account links to C-1 by its admin domain, is unlinked, then linked by hand.
    apply(&fx, admins(&account(1), "kestrel-robotics.example")).await;
    svc.unlink_account(&cx, "C-1", "quince:ws-1").await.unwrap();
    svc.link_account(&cx, &second.key, cmd(json!({"account_ref": "quince:ws-1"})))
        .await
        .unwrap();
    // Updates, then the merges.
    svc.update_person(&cx, &ada.key, cmd(json!({"phone": "+1 555 0100"})), None)
        .await
        .unwrap();
    svc.update_company(&cx, &second.key, cmd(json!({"source": "referral"})), None)
        .await
        .unwrap();
    svc.merge_person(&cx, &dup.key, cmd(json!({"into": ada.key})), None)
        .await
        .unwrap();
    svc.merge_company(&cx, &second.key, cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    fx
}

#[tokio::test]
async fn v1_events_unchanged() {
    let fx = flow().await;
    let actual = crm_events(&fx).await;
    if let Ok(path) = std::env::var("WRAPT_RECORD_V1_EVENTS") {
        std::fs::write(path, serde_json::to_string_pretty(&actual).unwrap() + "\n").unwrap();
    }
    let frozen: Vec<Value> = serde_json::from_str(FROZEN).unwrap();
    assert!(
        actual.len() >= 12,
        "the flow emitted {} events; it should cover the whole surface",
        actual.len()
    );
    assert_eq!(
        actual.len(),
        frozen.len(),
        "the number of crm.* events changed"
    );
    for (i, (a, f)) in actual.iter().zip(&frozen).enumerate() {
        assert_eq!(a, f, "crm event #{i} changed");
    }
}

#[tokio::test]
async fn creating_through_the_crm_emits_the_directory_events() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    let company = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Heron Robotics", "domains": ["heron.example"], "deal": {}})),
        )
        .await
        .unwrap();
    let person = fx
        .service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Nell Example",
                       "emails": [{"email": "nell@heron.example", "primary": true}]})),
        )
        .await
        .unwrap();
    for (kind, key, source_ref_id) in [
        (
            "directory.organization.created",
            &company.key,
            company.id.as_uuid(),
        ),
        ("directory.person.created", &person.key, person.id.as_uuid()),
    ] {
        let rows = sqlx::query(
            "SELECT module, subject_ref, subject_id, payload FROM events.outbox WHERE type = $1",
        )
        .bind(kind)
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "{kind}");
        let r = &rows[0];
        assert_eq!(r.get::<String, _>("module"), "directory", "{kind}");
        assert_eq!(&r.get::<String, _>("subject_ref"), key, "{kind}");
        assert_eq!(r.get::<Uuid, _>("subject_id"), source_ref_id, "{kind}");
        let payload: Value = r.get("payload");
        assert_eq!(payload["source_plugin"], "crm", "{kind}: {payload}");
    }
    // The graph rows are the Directory's.
    let modules: Vec<String> = sqlx::query_scalar(
        "SELECT module FROM graph.entity WHERE prefix IN ('P', 'C') ORDER BY prefix",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(modules, ["directory", "directory"]);
}
