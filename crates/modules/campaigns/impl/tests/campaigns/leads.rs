//! Lead links written by hand, retraction, the lead list and its union view, and the agent rules
//! for them (CM3a decisions 4 and 15).

use serde_json::json;
use sqlx::Row;
use wrapt_campaigns::ports::TouchedPerson;
use wrapt_campaigns_api::{Basis, CampaignsError, LeadModel, LeadsQuery, NewLead, RetractLead};

use crate::support::{Fx, agent_member, cmd, member};

fn evidence(text: &str) -> NewLead {
    cmd(json!({"person_key": "P-7", "evidence": {"text": text}}))
}

fn retract(person: &str, basis: &str, reason: &str) -> RetractLead {
    cmd(json!({"person_key": person, "basis": basis, "reason": reason}))
}

fn touched(key: Option<&str>, s: bool, i: bool, l: bool, n: u64) -> TouchedPerson {
    TouchedPerson {
        person_key: key.map(str::to_owned),
        converted_at: "2026-10-25T10:00:00Z".parse().unwrap(),
        first_touch_at: "2026-10-21T10:00:00Z".parse().unwrap(),
        last_touch_at: "2026-10-24T10:00:00Z".parse().unwrap(),
        touch_count: n,
        sourced: s,
        influenced: i,
        last_non_direct: l,
    }
}

#[tokio::test]
async fn a_manual_link_needs_evidence_a_known_person_and_is_unique() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx =
        fx.cx(owner
            .clone()
            .with_data_classes(wrapt_core::principal::DataClassSet::from_iter([
                wrapt_core::principal::DataClass::CrmPii,
            ])));
    let c = fx.live(&owner, "Manual links").await;
    fx.keys.person("P-7");

    let blank: NewLead = cmd(json!({"person_key": "P-7", "evidence": {"text": "  "}}));
    assert_eq!(
        fx.service.add_lead(&cx, &c.key, blank).await.unwrap_err(),
        CampaignsError::EvidenceRequired
    );
    let unknown: NewLead =
        cmd(json!({"person_key": "P-99", "evidence": {"text": "Met at a booth"}}));
    assert_eq!(
        fx.service.add_lead(&cx, &c.key, unknown).await.unwrap_err(),
        CampaignsError::UnknownPerson
    );
    let not_manual: NewLead =
        cmd(json!({"person_key": "P-7", "basis": "touch", "evidence": {"text": "x"}}));
    assert!(matches!(
        fx.service
            .add_lead(&cx, &c.key, not_manual)
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 0);

    fx.keys
        .brief("P-7", "Jane Rowan", Some(("C-3", "Orchard Labs")));
    let lead = fx
        .service
        .add_lead(&cx, &c.key, evidence("Said so on the podcast"))
        .await
        .unwrap();
    assert_eq!(lead.person_key, "P-7");
    assert_eq!(lead.person.unwrap().name, "Jane Rowan");
    assert_eq!(lead.company.unwrap().name, "Orchard Labs");
    assert_eq!(lead.bases.len(), 1);
    assert_eq!(lead.bases[0].basis, Basis::Manual);
    assert_eq!(
        lead.bases[0].evidence.as_ref().unwrap().text.as_deref(),
        Some("Said so on the podcast")
    );
    assert_eq!(
        lead.bases[0].created_by.as_ref().unwrap().name,
        "Fictional person"
    );
    assert!(!lead.retracted);
    assert_eq!(fx.event_count("campaigns.lead.linked").await, 1);
    let payload: serde_json::Value = fx.events("campaigns.lead.linked").await[0].get("payload");
    assert_eq!(payload["campaign"], c.key);
    assert_eq!(payload["person"], "P-7");
    assert_eq!(payload["basis"], "manual");

    assert_eq!(
        fx.service
            .add_lead(&cx, &c.key, evidence("Again"))
            .await
            .unwrap_err(),
        CampaignsError::LeadExists
    );
    assert_eq!(fx.links_of(&c.key).await.len(), 1);
}

#[tokio::test]
async fn an_erased_person_cannot_be_linked_by_the_port_or_the_local_tombstone() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Erased person").await;
    fx.keys.person("P-7");
    fx.keys.person("P-8");
    fx.erasure.erase("P-7");
    assert_eq!(
        fx.service
            .add_lead(&cx, &c.key, evidence("Met them"))
            .await
            .unwrap_err(),
        CampaignsError::PersonErased
    );
    sqlx::query(
        "INSERT INTO campaigns.erased_person (person_key, erased_at) VALUES ('P-8', now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let again: NewLead = cmd(json!({"person_key": "P-8", "evidence": {"text": "Met them"}}));
    assert_eq!(
        fx.service.add_lead(&cx, &c.key, again).await.unwrap_err(),
        CampaignsError::PersonErased
    );
    assert!(fx.links_of(&c.key).await.is_empty());
}

#[tokio::test]
async fn a_retraction_needs_a_reason_is_idempotent_and_can_be_relinked() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx =
        fx.cx(owner
            .clone()
            .with_data_classes(wrapt_core::principal::DataClassSet::from_iter([
                wrapt_core::principal::DataClass::CrmPii,
            ])));
    let c = fx.live(&owner, "Retractions").await;
    fx.keys.person("P-7");
    fx.service
        .add_lead(&cx, &c.key, evidence("Met them"))
        .await
        .unwrap();

    assert!(matches!(
        fx.service
            .retract_lead(&cx, &c.key, retract("P-7", "manual", "   "))
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    let lead = fx
        .service
        .retract_lead(&cx, &c.key, retract("P-7", "manual", "Wrong person"))
        .await
        .unwrap();
    assert!(lead.retracted);
    assert_eq!(
        lead.bases[0].retract_reason.as_deref(),
        Some("Wrong person")
    );
    assert_eq!(fx.event_count("campaigns.lead.unlinked").await, 1);
    let payload: serde_json::Value = fx.events("campaigns.lead.unlinked").await[0].get("payload");
    assert_eq!(
        (
            payload["person"].as_str(),
            payload["basis"].as_str(),
            payload["reason"].as_str()
        ),
        (Some("P-7"), Some("manual"), Some("Wrong person"))
    );

    let again = fx
        .service
        .retract_lead(&cx, &c.key, retract("P-7", "manual", "Still wrong"))
        .await
        .unwrap();
    assert!(again.retracted);
    assert_eq!(
        again.bases[0].retract_reason.as_deref(),
        Some("Wrong person"),
        "an idempotent retraction keeps the first reason"
    );
    assert_eq!(fx.event_count("campaigns.lead.unlinked").await, 1);

    // A retracted link can be made again with new evidence.
    fx.service
        .add_lead(&cx, &c.key, evidence("Confirmed by email"))
        .await
        .unwrap();
    assert_eq!(fx.links_of(&c.key).await.len(), 2);
}

#[tokio::test]
async fn retracting_a_person_with_no_link_writes_a_suppression_row() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Suppression").await;
    let lead = fx
        .service
        .retract_lead(&cx, &c.key, retract("P-5", "touch", "Not our visitor"))
        .await
        .unwrap();
    assert!(lead.retracted);
    assert_eq!(
        fx.links_of(&c.key).await,
        vec![("P-5".to_owned(), "touch".to_owned(), vec![], true)]
    );
    assert_eq!(fx.event_count("campaigns.lead.unlinked").await, 1);
}

#[tokio::test]
async fn a_closed_campaign_refuses_lead_writes() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Closed leads").await;
    fx.keys.person("P-7");
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        fx.service
            .add_lead(&cx, &c.key, evidence("Late"))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
    assert_eq!(
        fx.service
            .retract_lead(&cx, &c.key, retract("P-7", "touch", "Late"))
            .await
            .unwrap_err(),
        CampaignsError::Closed
    );
}

#[tokio::test]
async fn an_agent_links_and_retracts_directly_and_each_write_is_logged() {
    let fx = Fx::new().await;
    let owner = member(1);
    let c = fx.live(&owner, "Agent leads").await;
    fx.keys.person("P-7");

    let (direct, _) = agent_member(&fx, 1, true);
    fx.service
        .add_lead(&direct, &c.key, evidence("Found in the CRM notes"))
        .await
        .unwrap();
    fx.service
        .retract_lead(&direct, &c.key, retract("P-7", "manual", "Duplicate"))
        .await
        .unwrap();
    let actions: Vec<(String, String)> =
        sqlx::query("SELECT action, outcome FROM campaigns.agent_action ORDER BY created_at, id")
            .fetch_all(fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get("action"), r.get("outcome")))
            .collect();
    assert_eq!(
        actions,
        [
            ("add_lead".to_owned(), "applied".to_owned()),
            ("retract_lead".to_owned(), "applied".to_owned())
        ]
    );

    let (review, _) = agent_member(&fx, 1, false);
    assert_eq!(
        fx.service
            .add_lead(&review, &c.key, evidence("Another"))
            .await
            .unwrap_err(),
        CampaignsError::Forbidden,
        "a grant without a direct policy does not write"
    );
}

#[tokio::test]
async fn the_lead_list_is_the_union_of_analytics_persons_and_links_with_filters_and_paging() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx.live(&owner, "Lead list").await;
    for k in ["P-1", "P-2", "P-3"] {
        fx.keys.person(k);
    }
    fx.keys
        .brief("P-1", "Ana Ortiz", Some(("C-1", "Orchard Labs")));
    *fx.touches.people.lock().unwrap() = vec![
        touched(Some("P-1"), true, true, false, 3),
        touched(Some("P-2"), false, true, true, 1),
        touched(None, true, true, true, 2),
    ];
    fx.evaluator.set(Some(3.0));
    fx.service
        .add_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-3", "evidence": {"url": "https://notes.example/p3"}})),
        )
        .await
        .unwrap();
    fx.service
        .retract_lead(&cx, &c.key, retract("P-2", "touch", "Colleague of ours"))
        .await
        .unwrap();

    let all = fx
        .service
        .leads(&cx, &c.key, LeadsQuery::default())
        .await
        .unwrap();
    let keys: Vec<&str> = all.items.iter().map(|l| l.person_key.as_str()).collect();
    assert_eq!(
        keys,
        ["P-1", "P-3"],
        "the retracted person and the visitor with no CRM person are left out"
    );
    let p1 = &all.items[0];
    assert_eq!(p1.person.as_ref().unwrap().name, "Ana Ortiz");
    assert_eq!(p1.models, [LeadModel::Sourced, LeadModel::Influenced]);
    assert_eq!(p1.touch_count, 3);
    assert_eq!(p1.bases[0].basis, Basis::Touch);
    assert_eq!(all.items[1].bases[0].basis, Basis::Manual);
    assert_eq!(
        all.items[1].person, None,
        "no name without the CRM's answer"
    );

    let with_retracted = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                include_retracted: true,
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    let p2 = with_retracted
        .items
        .iter()
        .find(|l| l.person_key == "P-2")
        .unwrap();
    assert!(p2.retracted);
    assert!(p2.models.is_empty(), "a retracted link credits no model");

    let by_basis = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                basis: Some(Basis::Manual),
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_basis.items.len(), 1);
    let by_model = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                model: Some(LeadModel::Sourced),
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_model.items.len(), 1);

    let first = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                limit: Some(1),
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 1);
    let cursor = first.next_cursor.unwrap();
    let second = fx
        .service
        .leads(
            &cx,
            &c.key,
            LeadsQuery {
                limit: Some(1),
                cursor: Some(cursor.as_str().to_owned()),
                ..LeadsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    assert_ne!(first.items[0].person_key, second.items[0].person_key);
    assert!(matches!(
        fx.service
            .leads(
                &cx,
                &c.key,
                LeadsQuery {
                    cursor: Some("junk".into()),
                    ..LeadsQuery::default()
                }
            )
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
}

#[tokio::test]
async fn evidence_and_retraction_reasons_name_people_so_they_need_crm_pii() {
    use wrapt_core::principal::{DataClass, DataClassSet};
    let fx = Fx::new().await;
    let owner = member(1);
    let pii = member(1).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    let (plain_cx, pii_cx) = (fx.cx(owner.clone()), fx.cx(pii));
    let c = fx.live(&owner, "Identity masking").await;
    for k in ["P-3", "P-4"] {
        fx.keys.person(k);
    }
    let named = fx
        .service
        .add_lead(
            &pii_cx,
            &c.key,
            cmd(json!({"person_key": "P-3",
                "evidence": {"text": "Met Ana Ortiz", "url": "https://notes.example/ana", "quote": "ana@orchard.example"}})),
        )
        .await
        .unwrap();
    assert_eq!(
        named.bases[0].evidence.as_ref().unwrap().text.as_deref(),
        Some("Met Ana Ortiz")
    );
    fx.service
        .retract_lead(&pii_cx, &c.key, retract("P-3", "manual", "Ana Ortiz asked"))
        .await
        .unwrap();
    // A writer without the class gets the link back without its evidence.
    let own = fx
        .service
        .add_lead(
            &plain_cx,
            &c.key,
            cmd(json!({"person_key": "P-4", "evidence": {"text": "Bo Quinn replied"}})),
        )
        .await
        .unwrap();
    assert_eq!(own.bases[0].evidence, None);
    for (who, seen) in [(&plain_cx, false), (&pii_cx, true)] {
        let list = fx
            .service
            .leads(
                who,
                &c.key,
                LeadsQuery {
                    include_retracted: true,
                    ..LeadsQuery::default()
                },
            )
            .await
            .unwrap();
        let json = serde_json::to_string(&list.items).unwrap();
        assert_eq!(json.contains("Ana Ortiz"), seen, "{json}");
        assert_eq!(json.contains("orchard.example"), seen, "{json}");
        assert_eq!(json.contains("Bo Quinn"), seen, "{json}");
        let p3 = list.items.iter().find(|l| l.person_key == "P-3").unwrap();
        assert_eq!(p3.bases[0].retract_reason.is_some(), seen);
    }
}
