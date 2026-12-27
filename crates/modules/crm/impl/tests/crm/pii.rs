//! Field-level `crm.pii` (CC4 B4, D7): masking on every surface, writes that need the class.

use serde_json::json;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::CrmError;

use crate::support::{Fx, admin, cmd, member, pii_admin, pii_member};

const BULLETS: &str = "\u{2022}\u{2022}\u{2022}";

async fn world(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd(json!({
                "person": {
                    "full_name": "Jonas Example",
                    "emails": [{"email": "jonas@kestrel-robotics.example"}, {"email": "j2@kestrel-robotics.example"}],
                    "phone": "+1 555 010 4242",
                    "linkedin_url": "https://www.linkedin.example/in/jonas"
                },
                "title": "CTO",
                "is_primary_contact": true
            })),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn without_the_class_every_person_and_contact_surface_is_masked() {
    let fx = Fx::new().await;
    world(&fx).await;
    for cx in [
        fx.cx(member(2)),
        fx.cx(admin(2)),
        fx.agent_cx(AgentKind::Thread, true),
        fx.agent_cx(AgentKind::LoopRun, true),
    ] {
        let person = fx.service.person(&cx, "P-1").await.unwrap();
        let emails: Vec<_> = person.emails.iter().map(|e| e.email.as_str()).collect();
        assert_eq!(
            emails,
            [
                format!("j{BULLETS}@kestrel-robotics.example"),
                format!("j{BULLETS}@kestrel-robotics.example")
            ]
        );
        assert_eq!(person.phone, Some(format!("{BULLETS}42")));
        assert_eq!(person.linkedin_url, None);
        assert!(person.pii_masked);
        assert_eq!(person.full_name.as_deref(), Some("Jonas Example"));
        let company = fx.service.company(&cx, "C-1").await.unwrap();
        assert!(company.pii_masked);
        let contact = &company.contacts[0];
        assert_eq!(
            contact.emails[0].email,
            format!("j{BULLETS}@kestrel-robotics.example")
        );
        assert_eq!(contact.phone, Some(format!("{BULLETS}42")));
        assert_eq!(contact.linkedin_url, None);
        assert!(contact.pii_masked);
        // The provenance map masks the value as well.
        let phone = &person.fields["phone"];
        assert_eq!(phone.value, json!(format!("{BULLETS}42")));
        let json =
            serde_json::to_string(&person).unwrap() + &serde_json::to_string(&company).unwrap();
        for secret in ["jonas@", "j2@", "555 010", "linkedin.example"] {
            assert!(!json.contains(secret), "{secret}");
        }
    }
}

#[tokio::test]
async fn with_the_class_values_are_clear_and_the_system_sees_everything() {
    let fx = Fx::new().await;
    world(&fx).await;
    for cx in [fx.cx(pii_member(2)), fx.cx(pii_admin(2)), fx.system_cx()] {
        let person = fx.service.person(&cx, "P-1").await.unwrap();
        assert_eq!(person.emails[0].email, "jonas@kestrel-robotics.example");
        assert_eq!(person.phone.as_deref(), Some("+1 555 010 4242"));
        assert_eq!(
            person.linkedin_url.as_deref(),
            Some("https://www.linkedin.example/in/jonas")
        );
        assert!(!person.pii_masked);
        let company = fx.service.company(&cx, "C-1").await.unwrap();
        assert!(!company.pii_masked);
        assert_eq!(
            company.contacts[0].emails[0].email,
            "jonas@kestrel-robotics.example"
        );
        assert_eq!(person.fields["phone"].value, json!("+1 555 010 4242"));
    }
}

#[tokio::test]
async fn a_person_without_contact_details_has_nothing_to_mask() {
    let fx = Fx::new().await;
    fx.service
        .create_person(&fx.cx(member(1)), cmd(json!({"full_name": "Mara Example"})))
        .await
        .unwrap();
    let p = fx.service.person(&fx.cx(member(2)), "P-1").await.unwrap();
    assert!(!p.pii_masked);
    assert!(p.emails.is_empty());
}

#[tokio::test]
async fn writing_contact_details_without_the_class_is_forbidden_and_changes_nothing() {
    let fx = Fx::new().await;
    world(&fx).await;
    let cx = fx.cx(member(2));
    for input in [
        json!({"full_name": "X", "emails": [{"email": "x@x.example"}]}),
        json!({"full_name": "X", "phone": "555 0100"}),
        json!({"full_name": "X", "linkedin_url": "https://www.linkedin.example/in/x"}),
    ] {
        assert_eq!(
            fx.service.create_person(&cx, cmd(input)).await.unwrap_err(),
            CrmError::Forbidden
        );
    }
    for patch in [
        json!({"emails": []}),
        json!({"phone": "555 0199"}),
        json!({"phone": null}),
        json!({"linkedin_url": null}),
    ] {
        assert_eq!(
            fx.service
                .update_person(&cx, "P-1", cmd(patch), None)
                .await
                .unwrap_err(),
            CrmError::Forbidden
        );
    }
    assert_eq!(
        fx.service
            .add_contact(
                &cx,
                "C-1",
                cmd(json!({"person": {"full_name": "Y", "emails": [{"email": "y@y.example"}]}})),
            )
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    assert_eq!(fx.count("person").await, 1);
    assert_eq!(fx.count("person_email").await, 2);
    // Non-PII fields stay writable without the class.
    let renamed = fx
        .service
        .update_person(
            &cx,
            "P-1",
            cmd(json!({"full_name": "Jonas B. Example"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.full_name.as_deref(), Some("Jonas B. Example"));
    assert_eq!(renamed.emails.len(), 2);
}
