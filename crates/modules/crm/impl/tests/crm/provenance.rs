//! Field provenance (CC4 B5, D4, CRM-FR-11): every write path writes `field_source`.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Actor;
use wrapt_core::actor::AgentKind;
use wrapt_crm_api::{CrmError, FieldValue, SourceKind};
use wrapt_shell_api::{
    ApplyCall, Attempt, ProposalClass, ProposalId, ProposalState, ProposalView, Target,
};

use crate::support::{Fx, cmd, member, pii_member};

/// `(field key, source kind)` of an entity, from the table.
async fn sources(fx: &Fx, entity: &str, number: i64) -> BTreeMap<String, String> {
    let table = match entity {
        "company" => {
            "SELECT f.field_key, f.source_kind FROM crm.field_source f JOIN crm.company e ON e.id = f.entity_id WHERE e.number = $1"
        }
        "deal" => {
            "SELECT f.field_key, f.source_kind FROM crm.field_source f JOIN crm.deal e ON e.id = f.entity_id WHERE e.number = $1"
        }
        _ => {
            "SELECT f.field_key, f.source_kind FROM crm.field_source f JOIN crm.person e ON e.id = f.entity_id WHERE e.number = $1"
        }
    };
    sqlx::query(table)
        .bind(number)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("field_key"), r.get("source_kind")))
        .collect()
}

fn kinds(m: &BTreeMap<String, String>) -> Vec<(&str, &str)> {
    m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect()
}

#[tokio::test]
async fn every_command_that_writes_a_field_records_its_source() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    // create_company (with a deal)
    fx.service
        .create_company(
            &cx,
            cmd(json!({
                "name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                "owner_id": member(2).user_id, "source": "Conference",
                "relationship": "partner", "custom": {"org_size": 120}, "deal": {"owner_id": member(2).user_id}
            })),
        )
        .await
        .unwrap();
    assert_eq!(
        kinds(&sources(&fx, "company", 1).await),
        [
            ("custom.org_size", "user"),
            ("name", "user"),
            ("owner_id", "user"),
            ("relationship", "user"),
            ("source", "user"),
            ("website", "user")
        ]
    );
    assert_eq!(
        kinds(&sources(&fx, "deal", 1).await),
        [("owner_id", "user"), ("stage", "user"), ("status", "user")]
    );
    // update_company: only the changed fields are touched; a removed custom value loses its row.
    let before: Value = fx.scalar("SELECT jsonb_object_agg(field_key, applied_at) FROM crm.field_source f JOIN crm.company c ON c.id = f.entity_id WHERE c.number = 1").await;
    fx.clock.advance(jiff::SignedDuration::from_hours(1));
    fx.service
        .update_company(
            &cx,
            "C-1",
            cmd(json!({"name": "Kestrel Robotics GmbH", "status": "hidden", "custom": {"org_size": null, "seats": 40}})),
            None,
        )
        .await
        .unwrap();
    let after: Value = fx.scalar("SELECT jsonb_object_agg(field_key, applied_at) FROM crm.field_source f JOIN crm.company c ON c.id = f.entity_id WHERE c.number = 1").await;
    assert_eq!(
        after["website"], before["website"],
        "untouched fields keep their time"
    );
    assert_ne!(after["name"], before["name"]);
    assert!(after.get("custom.org_size").is_none());
    assert!(after.get("custom.seats").is_some());
    assert_eq!(after["status"], after["name"]);
    // add_domain / remove_domain / contacts write no tracked field.
    // create_deal, update_deal, move_deal, close_deal, reopen_deal
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "lost"})), None)
        .await
        .unwrap();
    let deal = sources(&fx, "deal", 1).await;
    assert_eq!(deal["status"], "user");
    fx.service
        .create_company(&cx, cmd(json!({"name": "Second"})))
        .await
        .unwrap();
    fx.service
        .create_deal(
            &cx,
            cmd(
                json!({"company": "C-2", "source": "Web", "custom": {"pilot_start": "2026-11-02"}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        kinds(&sources(&fx, "deal", 2).await),
        [
            ("custom.pilot_start", "user"),
            ("source", "user"),
            ("stage", "user"),
            ("status", "user")
        ]
    );
    fx.clock.advance(jiff::SignedDuration::from_hours(1));
    fx.service
        .update_deal(
            &cx,
            "D-2",
            cmd(json!({"owner_id": member(3).user_id})),
            None,
        )
        .await
        .unwrap();
    fx.service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    let stage_is_fresh: bool = sqlx::query_scalar(
        "SELECT f.applied_at = $1 FROM crm.field_source f JOIN crm.deal d ON d.id = f.entity_id \
         WHERE d.number = 2 AND f.field_key = 'stage'",
    )
    .bind(cx.now())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(stage_is_fresh);
    let owner_is_older: bool = sqlx::query_scalar(
        "SELECT f.applied_at < $1 FROM crm.field_source f JOIN crm.deal d ON d.id = f.entity_id \
         WHERE d.number = 2 AND f.field_key = 'owner_id'",
    )
    .bind(cx.now())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(!owner_is_older, "the owner was set at this same instant");
    fx.service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "contacted"})), None)
        .await
        .unwrap();
    // create_person / update_person
    fx.service
        .create_person(
            &cx,
            cmd(json!({"full_name": "Jonas", "phone": "555 0100", "custom": {}})),
        )
        .await
        .unwrap();
    assert_eq!(
        kinds(&sources(&fx, "person", 1).await),
        [("full_name", "user"), ("phone", "user")]
    );
    fx.service
        .update_person(&cx, "P-1", cmd(json!({"linkedin_url": "https://www.linkedin.example/in/j", "full_name": "Jonas B"})), None)
        .await
        .unwrap();
    assert_eq!(
        kinds(&sources(&fx, "person", 1).await),
        [
            ("full_name", "user"),
            ("linkedin_url", "user"),
            ("phone", "user")
        ]
    );
    // add_contact creating a person records the person's fields too.
    fx.service
        .add_contact(&cx, "C-1", cmd(json!({"person": {"full_name": "Mara"}})))
        .await
        .unwrap();
    assert_eq!(
        kinds(&sources(&fx, "person", 2).await),
        [("full_name", "user")]
    );
}

#[tokio::test]
async fn actors_decide_the_source_kind_and_the_applied_by_names_the_agent() {
    let fx = Fx::new().await;
    // A person.
    fx.service
        .create_company(&fx.cx(member(1)), cmd(json!({"name": "A Co"})))
        .await
        .unwrap();
    // A thread agent is a user source acting through the agent actor.
    let thread = fx.agent_cx(AgentKind::Thread, true);
    fx.service
        .create_company(&thread, cmd(json!({"name": "B Co"})))
        .await
        .unwrap();
    // A loop run never writes directly: its changes are proposals a person approves (D16), and
    // the approval records the loop as the source (see apply.rs).
    let run = fx.agent_cx(AgentKind::LoopRun, true);
    assert_eq!(
        fx.service
            .create_company(&run, cmd(json!({"name": "C Co"})))
            .await
            .unwrap_err(),
        CrmError::Forbidden
    );
    // The platform is the system.
    fx.service
        .create_company(&fx.system_cx(), cmd(json!({"name": "D Co"})))
        .await
        .unwrap();
    let rows = sqlx::query(
        "SELECT c.number, f.source_kind, f.source_ref, f.applied_by FROM crm.field_source f \
         JOIN crm.company c ON c.id = f.entity_id WHERE f.field_key = 'name' ORDER BY c.number",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let got: Vec<(String, Option<String>, String)> = rows
        .iter()
        .map(|r| {
            let by: Value = r.get("applied_by");
            (
                r.get("source_kind"),
                r.get("source_ref"),
                by["type"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("user".into(), None, "user".into()),
            ("user".into(), None, "agent".into()),
            ("system".into(), None, "system".into()),
        ]
    );
    let thread_by: Value = rows[1].get("applied_by");
    assert_eq!(thread_by["agent"]["ref"], json!("TH-1"));
    // Origin follows the actor as well.
    let origins: Vec<String> = sqlx::query_scalar("SELECT origin FROM crm.company ORDER BY number")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(origins, ["manual", "manual", "manual"]);
}

#[tokio::test]
async fn dtos_return_the_value_and_its_source_per_field() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Halcyon Pay", "source": "Referral", "custom": {"seats": 12}, "deal": {}})))
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(2));
    let c = fx.service.company(&cx, "C-1").await.unwrap();
    // A loop run's proposal, approved by a person: the loop is the source, the person applied it.
    let handler = wrapt_crm::apply_handlers(&fx.late)
        .into_iter()
        .find(|h| h.kind() == "crm.field")
        .unwrap();
    let loop_actor = crate::support::agent(1, AgentKind::LoopRun, true).0;
    let view = ProposalView {
        id: ProposalId::new(),
        key: "PC-7".parse().unwrap(),
        kind: "crm.field".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: c.key.parse().unwrap(),
            id: c.id.as_uuid(),
        }),
        base_version: Some(c.version),
        payload: json!({"changes": {"custom": {"org_size": 300}}}),
        edits: None,
        validated: None,
        applied: None,
        created_by: loop_actor.user_id(),
        proposer: loop_actor,
    };
    handler
        .apply(
            &cx,
            &ApplyCall {
                view: &view,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    let updated = fx.service.company(&cx, "C-1").await.unwrap();
    let f = |k: &str| -> &FieldValue { &updated.fields[k] };
    assert_eq!(f("name").value, json!("Halcyon Pay"));
    assert_eq!(f("name").source.as_ref().unwrap().kind, SourceKind::User);
    assert_eq!(f("source").value, json!("Referral"));
    assert_eq!(f("custom.seats").value, json!(12));
    let org = f("custom.org_size");
    assert_eq!(org.value, json!(300));
    let s = org.source.as_ref().unwrap();
    assert_eq!(s.kind, SourceKind::Loop);
    assert_eq!(s.source_ref.as_deref(), Some("L-3/run-42"));
    assert_eq!(s.applied_at, cx.now());
    assert_eq!(s.proposal_ref.as_deref(), Some("PC-7"));
    assert!(matches!(&s.applied_by, Actor::User { .. }));
    assert_eq!(s.confidence, None);
    // Fields never written have no entry; the deal carries its own.
    assert!(!updated.fields.contains_key("website"));
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    assert_eq!(deal.fields["stage"].value, json!("inbound"));
    assert_eq!(deal.fields["status"].value, json!("open"));
}
