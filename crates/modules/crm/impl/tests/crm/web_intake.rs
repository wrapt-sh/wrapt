//! The Web intake (DT5c task 11, ADR-0082 "Callers", reviews M4 and M7): forms create or match a
//! person for any real address, sign-ups only for companies that are in play, every decision is
//! recorded with caller `web`, and the same event writes once.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_crm::matching::erased::key_hash;
use wrapt_crm_api::{IntakeOutcome, MatchRule, WebIntake};

use crate::support::{Fx, cmd, member, user};

fn intake(fx: &Fx) -> Arc<dyn WebIntake> {
    wrapt_crm::web_intake(fx.deps.clone())
}

#[allow(clippy::needless_pass_by_value)]
fn visitor(email: &str, via: &str, touch: Value) -> wrapt_crm_api::VisitorIdentified {
    cmd(json!({
        "event_id": Uuid::now_v7(), "namespace": "kestrel", "email": email,
        "name": "Jonas Example", "via": via, "company_hint": null, "first_touch": touch,
    }))
}

async fn call(fx: &Fx, v: wrapt_crm_api::VisitorIdentified) -> IntakeOutcome {
    intake(fx)
        .visitor_identified(&fx.system_cx(), v)
        .await
        .unwrap()
}

async fn company(fx: &Fx, name: &str, website: &str, deal: bool, source: Option<&str>) -> Uuid {
    let mut body = json!({"name": name, "website": website});
    if deal {
        body["deal"] = json!({});
    }
    if let Some(source) = source {
        body["source"] = json!(source);
    }
    fx.service
        .create_company(&fx.cx(member(1)), cmd(body))
        .await
        .unwrap()
        .id
        .as_uuid()
}

/// A revenue customer fact: the summary's `billing_status` follows the status.
async fn customer(fx: &Fx, company: Uuid, status: &str) {
    let fact: wrapt_crm_api::CompanyFact = cmd(json!({
        "kind": "revenue_customer", "fact_id": {"event_id": Uuid::now_v7()},
        "source": {"id": "quince", "label": "Quince"}, "customer_ref": format!("cus_{company}"),
        "company": {"company": company}, "currency": "USD", "mrr_cents": 15000,
        "plan": "Business", "billing_interval": "month", "seats": 10, "status": status,
        "paying_since": "2025-03-01", "as_of": "2026-10-28T02:00:00Z",
    }));
    wrapt_crm::signal_feed(fx.deps.clone())
        .apply(&fx.system_cx(), fact)
        .await
        .unwrap();
}

async fn world() -> Fx {
    let fx = Fx::new().await;
    company(
        &fx,
        "Kestrel Robotics",
        "kestrel-robotics.example",
        true,
        None,
    )
    .await;
    company(&fx, "Northwind Logistics", "northwind.example", false, None).await;
    let larkspur = company(&fx, "Larkspur Bank", "larkspur-bank.example", false, None).await;
    customer(&fx, larkspur, "paying").await;
    fx
}

async fn people(fx: &Fx) -> i64 {
    fx.count("person").await
}

async fn origin_of(fx: &Fx, email: &str) -> String {
    sqlx::query_scalar(
        "SELECT p.origin FROM crm.person p JOIN crm.person_email e ON e.person_id = p.id WHERE e.email = $1",
    )
    .bind(email)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn decisions(fx: &Fx, email: &str) -> Vec<(String, String, Option<String>)> {
    sqlx::query("SELECT caller, rule, result_ref FROM crm.match_decision WHERE subject_key = $1 ORDER BY at, id")
        .bind(email)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect()
}

async fn source_of(fx: &Fx, key: &str) -> Option<String> {
    sqlx::query_scalar("SELECT source FROM crm.company WHERE number = $1")
        .bind(key.trim_start_matches("C-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn lead_source(fx: &Fx, on: bool) {
    let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('crm.web_lead_source', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind(value)
        .bind(json!({"type":"user","user_id":user(1)}))
        .bind(fx.cx(member(1)).now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.deps.settings.load().await.unwrap();
}

const NO_TOUCH: Value = Value::Null;

fn paid() -> Value {
    json!({"channel": "Paid Search", "source": "google", "medium": "cpc", "campaign": null})
}

#[tokio::test]
async fn a_form_for_a_known_domain_creates_an_affiliated_person_with_origin_web_form() {
    let fx = world().await;
    let out = call(
        &fx,
        visitor("jonas@kestrel-robotics.example", "form", NO_TOUCH),
    )
    .await;
    assert!(out.created && !out.duplicate);
    assert_eq!(out.rule, MatchRule::Created);
    assert_eq!(out.person.unwrap().key, "P-1");
    assert_eq!(out.company.unwrap().key, "C-1");
    assert_eq!(
        origin_of(&fx, "jonas@kestrel-robotics.example").await,
        "web_form"
    );
    let source: String = fx.scalar("SELECT source FROM crm.affiliation").await;
    assert_eq!(source, "web_form");
    assert_eq!(
        decisions(&fx, "jonas@kestrel-robotics.example").await,
        [(
            "web".to_owned(),
            "created".to_owned(),
            Some("P-1".to_owned())
        )]
    );
    // A second form from the same person matches; the affiliation is not duplicated.
    let again = call(
        &fx,
        visitor("Jonas@Kestrel-Robotics.example", "form", NO_TOUCH),
    )
    .await;
    assert!(!again.created);
    assert_eq!(again.rule, MatchRule::EmailExact);
    assert_eq!(people(&fx).await, 1);
    assert_eq!(fx.count("affiliation").await, 1);
}

#[tokio::test]
async fn a_form_for_an_unknown_or_free_mail_domain_creates_an_unaffiliated_person_and_no_company() {
    let fx = world().await;
    let companies = fx.count("company").await;
    let unknown = call(
        &fx,
        visitor("eli@unknown-startup.example", "form", NO_TOUCH),
    )
    .await;
    assert!(unknown.created);
    assert_eq!(unknown.company, None);
    assert_eq!(unknown.rule, MatchRule::UnknownBusinessDomain);
    let free = call(&fx, visitor("sam@gmail.com", "form", NO_TOUCH)).await;
    assert!(free.created && free.company.is_none());
    assert_eq!(free.rule, MatchRule::FreeMail);
    assert_eq!(people(&fx).await, 2);
    assert_eq!(fx.count("affiliation").await, 0);
    assert_eq!(fx.count("company").await, companies);
    let suggestions: i64 = fx
        .scalar("SELECT count(*) FROM crm.company_suggestion")
        .await;
    assert_eq!(suggestions, 0);
    assert_eq!(origin_of(&fx, "sam@gmail.com").await, "web_form");
}

#[tokio::test]
async fn a_form_from_an_internal_or_disposable_domain_writes_no_person() {
    let fx = world().await;
    for (email, rule) in [
        ("colleague@wrapt.example", MatchRule::Internal),
        ("bot@mailinator.com", MatchRule::Disposable),
    ] {
        let out = call(&fx, visitor(email, "form", NO_TOUCH)).await;
        assert_eq!((out.person, out.created, out.rule), (None, false, rule));
        assert_eq!(decisions(&fx, email).await.len(), 1, "{email}");
    }
    assert_eq!(people(&fx).await, 0);
}

#[tokio::test]
async fn a_signup_creates_a_person_only_for_a_company_with_an_open_deal_or_a_paying_status() {
    let fx = world().await;
    // Open deal.
    let deal = call(
        &fx,
        visitor("anna@kestrel-robotics.example", "signup", NO_TOUCH),
    )
    .await;
    assert!(deal.created);
    assert_eq!(deal.company.unwrap().key, "C-1");
    assert_eq!(
        origin_of(&fx, "anna@kestrel-robotics.example").await,
        "web_form"
    );
    // Paying, without a deal.
    let paying = call(
        &fx,
        visitor("ben@larkspur-bank.example", "signup", NO_TOUCH),
    )
    .await;
    assert!(paying.created);
    assert_eq!(paying.company.unwrap().key, "C-3");
    // A known company with neither: nothing is created.
    let idle = call(&fx, visitor("cy@northwind.example", "signup", NO_TOUCH)).await;
    assert_eq!((idle.person, idle.created), (None, false));
    assert_eq!(idle.rule, MatchRule::NoMatch);
    // Unknown and free-mail domains: nothing either.
    for email in ["di@unknown-startup.example", "ed@gmail.com"] {
        let out = call(&fx, visitor(email, "signup", NO_TOUCH)).await;
        assert!(out.person.is_none() && !out.created, "{email}");
        assert_eq!(decisions(&fx, email).await.len(), 1);
    }
    assert_eq!(people(&fx).await, 2);
    // A past_due company counts as paying.
    let northwind: Uuid = fx
        .scalar("SELECT id FROM crm.company WHERE number = 2")
        .await;
    customer(&fx, northwind, "past_due").await;
    let late = call(&fx, visitor("cy@northwind.example", "signup", NO_TOUCH)).await;
    assert!(late.created);
}

#[tokio::test]
async fn a_signup_matches_an_existing_person_even_when_the_company_is_idle() {
    let fx = world().await;
    let made = call(&fx, visitor("cy@northwind.example", "form", NO_TOUCH)).await;
    assert!(made.created);
    let out = call(&fx, visitor("cy@northwind.example", "signup", NO_TOUCH)).await;
    assert!(!out.created);
    assert_eq!(out.person.unwrap().key, "P-1");
    assert_eq!(people(&fx).await, 1);
}

#[tokio::test]
async fn an_erased_address_is_never_recreated() {
    let fx = world().await;
    let key: Vec<u8> = fx
        .scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
        .await;
    sqlx::query("INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, now())")
        .bind(key_hash(&key, "jonas@kestrel-robotics.example"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    for via in ["form", "signup"] {
        let out = call(
            &fx,
            visitor("Jonas+web@Kestrel-Robotics.example", via, NO_TOUCH),
        )
        .await;
        assert_eq!(
            (out.person, out.created, out.rule),
            (None, false, MatchRule::Erased),
            "{via}"
        );
    }
    assert_eq!(people(&fx).await, 0);
}

#[tokio::test]
async fn the_same_event_twice_writes_once() {
    let fx = world().await;
    let v = visitor("jonas@kestrel-robotics.example", "form", paid());
    let first = call(&fx, v.clone()).await;
    assert!(first.created && !first.duplicate);
    let second = call(&fx, v).await;
    assert!(second.duplicate && !second.created);
    assert_eq!(second.person, None);
    assert_eq!(people(&fx).await, 1);
    assert_eq!(
        decisions(&fx, "jonas@kestrel-robotics.example").await.len(),
        1
    );
    let seen: i64 = fx
        .scalar("SELECT count(*) FROM crm.feed_event WHERE part = 'web.intake'")
        .await;
    assert_eq!(seen, 1);
}

#[tokio::test]
async fn the_lead_source_is_off_by_default_and_fills_only_an_empty_source() {
    let fx = world().await;
    call(
        &fx,
        visitor("jonas@kestrel-robotics.example", "form", paid()),
    )
    .await;
    assert_eq!(source_of(&fx, "C-1").await, None, "off by default");
    lead_source(&fx, true).await;
    // An empty source becomes Web: <channel> / <source>.
    call(
        &fx,
        visitor("anna@kestrel-robotics.example", "form", paid()),
    )
    .await;
    assert_eq!(
        source_of(&fx, "C-1").await.as_deref(),
        Some("Web: Paid Search / google")
    );
    // A set source is kept, also when the person is only matched.
    call(
        &fx,
        visitor(
            "ben@kestrel-robotics.example",
            "form",
            json!({"channel": "Organic Search"}),
        ),
    )
    .await;
    assert_eq!(
        source_of(&fx, "C-1").await.as_deref(),
        Some("Web: Paid Search / google")
    );
    // Only the channel when there is no source; no touch, no source.
    call(
        &fx,
        visitor(
            "cy@northwind.example",
            "form",
            json!({"channel": "Referral", "source": null}),
        ),
    )
    .await;
    assert_eq!(
        source_of(&fx, "C-2").await.as_deref(),
        Some("Web: Referral")
    );
    call(&fx, visitor("di@larkspur-bank.example", "form", NO_TOUCH)).await;
    assert_eq!(source_of(&fx, "C-3").await, None);
    // The write has provenance like any other automatic field write.
    let kind: String = sqlx::query_scalar(
        "SELECT source_kind FROM crm.field_source WHERE field_key = 'source' AND entity_id = (SELECT id FROM crm.company WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(kind, "system");
}

#[tokio::test]
async fn a_manual_source_written_while_an_intake_waits_is_not_overwritten() {
    let fx = world().await;
    // The contact is already affiliated (the lead source was off), so the later intake does not
    // lock the company before it looks at the source.
    call(
        &fx,
        visitor("jonas@kestrel-robotics.example", "form", paid()),
    )
    .await;
    lead_source(&fx, true).await;
    // A manual update holds the company row; the intake starts meanwhile and must not decide
    // "the source is empty" from before that update committed (DT5c M3).
    let mut manual = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM crm.company WHERE number = 1 FOR NO KEY UPDATE")
        .execute(&mut *manual)
        .await
        .unwrap();
    let service = intake(&fx);
    let cx = fx.system_cx();
    let v = visitor("jonas@kestrel-robotics.example", "form", paid());
    let task = tokio::spawn(async move { service.visitor_identified(&cx, v).await });
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    sqlx::query("UPDATE crm.company SET source = 'Conference lead' WHERE number = 1")
        .execute(&mut *manual)
        .await
        .unwrap();
    manual.commit().await.unwrap();
    task.await.unwrap().unwrap();
    assert_eq!(
        source_of(&fx, "C-1").await.as_deref(),
        Some("Conference lead")
    );
}

#[tokio::test]
async fn a_malformed_address_is_invalid_and_a_disabled_crm_answers_disabled() {
    let fx = world().await;
    let err = intake(&fx)
        .visitor_identified(&fx.system_cx(), visitor("not an email", "form", NO_TOUCH))
        .await;
    assert!(matches!(err, Err(wrapt_crm_api::CrmError::Invalid(_))));
    fx.gate(false).await;
    let err = intake(&fx)
        .visitor_identified(
            &fx.system_cx(),
            visitor("a@kestrel-robotics.example", "form", NO_TOUCH),
        )
        .await;
    assert!(matches!(err, Err(wrapt_crm_api::CrmError::Disabled)));
}

#[tokio::test]
async fn meetings_still_create_persons_with_origin_meeting() {
    let fx = world().await;
    let req: wrapt_crm_api::MatchRequest = cmd(json!({
        "meeting_ref": "M-1", "owner_id": user(2),
        "participants": [{"email": "jonas@kestrel-robotics.example"}],
    }));
    fx.service
        .match_participants(&fx.cx(member(1)), req)
        .await
        .unwrap();
    assert_eq!(
        origin_of(&fx, "jonas@kestrel-robotics.example").await,
        "meeting"
    );
    let source: String = fx.scalar("SELECT source FROM crm.affiliation").await;
    assert_eq!(source, "meeting");
}

// ------------------------------------------------------------------ touches and the answer (CM3a)

fn touch_at(campaign: &str, at: &str) -> Value {
    json!({"channel": "Paid Search", "source": "google", "medium": "cpc", "campaign": campaign, "at": at})
}

#[allow(clippy::needless_pass_by_value)]
fn with_touches(
    email: &str,
    first: Value,
    last: Value,
    answer: Option<&str>,
) -> wrapt_crm_api::VisitorIdentified {
    cmd(json!({
        "event_id": Uuid::now_v7(), "namespace": "kestrel", "email": email,
        "name": "Jonas Example", "via": "form", "first_touch": first, "last_touch": last,
        "self_reported": answer,
    }))
}

async fn touch_events(fx: &Fx) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'crm.person.touch_recorded' ORDER BY occurred_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[test]
fn old_visitor_json_without_the_new_fields_still_deserialises() {
    let v: wrapt_crm_api::VisitorIdentified = serde_json::from_value(json!({
        "event_id": Uuid::now_v7(), "namespace": "kestrel", "email": "a@kestrel-robotics.example",
        "via": "form", "first_touch": {"channel": "Direct"},
    }))
    .unwrap();
    assert_eq!(v.last_touch, None);
    assert_eq!(v.self_reported, None);
    assert_eq!(v.first_touch.unwrap().at, None);
}

#[tokio::test]
async fn a_touch_and_an_answer_are_stored_and_emitted_once() {
    let fx = world().await;
    let v = with_touches(
        "jonas@kestrel-robotics.example",
        touch_at("spring", "2026-10-01T08:00:00Z"),
        touch_at("summer", "2026-10-20T08:00:00Z"),
        Some("  a podcast  "),
    );
    let out = call(&fx, v.clone()).await;
    assert!(out.created);
    let (first, last, answer): (Value, Value, String) = sqlx::query_as(
        "SELECT first_touch, last_touch, self_reported FROM crm.person_touch \
         WHERE person_id = (SELECT id FROM crm.person WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(first["campaign"], "spring");
    assert_eq!(last["campaign"], "summer");
    assert_eq!(answer, "a podcast");
    let events = touch_events(&fx).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["person"], "P-1");
    assert_eq!(events[0]["self_reported"], "a podcast");
    assert_eq!(events[0]["first_touch"]["campaign"], "spring");
    assert_eq!(events[0]["event_id"], json!(v.event_id));
    // The event is readable only with the personal data class.
    let class: Option<String> = fx
        .scalar(
            "SELECT acl->>'data_class' FROM events.outbox WHERE type = 'crm.person.touch_recorded'",
        )
        .await;
    assert_eq!(class.as_deref(), Some("crm.pii"));
    // A replay of the same event writes and emits nothing.
    let again = call(&fx, v).await;
    assert!(again.duplicate);
    assert_eq!(touch_events(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_second_visit_keeps_the_earliest_first_touch_and_the_newest_last_touch() {
    let fx = world().await;
    let email = "jonas@kestrel-robotics.example";
    call(
        &fx,
        with_touches(
            email,
            touch_at("spring", "2026-10-01T08:00:00Z"),
            touch_at("spring", "2026-10-02T08:00:00Z"),
            Some("a podcast"),
        ),
    )
    .await;
    call(
        &fx,
        with_touches(
            email,
            touch_at("later", "2026-10-10T08:00:00Z"),
            touch_at("summer", "2026-10-20T08:00:00Z"),
            None,
        ),
    )
    .await;
    let (first, last, answer): (Value, Value, String) =
        sqlx::query_as("SELECT first_touch, last_touch, self_reported FROM crm.person_touch")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(first["campaign"], "spring");
    assert_eq!(last["campaign"], "summer");
    assert_eq!(answer, "a podcast");
    assert_eq!(touch_events(&fx).await.len(), 2);
}

#[tokio::test]
async fn no_touch_and_no_answer_stores_and_emits_nothing() {
    let fx = world().await;
    call(
        &fx,
        with_touches(
            "jonas@kestrel-robotics.example",
            Value::Null,
            Value::Null,
            Some("   "),
        ),
    )
    .await;
    assert_eq!(people(&fx).await, 1);
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.person_touch").await;
    assert_eq!(rows, 0);
    assert!(touch_events(&fx).await.is_empty());
}

#[tokio::test]
async fn an_erased_address_stores_and_emits_no_touch() {
    let fx = world().await;
    let key: Vec<u8> = fx
        .scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
        .await;
    sqlx::query("INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, now())")
        .bind(key_hash(&key, "jonas@kestrel-robotics.example"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    call(
        &fx,
        with_touches(
            "jonas@kestrel-robotics.example",
            touch_at("spring", "2026-10-01T08:00:00Z"),
            touch_at("spring", "2026-10-01T08:00:00Z"),
            Some("a podcast"),
        ),
    )
    .await;
    let rows: i64 = fx.scalar("SELECT count(*) FROM crm.person_touch").await;
    assert_eq!(rows, 0);
    assert!(touch_events(&fx).await.is_empty());
}
