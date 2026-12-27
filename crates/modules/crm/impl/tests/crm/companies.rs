//! Companies and domains on real Postgres, with no HTTP bypasses (CC4 B2, D4).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CompanyStatus, CrmError, Relationship, StageKind};

use crate::support::{Fx, admin, cmd, guest, member, user};

fn pointer(e: CrmError, expected: &str) {
    let CrmError::Invalid(errors) = e else {
        panic!("expected field errors, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

async fn titles(fx: &Fx, key_like: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM graph.entity WHERE prefix || '-' || number = $1")
        .bind(key_like)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn create_makes_the_company_its_domains_and_its_inbound_deal_in_one_transaction() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let company = fx
        .service
        .create_company(
            &cx,
            cmd(json!({
                "name": "  Kestrel Robotics ",
                "website": "https://www.kestrel-robotics.example/about",
                "domains": ["kestrel.example"],
                "source": "Conference",
                "deal": {}
            })),
        )
        .await
        .unwrap();
    assert_eq!(company.key, "C-1");
    assert_eq!(company.reference, "C-1");
    assert_eq!(company.url, "/crm/companies/C-1");
    assert_eq!(company.version, Version::INITIAL);
    assert_eq!(company.name, "Kestrel Robotics");
    assert_eq!(company.status, CompanyStatus::Active);
    assert_eq!(company.created_by.user_id, user(1));
    assert_eq!(
        company.website.as_deref(),
        Some("https://www.kestrel-robotics.example/about")
    );
    let domains: Vec<_> = company
        .domains
        .iter()
        .map(|d| (d.domain.as_str(), d.is_primary, d.source.as_str()))
        .collect();
    assert_eq!(
        domains,
        [
            ("kestrel-robotics.example", true, "website"),
            ("kestrel.example", false, "manual")
        ]
    );
    // The deal is in Inbound, open, and makes the effective relationship a prospect.
    let deal = company.deal.as_ref().unwrap();
    assert_eq!(deal.key, "D-1");
    assert_eq!(deal.stage, "inbound");
    assert_eq!(deal.stage_kind, StageKind::Open);
    assert_eq!(deal.company.key, "C-1");
    assert_eq!(company.relationship, Some(Relationship::Prospect));
    assert_eq!(company.deals.len(), 1);
    assert_eq!(fx.count("company").await, 1);
    assert_eq!(fx.count("deal").await, 1);
    assert_eq!(titles(&fx, "C-1").await, ["Kestrel Robotics"]);
    assert_eq!(titles(&fx, "D-1").await, ["Kestrel Robotics"]);
    assert_eq!(fx.events("crm.company.created").await.len(), 1);
    assert_eq!(fx.events("crm.deal.created").await.len(), 1);
    // Reads agree with the create.
    assert_eq!(fx.service.company(&cx, "C-1").await.unwrap(), company);
    assert_eq!(
        fx.service
            .company(&cx, &company.id.to_string())
            .await
            .unwrap()
            .key,
        "C-1"
    );
}

#[tokio::test]
async fn create_without_a_deal_has_no_relationship_and_a_failing_deal_rolls_everything_back() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let company = fx
        .service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI"})))
        .await
        .unwrap();
    assert!(company.deal.is_none());
    assert!(company.deals.is_empty());
    assert_eq!(company.relationship, None);
    assert!(company.domains.is_empty());
    // A deal in a stage that does not exist rolls the whole create back.
    let before = fx.count("company").await;
    let e = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Driftwood CMS", "domains": ["driftwood.example"], "deal": {"stage": "nowhere"}})),
        )
        .await
        .unwrap_err();
    pointer(e, "/stage");
    assert_eq!(fx.count("company").await, before);
    assert_eq!(fx.count("company_domain").await, 0);
}

#[tokio::test]
async fn a_domain_held_by_another_company_is_a_conflict_that_names_it_also_through_the_website() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap();
    for input in [
        json!({"name": "Other", "domains": ["mail.kestrel-robotics.example"]}),
        json!({"name": "Other", "website": "https://www.kestrel-robotics.example"}),
        json!({"name": "Other", "domains": ["free.example", "KESTREL-ROBOTICS.example"]}),
    ] {
        let e = fx
            .service
            .create_company(&cx, cmd(input))
            .await
            .unwrap_err();
        assert_eq!(
            e,
            CrmError::Conflict {
                existing: Some("C-1".into())
            }
        );
    }
    assert_eq!(fx.count("company").await, 1);
    // A trashed holder still holds the domain but is not named.
    fx.service.delete_company(&cx, "C-1", None).await.unwrap();
    let e = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Other", "website": "kestrel-robotics.example"})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CrmError::Conflict { existing: None });
}

#[tokio::test]
async fn the_website_rule_and_the_name_rule_are_422_with_pointers() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for website in [
        "ftp://x.example",
        "not a website",
        "localhost",
        "javascript:alert(1)",
    ] {
        let e = fx
            .service
            .create_company(&cx, cmd(json!({"name": "X", "website": website})))
            .await
            .unwrap_err();
        pointer(e, "/website");
    }
    for name in ["", "   ", &"n".repeat(201)] {
        let e = fx
            .service
            .create_company(&cx, cmd(json!({"name": name})))
            .await
            .unwrap_err();
        pointer(e, "/name");
    }
    let e = fx
        .service
        .create_company(&cx, cmd(json!({"name": "X", "domains": ["nodot"]})))
        .await
        .unwrap_err();
    pointer(e, "/domains/0");
    let e = fx
        .service
        .create_company(&cx, cmd(json!({"name": "X", "owner_id": user(77)})))
        .await
        .unwrap_err();
    pointer(e, "/owner_id");
    assert_eq!(fx.count("company").await, 0);
}

#[tokio::test]
async fn a_website_patch_adds_a_domain_only_to_a_company_that_has_none() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let bare = fx
        .service
        .create_company(&cx, cmd(json!({"name": "Bare"})))
        .await
        .unwrap();
    let updated = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"website": "bare.example"})),
            Some(bare.version),
        )
        .await
        .unwrap();
    assert_eq!(updated.website.as_deref(), Some("https://bare.example"));
    assert_eq!(updated.domains.len(), 1);
    assert_eq!(updated.domains[0].domain, "bare.example");
    assert!(updated.domains[0].is_primary);
    // With a domain already present a new website leaves the domains alone.
    let again = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"website": "https://other.example"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.domains.len(), 1);
    // A domain another company holds is a conflict.
    fx.service
        .create_company(&cx, cmd(json!({"name": "Second"})))
        .await
        .unwrap();
    let e = fx
        .service
        .update_company(&cx, "C-2", cmd(json!({"website": "bare.example"})), None)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        CrmError::Conflict {
            existing: Some("C-1".into())
        }
    );
    let e = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"website": "ftp://x.example"})), None)
        .await
        .unwrap_err();
    pointer(e, "/website");
}

#[tokio::test]
async fn hidden_and_active_and_the_hand_set_relationship() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Quillstack", "deal": {}})))
        .await
        .unwrap();
    let hidden = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"status": "hidden"})), None)
        .await
        .unwrap();
    assert_eq!(hidden.status, CompanyStatus::Hidden);
    assert_eq!(hidden.version.get(), 2);
    assert_eq!(fx.events("crm.company.hidden").await.len(), 1);
    // The deal knows its company is hidden.
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.company_status, CompanyStatus::Hidden);
    let active = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"status": "active"})), None)
        .await
        .unwrap();
    assert_eq!(active.status, CompanyStatus::Active);
    assert_eq!(fx.events("crm.company.hidden").await.len(), 1);
    // `merged` is Phase 4.
    let e = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"status": "merged"})), None)
        .await
        .unwrap_err();
    pointer(e, "/status");
    // The hand-set value wins over the derived prospect; clearing it brings the derivation back.
    let customer = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"relationship": "customer"})), None)
        .await
        .unwrap();
    assert_eq!(customer.relationship, Some(Relationship::Customer));
    let cleared = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"relationship": null})), None)
        .await
        .unwrap();
    assert_eq!(cleared.relationship, Some(Relationship::Prospect));
    // A no-op patch does not bump the version or emit an event.
    let events = fx.events("crm.company.updated").await.len();
    let same = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"name": "Quillstack"})), None)
        .await
        .unwrap();
    assert_eq!(same.version, cleared.version);
    assert_eq!(fx.events("crm.company.updated").await.len(), events);
}

#[tokio::test]
async fn a_rename_updates_the_graph_titles_of_company_and_deal_and_the_open_deal_gets_an_update() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Halcyon Pay", "deal": {}})))
        .await
        .unwrap();
    let deal_before = fx.service.deal(&cx, "D-1").await.unwrap();
    fx.service
        .update_company(&cx, "C-1", cmd(json!({"name": "Halcyon Payments"})), None)
        .await
        .unwrap();
    assert_eq!(titles(&fx, "C-1").await, ["Halcyon Payments"]);
    assert_eq!(titles(&fx, "D-1").await, ["Halcyon Payments"]);
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.company.name, "Halcyon Payments");
    assert_eq!(deal.version.get(), deal_before.version.get() + 1);
    let updates = fx.events("crm.deal.updated").await;
    assert_eq!(updates.len(), 1);
    let payload: Value = sqlx::Row::get(&updates[0], "payload");
    assert_eq!(
        payload["changes"]["company_name"]["to"],
        json!("Halcyon Payments")
    );
}

#[tokio::test]
async fn delete_is_for_the_creator_or_an_administrator_and_restore_has_a_thirty_day_window() {
    let fx = Fx::new().await;
    let maya = fx.cx(member(1));
    fx.service
        .create_company(&maya, cmd(json!({"name": "Larkspur Bank", "deal": {}})))
        .await
        .unwrap();
    // Another member may read and write but not delete; an agent never deletes.
    let tom = fx.cx(member(2));
    assert_eq!(
        fx.service
            .delete_company(&tom, "C-1", None)
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    let agent = fx.agent_cx(AgentKind::Thread, true);
    assert_eq!(
        fx.service
            .delete_company(&agent, "C-1", Some(Version::INITIAL))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    fx.service.delete_company(&maya, "C-1", None).await.unwrap();
    assert_eq!(
        fx.service.company(&maya, "C-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service.deal(&maya, "D-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(fx.events("crm.company.deleted").await.len(), 1);
    assert_eq!(fx.events("crm.deal.deleted").await.len(), 1);
    // Deleting twice finds nothing; a non-creator member cannot restore, an administrator can.
    assert_eq!(
        fx.service
            .delete_company(&maya, "C-1", None)
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service.restore_company(&tom, "C-1").await.unwrap_err(),
        CrmError::Forbidden
    );
    fx.clock.advance(jiff::SignedDuration::from_hours(29 * 24));
    let restored = fx
        .service
        .restore_company(&fx.cx(admin(2)), "C-1")
        .await
        .unwrap();
    assert_eq!(restored.name, "Larkspur Bank");
    assert!(restored.deleted_at.is_none());
    assert_eq!(restored.deal.as_ref().unwrap().key, "D-1");
    assert_eq!(fx.events("crm.company.restored").await.len(), 1);
    assert_eq!(fx.events("crm.deal.restored").await.len(), 1);
    // Past thirty days it is gone.
    fx.service.delete_company(&maya, "C-1", None).await.unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(31 * 24));
    assert_eq!(
        fx.service.restore_company(&maya, "C-1").await.unwrap_err(),
        CrmError::NotFound
    );
}

#[tokio::test]
async fn a_stale_version_conflicts_and_an_agent_must_name_the_version_it_overwrites() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx
        .service
        .create_company(&cx, cmd(json!({"name": "Mosaic Retail"})))
        .await
        .unwrap();
    let updated = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"source": "Referral"})),
            Some(c.version),
        )
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .update_company(&cx, "C-1", cmd(json!({"source": "Web"})), Some(c.version))
            .await
            .unwrap_err(),
        CrmError::VersionConflict {
            current: updated.version
        }
    );
    let agent = fx.agent_cx(AgentKind::Thread, true);
    assert_eq!(
        fx.service
            .update_company(&agent, "C-1", cmd(json!({"source": "Agent"})), None)
            .await
            .unwrap_err(),
        CrmError::PreconditionRequired
    );
    let by_agent = fx
        .service
        .update_company(
            &agent,
            "C-1",
            cmd(json!({"source": "Agent"})),
            Some(updated.version),
        )
        .await
        .unwrap();
    assert_eq!(by_agent.source.as_deref(), Some("Agent"));
    // A grant that is not direct is not allowed to write here until the review gate exists.
    let review = fx.agent_cx(AgentKind::Thread, false);
    assert_eq!(
        fx.service
            .update_company(
                &review,
                "C-1",
                cmd(json!({"source": "X"})),
                Some(by_agent.version)
            )
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
}

#[tokio::test]
async fn support_channels_are_validated_only_while_use_cases_include_support() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Fernhill Studio"})))
        .await
        .unwrap();
    // Hidden: a value of the wrong type is kept and not validated.
    let hidden = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"custom": {"use_cases": ["Operations"], "support_channels": "not a list"}})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hidden.custom["support_channels"], json!("not a list"));
    // Visible: now it is validated.
    let e = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"custom": {"use_cases": ["Operations", "Support"]}})),
            None,
        )
        .await
        .unwrap_err();
    pointer(e, "/custom/support_channels");
    let ok = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(
                json!({"custom": {"use_cases": ["Support"], "support_channels": ["Email", "Fax"]}}),
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ok.custom["support_channels"], json!(["Email", "Fax"]));
    // Unknown keys and wrong types are refused; null removes a value.
    let e = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"nonsense": 1}})), None)
        .await
        .unwrap_err();
    pointer(e, "/custom/nonsense");
    let e = fx
        .service
        .update_company(&cx, "C-1", cmd(json!({"custom": {"seats": "many"}})), None)
        .await
        .unwrap_err();
    pointer(e, "/custom/seats");
    let removed = fx
        .service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"custom": {"support_channels": null}})),
            None,
        )
        .await
        .unwrap();
    assert!(removed.custom.get("support_channels").is_none());
}

#[tokio::test]
async fn domains_are_added_made_primary_and_removed_but_a_company_keeps_one() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let c = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Pinecrest Games", "website": "pinecrest.example"})),
        )
        .await
        .unwrap();
    let c = fx
        .service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "https://www.pinecrest-games.example/x"})),
            Some(c.version),
        )
        .await
        .unwrap();
    let names: Vec<_> = c
        .domains
        .iter()
        .map(|d| (d.domain.as_str(), d.is_primary))
        .collect();
    assert_eq!(
        names,
        [
            ("pinecrest.example", true),
            ("pinecrest-games.example", false)
        ]
    );
    let c = fx
        .service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "pinecrest-games.example", "primary": true})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(c.domains[0].domain, "pinecrest-games.example");
    assert!(c.domains[0].is_primary);
    assert_eq!(c.domains.iter().filter(|d| d.is_primary).count(), 1);
    // Removing the primary promotes the other; the last one cannot go.
    let c = fx
        .service
        .remove_domain(&cx, "C-1", "pinecrest-games.example", None)
        .await
        .unwrap();
    assert_eq!(c.domains.len(), 1);
    assert_eq!(c.domains[0].domain, "pinecrest.example");
    assert!(c.domains[0].is_primary);
    let e = fx
        .service
        .remove_domain(&cx, "C-1", "pinecrest.example", None)
        .await
        .unwrap_err();
    pointer(e, "/domain");
    assert_eq!(
        fx.service
            .remove_domain(&cx, "C-1", "unknown.example", None)
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(fx.events("crm.company.domain_added").await.len(), 2);
    assert_eq!(fx.events("crm.company.domain_removed").await.len(), 1);
    // Another company's domain conflicts.
    fx.service
        .create_company(&cx, cmd(json!({"name": "Other"})))
        .await
        .unwrap();
    assert_eq!(
        fx.service
            .add_domain(
                &cx,
                "C-2",
                cmd(json!({"domain": "pinecrest.example"})),
                None
            )
            .await
            .unwrap_err(),
        CrmError::Conflict {
            existing: Some("C-1".into())
        }
    );
}

#[tokio::test]
async fn guests_and_unscoped_pats_see_and_write_nothing() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Orbital Freight"})))
        .await
        .unwrap();
    let g = fx.cx(guest(3));
    assert_eq!(
        fx.service.company(&g, "C-1").await.unwrap_err(),
        CrmError::NotFound
    );
    assert_eq!(
        fx.service
            .create_company(&g, cmd(json!({"name": "Nope"})))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    assert_eq!(
        fx.service
            .update_company(&g, "C-1", cmd(json!({"source": "x"})), None)
            .await
            .unwrap_err(),
        CrmError::NotFound
    );
    // Keys must be the canonical spelling.
    for key in ["c-1", "C-01", "T-1", "C-", "1", "C-1 "] {
        assert_eq!(
            fx.service.company(&cx, key).await.unwrap_err(),
            CrmError::NotFound,
            "{key}"
        );
    }
}

#[tokio::test]
async fn a_write_on_a_row_made_unreadable_while_waiting_for_its_lock_is_not_found() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Northwind Logistics"})))
        .await
        .unwrap();
    // A competing transaction restricts the company and holds the row.
    let mut hold = fx.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE number = 1")
        .bind(Uuid::now_v7())
        .execute(&mut *hold)
        .await
        .unwrap();
    let service = fx.service.clone();
    let writer = tokio::spawn({
        let cx = fx.cx(member(2));
        async move {
            service
                .update_company(&cx, "C-1", cmd(json!({"source": "late"})), None)
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    hold.commit().await.unwrap();
    assert_eq!(writer.await.unwrap().unwrap_err(), CrmError::NotFound);
    let source: Option<String> = fx
        .scalar("SELECT source FROM crm.company WHERE number = 1")
        .await;
    assert_eq!(source, None);
}

#[tokio::test]
async fn every_method_answers_disabled_while_the_module_is_off() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    // On: every method of the contract is built.
    assert!(fx.service.suggestions(&cx).await.unwrap().is_empty());
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.gate(false).await;
    assert_eq!(
        fx.service
            .board(&cx, "sales", None, None)
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.suggestions(&cx).await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service
            .signals(&cx, wrapt_crm_api::SignalQuery::default())
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service
            .signal_count(&cx, wrapt_crm_api::SignalState::New, None)
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service
            .acknowledge_signal(&cx, uuid::Uuid::now_v7())
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.company_revenue(&cx, "C-1").await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.pipelines(&cx).await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.company(&cx, "C-1").await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service
            .create_company(&cx, cmd(json!({"name": "Nope"})))
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.deal(&cx, "D-1").await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service.person(&cx, "P-1").await.unwrap_err(),
        CrmError::Disabled
    );
    assert_eq!(
        fx.service
            .resolve_company(&cx, "kestrel-robotics.example")
            .await
            .unwrap_err(),
        CrmError::Disabled
    );
    fx.gate(true).await;
    assert_eq!(
        fx.service.company(&cx, "C-1").await.unwrap().name,
        "Kestrel Robotics"
    );
}

/// PJ8a: a domain taken between the check and the insert is refused by the per-project unique
/// index (the global primary key is gone), and the writer still answers with a conflict, not a
/// store failure. A trigger plays the concurrent writer: it inserts the same domain for another
/// company just before the real row.
#[tokio::test]
async fn a_domain_taken_in_the_same_project_between_check_and_insert_is_still_a_conflict() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Holder", "domains": ["holder.example"]})),
        )
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION crm.race_domain() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF NEW.domain = 'race.example' AND pg_trigger_depth() = 1 THEN
                INSERT INTO crm.company_domain (domain, company_id, source, project_id)
                SELECT NEW.domain, c.id, 'manual', NEW.project_id FROM crm.company c WHERE c.number = 1;
            END IF;
            RETURN NEW; END $$;
         CREATE TRIGGER race_domain BEFORE INSERT ON crm.company_domain
            FOR EACH ROW EXECUTE FUNCTION crm.race_domain();",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let e = fx
        .service
        .create_company(
            &cx,
            cmd(json!({"name": "Racer", "domains": ["race.example"]})),
        )
        .await
        .unwrap_err();
    assert!(matches!(e, CrmError::Conflict { .. }), "{e:?}");
    assert_eq!(fx.count("company").await, 1);
}

/// PJ8a: the same domain may now sit in two projects, so the domain writers are scoped to the
/// company they edit: making a domain primary or removing it on one company leaves the other
/// project's row of the same domain untouched.
#[tokio::test]
async fn domain_edits_leave_the_same_domain_in_another_project_alone() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Alpha", "domains": ["alpha.example", "shared.example"]})),
        )
        .await
        .unwrap();
    fx.service
        .create_company(
            &cx,
            cmd(json!({"name": "Beta", "domains": ["beta.example"]})),
        )
        .await
        .unwrap();
    let other = Uuid::from_u128(0xb8);
    let admin = fx.test.admin();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'pj8a-other', 'Other')")
        .bind(other)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company_domain SET project_id = $1 WHERE domain = 'beta.example'")
        .bind(other)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("UPDATE crm.company SET project_id = $1 WHERE number = 2")
        .bind(other)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
         SELECT 'shared.example', id, false, 'test', now(), $1 FROM crm.company WHERE number = 2",
    )
    .bind(other)
    .execute(admin)
    .await
    .unwrap();
    let beta = || async {
        sqlx::query_as::<_, (String, bool)>(
            "SELECT domain, is_primary FROM crm.company_domain \
             WHERE company_id = (SELECT id FROM crm.company WHERE number = 2) ORDER BY domain",
        )
        .fetch_all(admin)
        .await
        .unwrap()
    };
    let before = beta().await;
    assert_eq!(
        before,
        [
            ("beta.example".to_owned(), true),
            ("shared.example".to_owned(), false)
        ]
    );
    // Make it primary on Alpha, then remove it (the primary) from Alpha.
    fx.service
        .add_domain(
            &cx,
            "C-1",
            cmd(json!({"domain": "shared.example", "primary": true})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(beta().await, before);
    fx.service
        .remove_domain(&cx, "C-1", "shared.example", None)
        .await
        .unwrap();
    assert_eq!(beta().await, before);
}
