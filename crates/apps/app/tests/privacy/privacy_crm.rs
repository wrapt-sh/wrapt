//! The CRM's C15 handler through the composed app (SV7 G8): find, export (with the `crm.pii`
//! class on every row), erase (a tombstone, the second run reports nothing), the empty subject,
//! and the system-only rule. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::privacy::PrivacyApi;
use support::{MAYA, body_json, send, session_cx};
use wrapt_core::principal::{DataClass, Role};
use wrapt_core::time::Clock;
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    RowVisibility, SubjectIdentifiers, SubjectKind,
};

const EMAIL: &str = "juno.park@client.example";

fn subject(email: &str) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec![email.to_owned()];
    s
}

fn system(p: &PrivacyApi) -> PrivacyCtx {
    let clock: Arc<dyn Clock> = p.t().clock.clone();
    PrivacyCtx::system("crm", clock, LegalHolds::empty(), None)
}

async fn handler(p: &PrivacyApi) -> Arc<dyn PrivacyHandler> {
    p.t()
        .app
        .platform
        .privacy
        .registry()
        .unwrap()
        .handler("crm")
        .expect("the CRM registers a privacy handler")
}

/// Juno Park as a CRM person with one email address, created through the REST API.
async fn juno(p: &PrivacyApi) {
    // Personal fields need the `crm.pii` grant.
    p.t()
        .app
        .platform
        .identity
        .grant_data_class(
            &session_cx(p.t(), MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let response = send(
        &p.api.app,
        p.api.maya.request(
            "POST",
            "/api/v1/people",
            Some(json!({"full_name": "Juno Park", "emails": [{"email": EMAIL}], "phone": "+1 555 010 4242"})),
        ),
        None,
    )
    .await;
    let status = response.status().as_u16();
    let body = body_json(response).await;
    assert_eq!(status, 201, "{body}");
}

#[tokio::test]
async fn the_crm_handler_finds_exports_and_erases_a_person() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    let h = handler(&p).await;
    assert_eq!(h.module(), "crm");
    let cx = system(&p);
    let s = subject("Juno.Park@client.example");

    // Find: the person and the address, grouped by store.
    let found = h.find(&cx, &s).await.unwrap();
    let count = |store: &str| found.iter().find(|f| f.store == store).map(|f| f.count);
    assert_eq!(count("crm.person"), Some(1), "{found:?}");
    assert_eq!(count("crm.person_email"), Some(1), "{found:?}");
    assert!(found.iter().all(|f| f.relation == "person" && f.count > 0));

    // Export: a `crm.person` section whose rows need the `crm.pii` class.
    let export = h.export(&cx, &s).await.unwrap();
    assert_eq!(export.module, "crm");
    let person = export
        .sections
        .iter()
        .find(|s| s.store == "crm.person")
        .expect("a crm.person section");
    assert_eq!(person.rows.len(), 1);
    assert_eq!(person.rows[0].data["full_name"], "Juno Park");
    for section in &export.sections {
        for row in &section.rows {
            let acl = row.acl.as_ref().expect("every CRM row carries an ACL");
            assert_eq!(acl.visibility, RowVisibility::Org);
            assert!(acl.principals.is_empty());
            assert_eq!(acl.data_classes, [DataClass::CrmPii], "{}", section.store);
        }
    }

    // Erase: the person is pseudonymized (a tombstone), the address deleted.
    let report = h.erase(&cx, &s, EraseMode::Pseudonymize).await.unwrap();
    let did = |store: &str, action: EraseAction| {
        report
            .entries
            .iter()
            .find(|e| e.store == store && e.action == action)
            .map(|e| e.count)
    };
    assert_eq!(
        did("crm.person", EraseAction::Pseudonymized),
        Some(1),
        "{report:?}"
    );
    assert_eq!(
        did("crm.person_email", EraseAction::Deleted),
        Some(1),
        "{report:?}"
    );
    // Nothing of Juno's is left to find or to erase.
    assert!(h.find(&cx, &s).await.unwrap().is_empty());
    let again = h.erase(&cx, &s, EraseMode::Delete).await.unwrap();
    assert!(again.entries.is_empty(), "{again:?}");
    let name: Option<String> = sqlx::query_scalar("SELECT full_name FROM crm.person")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(name, None);
}

#[tokio::test]
async fn an_empty_subject_touches_nothing_and_expire_erases_nothing() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    let h = handler(&p).await;
    let cx = system(&p);
    let nobody = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    assert!(h.find(&cx, &nobody).await.unwrap().is_empty());
    assert!(h.export(&cx, &nobody).await.unwrap().sections.is_empty());
    let report = h.erase(&cx, &nobody, EraseMode::Delete).await.unwrap();
    assert!(report.entries.is_empty());
    // A person who is not Juno's is untouched.
    let other = h
        .erase(&cx, &subject("nobody@client.example"), EraseMode::Delete)
        .await
        .unwrap();
    assert!(other.entries.is_empty(), "{other:?}");
    let cutoffs = Cutoffs {
        now: p.t().clock.now(),
        before: Default::default(),
        holds: LegalHolds::empty(),
    };
    let expired = h.expire(&cx, &cutoffs).await.unwrap();
    assert!(expired.entries.is_empty());
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.person WHERE status = 'active'")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(kept, 1);
}

#[tokio::test]
async fn only_the_system_may_call_the_crm_handler() {
    let p = PrivacyApi::new().await;
    juno(&p).await;
    let h = handler(&p).await;
    let member = PrivacyCtx {
        ctx: session_cx(p.t(), MAYA, Role::Admin, 60),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(EMAIL);
    assert_eq!(h.find(&member, &s).await, Err(PrivacyError::Forbidden));
    assert!(matches!(
        h.export(&member, &s).await,
        Err(PrivacyError::Forbidden)
    ));
    assert!(matches!(
        h.erase(&member, &s, EraseMode::Delete).await,
        Err(PrivacyError::Forbidden)
    ));
    let cutoffs = Cutoffs {
        now: p.t().clock.now(),
        before: Default::default(),
        holds: LegalHolds::empty(),
    };
    assert!(matches!(
        h.expire(&member, &cutoffs).await,
        Err(PrivacyError::Forbidden)
    ));
    // Nothing was erased.
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.person WHERE status = 'active'")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(kept, 1);
}
