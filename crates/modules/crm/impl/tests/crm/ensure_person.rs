//! `ensure_person`: the find-or-create of Campaigns partners (CM4 P1, plan A1).

use serde_json::{Value, json};
use wrapt_crm_api::{CrmError, EnsurePerson, EnsuredPerson, Origin};

use crate::support::{Fx, cmd, member, pii_admin, pii_member};

fn ensure(body: Value) -> EnsurePerson {
    cmd(body)
}

async fn ok(fx: &Fx, body: Value) -> EnsuredPerson {
    fx.service
        .ensure_person(&fx.cx(pii_member(1)), ensure(body))
        .await
        .unwrap()
}

#[tokio::test]
async fn the_same_email_twice_returns_the_same_person() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example"}),
    )
    .await;
    assert!(a.created);
    let b = ok(
        &fx,
        json!({"full_name": "Other Name", "email": "rae@partner.example"}),
    )
    .await;
    assert!(!b.created);
    assert_eq!(a.person.key, b.person.key);
    assert_eq!(fx.count("person").await, 1);
    assert_eq!(fx.events("crm.person.created").await.len(), 1);
}

#[tokio::test]
async fn normalised_variants_match_and_other_emails_create() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example"}),
    )
    .await;
    let b = ok(
        &fx,
        json!({"full_name": "Rae", "email": "  RAE@Partner.Example "}),
    )
    .await;
    assert!(!b.created);
    assert_eq!(a.person.key, b.person.key);
    let c = ok(
        &fx,
        json!({"full_name": "Sam Example", "email": "sam@partner.example"}),
    )
    .await;
    assert!(c.created);
    assert_ne!(a.person.key, c.person.key);
}

#[tokio::test]
async fn without_an_email_it_always_creates_and_a_request_key_makes_a_retry_safe() {
    let fx = Fx::new().await;
    let a = ok(&fx, json!({"full_name": "Kim Example"})).await;
    let b = ok(&fx, json!({"full_name": "Kim Example"})).await;
    assert!(a.created && b.created);
    assert_ne!(a.person.key, b.person.key);

    let c = ok(
        &fx,
        json!({"full_name": "Lee Example", "request_key": "k1"}),
    )
    .await;
    let d = ok(
        &fx,
        json!({"full_name": "Lee Example", "request_key": "k1"}),
    )
    .await;
    assert!(c.created && !d.created);
    assert_eq!(c.person.key, d.person.key);
    let e = ok(
        &fx,
        json!({"full_name": "Lee Example", "request_key": "k2"}),
    )
    .await;
    assert!(e.created);
    assert_eq!(fx.count("person").await, 4);
    assert_eq!(fx.events("crm.person.created").await.len(), 4);
}

#[tokio::test]
async fn a_request_key_retry_with_an_email_returns_the_same_person() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae", "email": "rae@partner.example", "request_key": "k"}),
    )
    .await;
    let b = ok(
        &fx,
        json!({"full_name": "Rae", "email": "rae@partner.example", "request_key": "k"}),
    )
    .await;
    assert!(a.created && !b.created);
    assert_eq!(a.person.key, b.person.key);
}

#[tokio::test]
async fn a_created_person_has_origin_manual_and_no_company_is_created() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example",
               "linkedin_url": "https://www.linkedin.example/in/rae"}),
    )
    .await;
    assert_eq!(a.person.origin, Origin::Manual);
    assert_eq!(
        a.person.linkedin_url.as_deref(),
        Some("https://www.linkedin.example/in/rae")
    );
    assert_eq!(fx.count("company").await, 0);
    let origin: String = fx.scalar("SELECT origin FROM crm.person").await;
    assert_eq!(origin, "manual");
}

#[tokio::test]
async fn an_erased_address_is_refused_without_creating_or_emitting() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example"}),
    )
    .await;
    let p = wrapt_crm::privacy(fx.deps.clone());
    p.erase(
        &fx.system_cx(),
        &wrapt_crm_api::SubjectIdentifiers {
            emails: Vec::new(),
            person_refs: vec![a.person.key.clone()],
        },
        wrapt_crm_api::EraseMode::Delete,
    )
    .await
    .unwrap();
    let before = fx.count("person").await;
    let events = fx.events("crm.person.created").await.len();
    let err = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            ensure(json!({"full_name": "Rae Again", "email": "RAE@partner.example"})),
        )
        .await
        .unwrap_err();
    let CrmError::Invalid(errors) = err else {
        panic!("expected Invalid, got {err:?}")
    };
    assert_eq!(errors[0].pointer, "/email");
    assert_eq!(errors[0].code, "erased");
    assert_eq!(fx.count("person").await, before);
    assert_eq!(fx.events("crm.person.created").await.len(), events);
}

#[tokio::test]
async fn a_merged_person_resolves_to_the_survivor() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example", "request_key": "k"}),
    )
    .await;
    let b = ok(
        &fx,
        json!({"full_name": "Rae E.", "email": "rae2@partner.example"}),
    )
    .await;
    fx.service
        .merge_person(
            &fx.cx(pii_admin(1)),
            &a.person.key,
            cmd(json!({"into": b.person.key})),
            None,
        )
        .await
        .unwrap();
    for body in [
        json!({"full_name": "x", "email": "rae@partner.example"}),
        json!({"full_name": "x", "request_key": "k"}),
    ] {
        let r = ok(&fx, body).await;
        assert!(!r.created);
        assert_eq!(r.person.key, b.person.key);
    }
}

#[tokio::test]
async fn contact_details_need_the_pii_class() {
    let fx = Fx::new().await;
    let err = fx
        .service
        .ensure_person(
            &fx.cx(member(1)),
            ensure(json!({"full_name": "Rae", "email": "rae@partner.example"})),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CrmError::Forbidden), "{err:?}");
    assert_eq!(fx.count("person").await, 0);
    let r = fx
        .service
        .ensure_person(
            &fx.cx(member(1)),
            ensure(json!({"full_name": "No Contact"})),
        )
        .await
        .unwrap();
    assert!(r.created);
}

#[tokio::test]
async fn a_request_key_never_returns_an_erased_person() {
    let fx = Fx::new().await;
    let a = ok(
        &fx,
        json!({"full_name": "Rae Example", "request_key": "k-erase"}),
    )
    .await;
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &wrapt_crm_api::SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec![a.person.key.clone()],
            },
            wrapt_crm_api::EraseMode::Delete,
        )
        .await
        .unwrap();
    let before = fx.count("person").await;
    let err = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            ensure(json!({"full_name": "Rae Example", "request_key": "k-erase"})),
        )
        .await
        .unwrap_err();
    let CrmError::Invalid(errors) = err else {
        panic!("expected Invalid, got {err:?}")
    };
    assert_eq!(errors[0].code, "erased");
    assert_eq!(fx.count("person").await, before);
}

/// PJ8a: `ensure_person` retries a collision on the per-project email unique (and still on the old
/// global primary key name of a database not yet contracted).
async fn ensure_retries_a_collision_on(constraint: &str) {
    let fx = Fx::new().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE SEQUENCE crm.ensure_attempt; GRANT USAGE, SELECT ON SEQUENCE crm.ensure_attempt TO harness_crm;
         CREATE FUNCTION crm.ensure_fail() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF nextval('crm.ensure_attempt') = 1 THEN RAISE unique_violation USING CONSTRAINT='{constraint}'; END IF;
            RETURN NEW; END $$;
         CREATE TRIGGER ensure_fail BEFORE INSERT ON crm.person_email
            FOR EACH ROW EXECUTE FUNCTION crm.ensure_fail();"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let made = ok(
        &fx,
        json!({"full_name": "Rae Example", "email": "rae@partner.example"}),
    )
    .await;
    assert!(made.created);
    assert_eq!(fx.count("person").await, 1);
}

#[tokio::test]
async fn a_collision_on_the_per_project_email_unique_is_retried() {
    ensure_retries_a_collision_on("person_email_project_email_key").await;
}

#[tokio::test]
async fn a_collision_on_the_old_global_email_key_is_still_retried() {
    ensure_retries_a_collision_on("person_email_pkey").await;
}
