//! The attendee import through the production CRM adapter: only an exact email links, an erased
//! address is counted as erased, and one address the CRM refuses is that row's `invalid` outcome,
//! not a failed request.

use serde_json::{Value, json};

use crate::api_campaigns::client::Api;

async fn crm_person(api: &Api, name: &str, email: &str) -> String {
    let p = &api.t.app.platform;
    let system = wrapt_core::Ctx::system("campaigns.attendee_tests", p.clock.clone());
    let person: wrapt_crm_api::CreatePerson = serde_json::from_value(
        json!({"full_name": name, "emails": [{"email": email, "primary": true}]}),
    )
    .unwrap();
    wrapt_app::modules::crm::service(p)
        .create_person(&system, person)
        .await
        .unwrap()
        .key
}

/// Tom may see personal data, and owns a draft campaign.
async fn setup(api: &Api) -> String {
    use wrapt_core::principal::{DataClass, Role};
    use wrapt_identity::GrantTarget;
    let cx = crate::support::session_cx(&api.t, crate::support::MAYA, Role::Admin, 0);
    api.t
        .app
        .platform
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(crate::support::TOM),
            DataClass::CrmPii,
            "test grant",
            None,
        )
        .await
        .unwrap();
    let r = api
        .create(
            &api.tom,
            json!({"name": "Summit", "type": "webinar", "slug": "summit",
                "start": "2026-11-10", "end": "2026-12-10", "channels": ["linkedin"]}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    r.body["key"].as_str().unwrap().to_owned()
}

async fn import(api: &Api, key: &str, csv: &str) -> Value {
    let r = api
        .send(
            &api.tom,
            "POST",
            key,
            "/attendees:import",
            &[],
            Some(json!({"csv": csv, "source_label": "Autumn summit"})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body
}

#[tokio::test]
async fn only_an_exact_email_links_a_normalised_match_is_a_suggestion() {
    let api = Api::new().await;
    let key = setup(&api).await;
    crm_person(&api, "Alex Example", "alex@company.example").await;
    let out = import(
        &api,
        &key,
        "email,name\nalex+event@company.example,Alex\nALEX@company.example,Alex Again\n",
    )
    .await;
    let linked: Vec<u64> = out["linked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["row"].as_u64().unwrap())
        .collect();
    let suggested: Vec<u64> = out["suggested"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["row"].as_u64().unwrap())
        .collect();
    // Row 3 is the address as the CRM holds it (case aside); row 2 is only alike. Row 1 is the
    // header.
    assert_eq!((linked, suggested), (vec![3], vec![2]), "{out}");
}

#[tokio::test]
async fn an_erased_address_is_counted_as_erased_not_suggested() {
    let api = Api::new().await;
    let key = setup(&api).await;
    let erasure_key: Vec<u8> = sqlx::query_scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, now())")
        .bind(wrapt_crm::matching::erased::key_hash(
            &erasure_key,
            "gone@elsewhere.example",
        ))
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let out = import(&api, &key, "email,name\ngone@elsewhere.example,Gone\n").await;
    assert_eq!(out["erased"], 1, "{out}");
    assert!(out["suggested"].as_array().unwrap().is_empty(), "{out}");
    assert!(out["linked"].as_array().unwrap().is_empty(), "{out}");
}

#[tokio::test]
async fn an_address_the_crm_refuses_is_that_rows_invalid_outcome() {
    let api = Api::new().await;
    let key = setup(&api).await;
    crm_person(&api, "Jonas Example", "jonas@leads.example").await;
    let long = "a".repeat(65);
    let csv = format!("email,name\n{long}@leads.example,Too Long\njonas@leads.example,Jonas\n");
    let out = import(&api, &key, &csv).await;
    assert_eq!(out["invalid"][0]["row"], 2, "{out}");
    assert_eq!(out["invalid"][0]["reason"], "bad_email", "{out}");
    assert_eq!(out["linked"][0]["row"], 3, "{out}");
}
