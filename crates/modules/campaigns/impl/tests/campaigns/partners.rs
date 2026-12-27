//! Partners (CM4 group P2a): creation with both person forms, the pipeline, access, the cost and
//! reach rules, the tracked link with its traffic and leads, agents, closed campaigns, the
//! restricted-campaign ACL, the apply path for reviewed access grants, and the bounded events.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns::{ApplyOutcome, ApplyRecordAccess, SCHEMA, apply_record_access};
use wrapt_campaigns_api::{
    Campaign, CampaignsError, Partner, PartnerQuery, PartnerStage, ProposalRef,
};
use wrapt_core::Version;
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_db::Tx;

use crate::support::{Fx, agent_member, cmd, create, member, user};

const NAME: &str = "Maya Fictional";
const EMAIL: &str = "maya.fictional@blog.example";

/// A fixture with people `P-1` (Maya), `P-2`, `P-3`, the company `C-1` and a draft campaign.
async fn setup() -> (Fx, Principal, Campaign) {
    let fx = Fx::new().await;
    fx.people.person("P-1", NAME);
    fx.people.person("P-2", "Omar Fictional");
    fx.people.person("P-3", "Lena Fictional");
    for k in ["P-1", "P-2", "P-3"] {
        fx.keys.person(k);
    }
    fx.keys.company("C-1");
    let owner = member(1);
    let c = fx.draft(&owner, "Partner outreach").await;
    (fx, owner, c)
}

fn new_partner(v: Value) -> wrapt_campaigns_api::NewPartner {
    cmd(v)
}

async fn add(fx: &Fx, owner: &Principal, c: &Campaign, person: &str) -> Partner {
    fx.partners
        .create_partner(
            &fx.cx(owner.clone()),
            &c.key,
            new_partner(json!({"person_key": person, "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap()
}

fn patch(v: Value) -> wrapt_campaigns_api::PartnerPatch {
    cmd(v)
}

fn access(v: Value) -> wrapt_campaigns_api::AccessInput {
    cmd(v)
}

fn mv(stage: &str) -> wrapt_campaigns_api::MoveStage {
    cmd(json!({ "stage": stage }))
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_partner_is_added_with_an_existing_person_and_read_with_names() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = fx
        .partners
        .create_partner(
            &cx,
            &c.key,
            new_partner(json!({
                "person_key": "P-1", "company_key": "C-1", "outlet": "  Fictional Blog ",
                "outlet_url": "https://blog.example/", "notes": "Met at a talk"
            })),
        )
        .await
        .unwrap();
    assert_eq!(p.person.key.as_deref(), Some("P-1"));
    assert_eq!(p.person.name, NAME);
    assert_eq!(p.company.as_ref().unwrap().key, "C-1");
    assert_eq!(p.outlet, "Fictional Blog");
    assert_eq!(p.stage, PartnerStage::Researching);
    assert_eq!(p.version.get(), 1);
    assert!(p.link.is_none() && p.traffic.is_none() && p.access.is_none());
    assert_eq!((p.leads, p.feedback_count), (0, 0));
    let page = fx
        .partners
        .list_partners(&cx, &c.key, PartnerQuery::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.next.is_none());
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!(d.events.len(), 1);
    assert_eq!(d.events[0].kind.as_str(), "created");
    assert_eq!(d.events[0].actor.id, user(1));
    assert!(!d.events[0].by_agent);
    assert_eq!(fx.event_count("campaigns.partner.updated").await, 1);
}

#[tokio::test]
async fn exactly_one_person_form_and_valid_fields_are_required() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner);
    for body in [
        json!({"outlet": "A"}),
        json!({"person_key": "P-1", "new_person": {"full_name": "X"}, "outlet": "A"}),
        json!({"person_key": "P-1", "outlet": "A", "outlet_url": "ftp://blog.example/"}),
        json!({"person_key": "P-1", "outlet": "A", "company_key": "C-99"}),
        json!({"new_person": {"full_name": " "}, "outlet": "A"}),
    ] {
        let e = fx
            .partners
            .create_partner(&cx, &c.key, new_partner(body))
            .await
            .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
    assert_eq!(
        fx.partners
            .create_partner(
                &cx,
                &c.key,
                new_partner(json!({"person_key": "P-99", "outlet": "A"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::UnknownPerson
    );
    assert_eq!(
        fx.partners
            .create_partner(
                &cx,
                &c.key,
                new_partner(json!({"person_key": "P-1", "outlet": "A", "stage": "access_granted"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::PartnerStageNeedsAccess
    );
}

#[tokio::test]
async fn a_person_is_a_partner_once_and_a_merged_key_is_canonicalised() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    add(&fx, &owner, &c, "P-1").await;
    assert_eq!(
        fx.partners
            .create_partner(
                &cx,
                &c.key,
                new_partner(json!({"person_key": "P-1", "outlet": "Again"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::PartnerExists
    );
    // P-2 was merged into P-1: adding P-2 is adding the survivor, who is a partner already.
    fx.people.merge("P-2", "P-1");
    assert_eq!(
        fx.partners
            .create_partner(
                &cx,
                &c.key,
                new_partner(json!({"person_key": "P-2", "outlet": "Again"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::PartnerExists
    );
    // P-3 merged into a person who is not a partner yet: the survivor's key is stored.
    fx.people.person("P-4", "Survivor Fictional");
    fx.people.merge("P-3", "P-4");
    let p = add(&fx, &owner, &c, "P-3").await;
    assert_eq!(p.person.key.as_deref(), Some("P-4"));
    assert_eq!(p.person.name, "Survivor Fictional");
}

#[tokio::test]
async fn a_new_person_is_created_once_per_request_key_and_email() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner);
    let body = |request_key: Option<&str>, email: &str| {
        new_partner(json!({
            "new_person": {"full_name": "Nina Fictional", "email": email}, "outlet": "Nina's channel",
            "request_key": request_key
        }))
    };
    let first = fx
        .partners
        .create_partner(&cx, &c.key, body(Some("k1"), EMAIL))
        .await
        .unwrap();
    assert_eq!(first.person.name, "Nina Fictional");
    assert_eq!(fx.people.created(), 1);
    // A retry with the same key finds the same person, who already is a partner.
    assert_eq!(
        fx.partners
            .create_partner(&cx, &c.key, body(Some("k1"), EMAIL))
            .await
            .unwrap_err(),
        CampaignsError::PartnerExists
    );
    assert_eq!(
        fx.partners
            .create_partner(&cx, &c.key, body(None, "NINA.fictional@blog.example"))
            .await
            .unwrap()
            .person
            .key
            .as_deref()
            .map(str::to_owned),
        Some("P-902".to_owned()),
        "without an email a new person is created"
    );
    // The same email on a second call resolves to the same person.
    assert_eq!(
        fx.partners
            .create_partner(&cx, &c.key, body(None, EMAIL))
            .await
            .unwrap_err(),
        CampaignsError::PartnerExists
    );
    assert_eq!(fx.people.created(), 2);
    // An erased address is refused, never recreated.
    fx.people.refuse_email("gone@blog.example");
    let e = fx
        .partners
        .create_partner(&cx, &c.key, body(None, "gone@blog.example"))
        .await
        .unwrap_err();
    assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
}

#[tokio::test]
async fn nobody_is_created_in_the_crm_for_a_campaign_that_cannot_take_partners() {
    let (fx, owner, c) = setup().await;
    fx.force_status(&c.key, "closed").await;
    let e = fx
        .partners
        .create_partner(
            &fx.cx(owner),
            &c.key,
            new_partner(json!({"new_person": {"full_name": "Late Fictional"}, "outlet": "A"})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::Closed);
    assert_eq!(fx.people.created(), 0);
}

#[tokio::test]
async fn a_stage_move_writes_a_dated_attributed_history_row_and_an_event() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    let day1 = p.stage_since;
    fx.days(3);
    let moved = fx
        .partners
        .move_partner(
            &fx.cx(owner.clone()),
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted", "note": "Sent the first email"})),
            Some(p.version),
        )
        .await
        .unwrap();
    assert_eq!(moved.stage, PartnerStage::Contacted);
    assert_eq!(moved.version.get(), 2);
    assert!(moved.stage_since > day1);
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    let e = &d.events[0];
    assert_eq!(
        (e.kind.as_str(), e.detail.as_str()),
        ("stage", "Sent the first email")
    );
    assert_eq!(
        (e.from_stage, e.to_stage),
        (
            Some(PartnerStage::Researching),
            Some(PartnerStage::Contacted)
        )
    );
    assert_eq!(e.actor.id, user(1));
    // A move to the same stage changes nothing.
    let same = fx
        .partners
        .move_partner(&cx, &c.key, p.id, mv("contacted"), None)
        .await
        .unwrap();
    assert_eq!(same.version, moved.version);
    // A stale version conflicts.
    assert_eq!(
        fx.partners
            .move_partner(&cx, &c.key, p.id, mv("replied"), Some(p.version))
            .await
            .unwrap_err(),
        CampaignsError::VersionConflict {
            current: moved.version
        }
    );
    let events = fx.events("campaigns.partner.updated").await;
    let last: Value = events.last().unwrap().get("payload");
    assert_eq!(last["change"], "stage");
    assert_eq!(last["from_stage"], "researching");
    assert_eq!(last["to_stage"], "contacted");
    assert_eq!(last["campaign"], c.key);
}

#[tokio::test]
async fn access_granted_needs_a_recorded_access_and_recording_it_moves_the_stage() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    assert_eq!(
        fx.partners
            .move_partner(&cx, &c.key, p.id, mv("access_granted"), None)
            .await
            .unwrap_err(),
        CampaignsError::PartnerStageNeedsAccess
    );
    let r = fx
        .partners
        .record_access(
            &cx,
            &c.key,
            p.id,
            access(
                json!({"kind": "trial", "length_days": 14, "workspace": "maya-trial",
                "granted_at": "2026-11-02", "note": "Pro trial"}),
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(r.stage, PartnerStage::AccessGranted);
    let a = r.access.unwrap();
    assert_eq!(a.expires_at.unwrap().to_string(), "2026-11-16");
    assert_eq!(
        (a.workspace.as_str(), a.length_days),
        ("maya-trial", Some(14))
    );
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!(d.events[0].kind.as_str(), "access");
    assert_eq!(d.events[0].to_stage, Some(PartnerStage::AccessGranted));
    // Re-recording replaces the access, resets the reminder and keeps a later stage.
    sqlx::query("UPDATE campaigns.partner SET reminder_task_key = 'T-5', reminder_notified_at = now(), stage = 'review_published'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = fx
        .partners
        .record_access(
            &cx,
            &c.key,
            p.id,
            access(json!({"kind": "free_plan", "granted_at": "2026-12-01", "expires_at": "2027-01-01"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.stage, PartnerStage::ReviewPublished);
    assert_eq!(
        again.access.unwrap().expires_at.unwrap().to_string(),
        "2027-01-01"
    );
    let row = sqlx::query("SELECT reminder_task_key, reminder_notified_at FROM campaigns.partner")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(row.get::<Option<String>, _>(0).is_none());
    assert!(row.get::<Option<wrapt_core::Timestamp>, _>(1).is_none());
    // Now moving to access_granted by hand is allowed: an access exists.
    let m = fx
        .partners
        .move_partner(&cx, &c.key, p.id, mv("access_granted"), None)
        .await
        .unwrap();
    assert_eq!(m.stage, PartnerStage::AccessGranted);
}

#[tokio::test]
async fn an_access_must_be_well_formed() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    for body in [
        json!({"kind": "trial", "length_days": 0, "granted_at": "2026-11-02"}),
        json!({"kind": "trial", "granted_at": "2026-11-02", "expires_at": "2026-10-01"}),
    ] {
        let e = fx
            .partners
            .record_access(&cx, &c.key, p.id, access(body), None)
            .await
            .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
}

#[tokio::test]
async fn the_cost_is_summed_per_currency_and_nothing_is_converted() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    assert!(p.cost.is_empty());
    let u = fx
        .partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(json!({"fee": {"amount_minor": 50_000, "currency": "USD"},
                "value_given": {"amount_minor": 12_000, "currency": "USD"}})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(u.cost.len(), 1);
    assert_eq!(
        (u.cost[0].currency.as_str(), u.cost[0].amount_minor),
        ("USD", 62_000)
    );
    let u = fx
        .partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(json!({"fee": {"amount_minor": 9_000, "currency": "EUR"}})),
            None,
        )
        .await
        .unwrap();
    let cost: Vec<_> = u
        .cost
        .iter()
        .map(|m| (m.currency.as_str(), m.amount_minor))
        .collect();
    assert_eq!(cost, [("EUR", 9_000), ("USD", 12_000)]);
    let u = fx
        .partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(json!({"fee": null, "value_given": null})),
            None,
        )
        .await
        .unwrap();
    assert!(u.cost.is_empty() && u.fee.is_none());
}

#[tokio::test]
async fn reach_needs_a_source_and_deliverables_are_checked_and_tracked() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    for body in [
        json!({"reach": {"audience": 1000, "source": "  ", "as_of": "2026-11-02"}}),
        json!({"reach": {"audience": -1, "source": "Analytics", "as_of": "2026-11-02"}}),
        json!({"deliverables": [{"kind": "review", "title": ""}]}),
        json!({"deliverables": [{"kind": "review", "title": "A", "url": "javascript:alert(1)"}]}),
        json!({"deliverables": [{"id": Uuid::now_v7(), "kind": "review", "title": "A"}]}),
    ] {
        let e = fx
            .partners
            .update_partner(&cx, &c.key, p.id, patch(body), None)
            .await
            .unwrap_err();
        assert!(matches!(e, CampaignsError::Invalid(_)), "{e:?}");
    }
    let u = fx
        .partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(json!({"reach": {"audience": 25_000, "source": "Newsletter dashboard", "as_of": "2026-11-01"},
                "deliverables": [{"kind": "review", "title": "Product review", "due": "2026-12-01"}]})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(u.reach.as_ref().unwrap().audience, 25_000);
    assert_eq!(u.deliverables.len(), 1);
    assert_eq!(u.deliverables[0].status.as_str(), "planned");
    // Publishing a deliverable stamps the day and is its own event.
    let id = u.deliverables[0].id;
    let u = fx
        .partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(
                json!({"deliverables": [{"id": id, "kind": "review", "title": "Product review",
                "status": "published", "url": "https://blog.example/review"}]}),
            ),
            Some(u.version),
        )
        .await
        .unwrap();
    assert!(u.deliverables[0].published_on.is_some());
    let changes: Vec<String> = fx
        .events("campaigns.partner.updated")
        .await
        .iter()
        .map(|r| {
            r.get::<Value, _>("payload")["change"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        changes,
        [
            "created",
            "reach",
            "deliverable_added",
            "deliverable_published"
        ]
    );
    // More than twenty are refused.
    let many: Vec<Value> = (0..21)
        .map(|i| json!({"kind": "post", "title": format!("Post {i}")}))
        .collect();
    assert!(matches!(
        fx.partners
            .update_partner(
                &cx,
                &c.key,
                p.id,
                patch(json!({"deliverables": many})),
                None
            )
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
}

#[tokio::test]
async fn the_tracked_link_carries_the_partner_and_reads_its_traffic_and_leads() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    let made = fx
        .partners
        .create_partner_link(
            &cx,
            &c.key,
            p.id,
            cmd(json!({"destination_url": "https://example.com/signup?utm_source=old"})),
        )
        .await
        .unwrap();
    assert_eq!(
        made.link.partner_ref.as_deref(),
        Some(p.id.to_string().as_str())
    );
    assert_eq!(made.link.channel, "partner");
    assert_eq!(made.link.placement, "fictional-blog");
    assert_eq!(made.link.utm_campaign, c.slug);
    let code = made.link.code.clone();
    assert_eq!(made.partner.link.as_ref().unwrap().code, code);
    assert!(
        made.partner
            .link
            .as_ref()
            .unwrap()
            .url
            .contains(&format!("utm_content={code}"))
    );
    // No traffic source data yet: the link exists, the counts are unknown, sign-ups never are known.
    let t = made.partner.traffic.clone().unwrap();
    assert_eq!((t.visits, t.signups, t.data_through), (None, None, None));
    // A second link is a conflict.
    assert_eq!(
        fx.partners
            .create_partner_link(
                &cx,
                &c.key,
                p.id,
                cmd(json!({"destination_url": "https://example.com/"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::PartnerLinkExists
    );
    // A bad destination is a field error and makes no link.
    let q = add(&fx, &owner, &c, "P-2").await;
    assert!(matches!(
        fx.partners
            .create_partner_link(
                &cx,
                &c.key,
                q.id,
                cmd(json!({"destination_url": "ftp://x.example/"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::Invalid(_)
    ));
    // Traffic from the port.
    let through = fx.cx(owner.clone()).now();
    fx.traffic.set(&code, 321, through);
    let one = fx
        .partners
        .partner(&cx, &c.key, p.id)
        .await
        .unwrap()
        .partner;
    let t = one.traffic.unwrap();
    assert_eq!(
        (t.visits, t.signups, t.data_through),
        (Some(321), None, Some(through))
    );
    // Leads: distinct people on non-retracted code-basis links that name this code.
    let campaign_id: Uuid =
        sqlx::query_scalar("SELECT id FROM campaigns.campaign WHERE number = $1")
            .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    for (person, basis, link_code, retracted) in [
        ("P-2", "code", code.as_str(), false),
        ("P-3", "code", code.as_str(), false),
        ("P-4", "code", code.as_str(), true),
        ("P-5", "touch", code.as_str(), false),
        ("P-6", "code", "other-code", false),
    ] {
        sqlx::query(
            "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, evidence, created_at, retracted_at) \
             VALUES ($1, $2, $3, $4, $5, now(), CASE WHEN $6 THEN now() END)",
        )
        .bind(Uuid::now_v7())
        .bind(campaign_id)
        .bind(person)
        .bind(basis)
        .bind(json!({"link_code": link_code}))
        .bind(retracted)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    // Without `dc:crm.pii` the count stays and nobody is named (ADR-0104).
    let d = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!(d.partner.leads, 2);
    assert!(d.lead_persons.is_empty(), "{:?}", d.lead_persons);
    let pii = owner
        .clone()
        .with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]));
    let d = fx
        .partners
        .partner(&fx.cx(pii), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(d.partner.leads, 2);
    let names: Vec<_> = d.lead_persons.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Omar Fictional", "Lena Fictional"]);
    assert_eq!(fx.event_count("campaigns.link.created").await, 1);
    let list = fx
        .partners
        .list_partners(&cx, &c.key, PartnerQuery::default())
        .await
        .unwrap();
    let with_link = list.items.iter().find(|x| x.id == p.id).unwrap();
    assert_eq!(with_link.leads, 2);
    assert!(
        list.items
            .iter()
            .find(|x| x.id == q.id)
            .unwrap()
            .traffic
            .is_none()
    );
}

#[tokio::test]
async fn a_page_follows_the_cursor_and_filters_by_stage() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let a = add(&fx, &owner, &c, "P-1").await;
    let b = add(&fx, &owner, &c, "P-2").await;
    let _third = add(&fx, &owner, &c, "P-3").await;
    fx.partners
        .move_partner(&cx, &c.key, b.id, mv("declined"), None)
        .await
        .unwrap();
    let first = fx
        .partners
        .list_partners(
            &cx,
            &c.key,
            PartnerQuery {
                limit: Some(2),
                ..PartnerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first.items.iter().map(|p| p.id).collect::<Vec<_>>(),
        [a.id, b.id]
    );
    let rest = fx
        .partners
        .list_partners(
            &cx,
            &c.key,
            PartnerQuery {
                limit: Some(2),
                after: first.next,
                stage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert!(rest.next.is_none());
    let declined = fx
        .partners
        .list_partners(
            &cx,
            &c.key,
            PartnerQuery {
                stage: Some(PartnerStage::Declined),
                ..PartnerQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(declined.items.len(), 1);
}

#[tokio::test]
async fn deleting_a_partner_removes_its_history_and_is_for_people() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    fx.partners.delete_partner(&cx, &c.key, p.id).await.unwrap();
    assert_eq!(
        fx.partners.partner(&cx, &c.key, p.id).await.unwrap_err(),
        CampaignsError::NotFound
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner_event").await,
        0
    );
    let last = fx.events("campaigns.partner.updated").await.pop().unwrap();
    assert_eq!(last.get::<Value, _>("payload")["change"], "removed");
    // The person can be added again.
    add(&fx, &owner, &c, "P-1").await;
}

#[tokio::test]
async fn the_partner_of_link_follows_the_partner_in_the_graph() {
    let (fx, owner, c) = setup().await;
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES ($1, 'P', 1, 'crm', 'person', 'Maya Fictional', 'org')",
    )
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let links = "SELECT count(*) FROM graph.link WHERE kind = 'partner_of'";
    let p = add(&fx, &owner, &c, "P-1").await;
    assert_eq!(count(&fx, links).await, 1);
    fx.partners
        .delete_partner(&fx.cx(owner), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(count(&fx, links).await, 0);
}

#[tokio::test]
async fn every_mutation_of_a_closed_campaign_is_refused() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    fx.force_status(&c.key, "closed").await;
    let closed = |e: CampaignsError| assert_eq!(e, CampaignsError::Closed);
    closed(
        fx.partners
            .create_partner(
                &cx,
                &c.key,
                new_partner(json!({"person_key": "P-2", "outlet": "A"})),
            )
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .update_partner(&cx, &c.key, p.id, patch(json!({"notes": "x"})), None)
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .move_partner(&cx, &c.key, p.id, mv("contacted"), None)
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .record_access(
                &cx,
                &c.key,
                p.id,
                access(json!({"kind": "trial", "granted_at": "2026-11-02"})),
                None,
            )
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .create_partner_link(
                &cx,
                &c.key,
                p.id,
                cmd(json!({"destination_url": "https://example.com/"})),
            )
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .set_access_proposal(&cx, &c.key, p.id, Some(ProposalRef { key: "PC-1".into() }))
            .await
            .unwrap_err(),
    );
    closed(
        fx.partners
            .delete_partner(&cx, &c.key, p.id)
            .await
            .unwrap_err(),
    );
    // Reads still work.
    assert_eq!(
        fx.partners
            .list_partners(&cx, &c.key, PartnerQuery::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
}

#[tokio::test]
async fn a_restricted_campaign_hides_its_partners_from_non_members() {
    let (fx, owner, _) = setup().await;
    let cx = fx.cx(owner.clone());
    let c = fx
        .service
        .create(
            &cx,
            create(json!({"name": "Secret outreach", "visibility": "restricted"})),
        )
        .await
        .unwrap();
    let p = add(&fx, &owner, &c, "P-1").await;
    let outsider = fx.cx(member(2));
    assert_eq!(
        fx.partners
            .list_partners(&outsider, &c.key, PartnerQuery::default())
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    assert_eq!(
        fx.partners
            .partner(&outsider, &c.key, p.id)
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    assert_eq!(
        fx.partners
            .create_partner(
                &outsider,
                &c.key,
                new_partner(json!({"person_key": "P-2", "outlet": "A"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
    // A reader who is not on the team cannot write.
    let org = fx.draft(&owner, "Open outreach").await;
    let q = add(&fx, &owner, &org, "P-1").await;
    let reader = fx.cx(member(2));
    assert_eq!(
        fx.partners
            .list_partners(&reader, &org.key, PartnerQuery::default())
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        fx.partners
            .move_partner(&reader, &org.key, q.id, mv("contacted"), None)
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
}

#[tokio::test]
async fn agents_write_partners_directly_except_access_and_delete() {
    let (fx, owner, c) = setup().await;
    let (acx, _) = agent_member(&fx, 1, true);
    let p = fx
        .partners
        .create_partner(
            &acx,
            &c.key,
            new_partner(json!({"person_key": "P-1", "outlet": "Agent found"})),
        )
        .await
        .unwrap();
    let d = fx
        .partners
        .partner(&fx.cx(owner.clone()), &c.key, p.id)
        .await
        .unwrap();
    assert!(d.events[0].by_agent);
    // Patch and move need the version.
    assert_eq!(
        fx.partners
            .update_partner(&acx, &c.key, p.id, patch(json!({"notes": "x"})), None)
            .await
            .unwrap_err(),
        CampaignsError::PreconditionRequired
    );
    let u = fx
        .partners
        .update_partner(
            &acx,
            &c.key,
            p.id,
            patch(json!({"notes": "Warm lead"})),
            Some(p.version),
        )
        .await
        .unwrap();
    let m = fx
        .partners
        .move_partner(&acx, &c.key, p.id, mv("contacted"), Some(u.version))
        .await
        .unwrap();
    assert_eq!(m.stage, PartnerStage::Contacted);
    let l = fx
        .partners
        .create_partner_link(
            &acx,
            &c.key,
            p.id,
            cmd(json!({"destination_url": "https://example.com/"})),
        )
        .await
        .unwrap();
    assert!(l.partner.link.is_some());
    // Refused: into access_granted (even with an access), recording access, delete.
    fx.partners
        .record_access(
            &fx.cx(owner),
            &c.key,
            p.id,
            access(json!({"kind": "trial", "granted_at": "2026-11-02"})),
            None,
        )
        .await
        .unwrap();
    let cur = fx
        .partners
        .partner(&acx, &c.key, p.id)
        .await
        .unwrap()
        .partner;
    for e in [
        fx.partners
            .move_partner(&acx, &c.key, p.id, mv("access_granted"), Some(cur.version))
            .await
            .unwrap_err(),
        fx.partners
            .record_access(
                &acx,
                &c.key,
                p.id,
                access(json!({"kind": "trial", "granted_at": "2026-11-02"})),
                Some(cur.version),
            )
            .await
            .unwrap_err(),
        fx.partners
            .delete_partner(&acx, &c.key, p.id)
            .await
            .map(|()| unreachable!())
            .unwrap_err(),
    ] {
        assert_eq!(e, CampaignsError::AgentUnsupported);
    }
    let rows =
        sqlx::query("SELECT action, outcome FROM campaigns.agent_action ORDER BY created_at, id")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    let rows: Vec<(String, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(
        rows,
        [
            ("partner_create", "applied"),
            ("partner_update", "applied"),
            ("partner_move", "applied"),
            ("partner_link", "applied"),
            ("partner_move", "refused"),
            ("partner_record_access", "refused"),
            ("partner_delete", "refused"),
        ]
        .map(|(a, o)| (a.to_owned(), o.to_owned()))
    );
}

#[tokio::test]
async fn an_agent_without_a_direct_grant_writes_no_partner() {
    let (fx, _, c) = setup().await;
    let (acx, _) = agent_member(&fx, 1, false);
    assert_eq!(
        fx.partners
            .create_partner(
                &acx,
                &c.key,
                new_partner(json!({"person_key": "P-1", "outlet": "A"}))
            )
            .await
            .unwrap_err(),
        CampaignsError::Forbidden
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner").await,
        0
    );
}

#[tokio::test]
async fn a_pending_access_proposal_is_shown_and_cleared() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = add(&fx, &owner, &c, "P-1").await;
    let s = fx
        .partners
        .set_access_proposal(&cx, &c.key, p.id, Some(ProposalRef { key: "PC-7".into() }))
        .await
        .unwrap();
    // The marker is a pointer, not content: it never bumps the version (CM5b decision D3), so the
    // proposal it was filed against is not stale the moment it is filed.
    assert_eq!(s.version, p.version);
    let ap = s.access_proposal.unwrap();
    assert_eq!(
        (ap.proposal_key.as_str(), ap.review_url.as_str()),
        ("PC-7", "/review/PC-7")
    );
    let s = fx
        .partners
        .set_access_proposal(&cx, &c.key, p.id, None)
        .await
        .unwrap();
    assert!(s.access_proposal.is_none());
    assert_eq!(s.version, p.version);
}

// ------------------------------------------------------------------ the apply path (A2)

fn apply(c: &Campaign, p: &Partner, version: Version, proposal: Uuid) -> ApplyRecordAccess {
    ApplyRecordAccess {
        campaign: c.key.clone(),
        partner_id: p.id,
        expected_version: version,
        access: access(json!({"kind": "trial", "length_days": 30, "granted_at": "2026-11-02"})),
        proposal_id: proposal,
        proposal_key: Some("PC-3".to_owned()),
    }
}

async fn run_apply(
    fx: &Fx,
    reviewer: &Principal,
    a: ApplyRecordAccess,
    commit: bool,
) -> Result<ApplyOutcome, CampaignsError> {
    let cx = fx.cx(reviewer.clone());
    let mut tx = Tx::begin(fx.test.db(), SCHEMA, &cx).await.unwrap();
    let r = apply_record_access(&fx.deps, &mut tx, &cx, a).await;
    match (&r, commit) {
        (Ok(_), true) => tx.commit().await.unwrap(),
        _ => tx.rollback().await.unwrap(),
    }
    r.map_err(CampaignsError::from)
}

#[tokio::test]
async fn a_reviewed_access_is_applied_once_with_its_ledger_row_and_replays_the_result() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let id = Uuid::now_v7();
    let reviewer = member(1);
    let ApplyOutcome::Applied(done) = run_apply(&fx, &reviewer, apply(&c, &p, p.version, id), true)
        .await
        .unwrap()
    else {
        panic!("stale");
    };
    assert_eq!(done.stage, PartnerStage::AccessGranted);
    assert_eq!(done.version.get(), 2);
    let now = fx
        .partners
        .partner(&fx.cx(owner.clone()), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(
        now.partner.access.unwrap().expires_at.unwrap().to_string(),
        "2026-12-02"
    );
    assert_eq!(now.events[0].actor.id, user(1));
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.apply_ledger WHERE operation = 'partner.record_access'"
        )
        .await,
        1
    );
    let audit = sqlx::query("SELECT action, outcome, proposal_key FROM campaigns.agent_action")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        (
            audit.get::<String, _>(0),
            audit.get::<String, _>(1),
            audit.get::<Option<String>, _>(2)
        ),
        (
            "partner_record_access".to_owned(),
            "applied".to_owned(),
            Some("PC-3".to_owned())
        )
    );
    // A replay (the partner has moved on since) returns the stored result and writes nothing.
    let again = run_apply(&fx, &reviewer, apply(&c, &p, p.version, id), true)
        .await
        .unwrap();
    assert_eq!(again, ApplyOutcome::Applied(done));
    assert_eq!(
        fx.partners
            .partner(&fx.cx(owner), &c.key, p.id)
            .await
            .unwrap()
            .partner
            .version
            .get(),
        2
    );
    assert_eq!(fx.event_count("campaigns.partner.updated").await, 2);
}

#[tokio::test]
async fn a_stale_proposal_writes_nothing() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let cx = fx.cx(owner.clone());
    let moved = fx
        .partners
        .move_partner(&cx, &c.key, p.id, mv("contacted"), None)
        .await
        .unwrap();
    let out = run_apply(
        &fx,
        &member(1),
        apply(&c, &p, p.version, Uuid::now_v7()),
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        out,
        ApplyOutcome::Stale {
            current: moved.version
        }
    );
    let after = fx.partners.partner(&cx, &c.key, p.id).await.unwrap();
    assert!(after.partner.access.is_none());
    assert_eq!(after.partner.version, moved.version);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.apply_ledger").await,
        0
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.agent_action").await,
        0
    );
}

#[tokio::test]
async fn a_reviewer_who_cannot_write_or_a_closed_campaign_refuses_the_apply() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    // Member 2 reads the open campaign but is neither owner, team nor admin.
    assert_eq!(
        run_apply(
            &fx,
            &member(2),
            apply(&c, &p, p.version, Uuid::now_v7()),
            true
        )
        .await
        .unwrap_err(),
        CampaignsError::Forbidden
    );
    // An administrator may.
    assert!(matches!(
        run_apply(
            &fx,
            &crate::support::admin(5),
            apply(&c, &p, p.version, Uuid::now_v7()),
            true
        )
        .await
        .unwrap(),
        ApplyOutcome::Applied(_)
    ));
    // An agent never approves.
    let (acx, _) = agent_member(&fx, 1, true);
    let mut tx = Tx::begin(fx.test.db(), SCHEMA, &acx).await.unwrap();
    let e = apply_record_access(
        &fx.deps,
        &mut tx,
        &acx,
        apply(&c, &p, Version::INITIAL, Uuid::now_v7()),
    )
    .await;
    assert_eq!(
        CampaignsError::from(e.unwrap_err()),
        CampaignsError::AgentUnsupported
    );
    drop(tx);
    fx.force_status(&c.key, "closed").await;
    assert_eq!(
        run_apply(
            &fx,
            &member(1),
            apply(&c, &p, p.version, Uuid::now_v7()),
            true
        )
        .await
        .unwrap_err(),
        CampaignsError::Closed
    );
}

#[tokio::test]
async fn a_rolled_back_apply_leaves_no_ledger_row() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let id = Uuid::now_v7();
    let out = run_apply(&fx, &member(1), apply(&c, &p, p.version, id), false)
        .await
        .unwrap();
    assert!(matches!(out, ApplyOutcome::Applied(_)));
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.apply_ledger").await,
        0
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.agent_action").await,
        0
    );
    let still = fx
        .partners
        .partner(&fx.cx(owner), &c.key, p.id)
        .await
        .unwrap();
    assert!(still.partner.access.is_none());
    assert_eq!(still.partner.version, p.version);
    assert_eq!(fx.event_count("campaigns.partner.updated").await, 1);
}

// ------------------------------------------------------------------------ bounded events

#[tokio::test]
async fn no_event_carries_a_name_an_address_or_free_text() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner.clone());
    let p = fx
        .partners
        .create_partner(
            &cx,
            &c.key,
            new_partner(json!({"new_person": {"full_name": "Zed Secretname", "email": "zed.secret@blog.example"},
                "outlet": "Secretoutlet Weekly", "outlet_url": "https://secretoutlet.example/", "notes": "Secretnote"})),
        )
        .await
        .unwrap();
    fx.partners
        .update_partner(
            &cx,
            &c.key,
            p.id,
            patch(json!({"notes": "Secretnote two", "outlet": "Secretoutlet Daily",
                "reach": {"audience": 5, "source": "Secretsource", "as_of": "2026-11-01"},
                "fee": {"amount_minor": 100, "currency": "USD"},
                "deliverables": [{"kind": "post", "title": "Secrettitle", "url": "https://secretoutlet.example/post"}]})),
            None,
        )
        .await
        .unwrap();
    fx.partners
        .move_partner(
            &cx,
            &c.key,
            p.id,
            cmd(json!({"stage": "contacted", "note": "Secretmovenote"})),
            None,
        )
        .await
        .unwrap();
    fx.partners
        .record_access(&cx, &c.key, p.id, access(json!({"kind": "trial", "workspace": "Secretworkspace", "note": "Secretaccessnote", "granted_at": "2026-11-02", "length_days": 7})), None)
        .await
        .unwrap();
    fx.partners
        .create_partner_link(
            &cx,
            &c.key,
            p.id,
            cmd(json!({"destination_url": "https://example.com/?q=Secretquery"})),
        )
        .await
        .unwrap();
    let all: String = fx
        .events("campaigns.partner.updated")
        .await
        .iter()
        .map(|r| r.get::<Value, _>("payload").to_string())
        .collect();
    assert!(all.contains("deliverable_added") && all.contains("\"link\""));
    for forbidden in ["Secret", "secret", "Zed", "blog.example", "example.com"] {
        assert!(!all.contains(forbidden), "{forbidden} leaked: {all}");
    }
}

#[tokio::test]
async fn an_erased_person_cannot_be_attached_by_key_or_by_a_retry() {
    let (fx, owner, c) = setup().await;
    let cx = fx.cx(owner);
    fx.people.erase("P-1");
    let e = fx
        .partners
        .create_partner(
            &cx,
            &c.key,
            new_partner(json!({"person_key": "P-1", "outlet": "A"})),
        )
        .await
        .unwrap_err();
    assert_eq!(e, CampaignsError::UnknownPerson);
    let page = fx
        .partners
        .list_partners(&cx, &c.key, PartnerQuery::default())
        .await
        .unwrap();
    assert!(page.items.is_empty());
}

// ------------------------------------------- durable results of direct writes (CM5b amendment A5)

use wrapt_campaigns::testkit::guarded;

/// Runs `effect` as one tool call whose answer is lost after the effect committed.
async fn lost(
    fx: &Fx,
    cx: &wrapt_core::Ctx,
    tool: &'static str,
    key: &str,
    args: &Value,
    effect: impl std::future::Future<Output = Result<(), CampaignsError>>,
) {
    let r = guarded(&fx.deps, cx, tool, key, args, || async {
        effect.await?;
        Err(CampaignsError::Unavailable)
    })
    .await;
    assert_eq!(r.unwrap_err(), CampaignsError::Unavailable);
}

#[tokio::test]
async fn a_retried_create_after_a_lost_response_makes_one_partner_and_answers_the_first_result() {
    let (fx, owner, c) = setup().await;
    let (acx, _) = agent_member(&fx, 1, true);
    let args = json!({"campaign": c.key, "person_key": "P-1", "outlet": "Fictional Blog"});
    let input = || new_partner(json!({"person_key": "P-1", "outlet": "Fictional Blog"}));
    lost(&fx, &acx, "campaigns.upsert_partner", "k1", &args, async {
        fx.partners
            .create_partner(&acx, &c.key, input())
            .await
            .map(|_| ())
    })
    .await;
    // The retry is answered from the row the effect committed, and the work does not run again.
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.upsert_partner",
        "k1",
        &args,
        || async {
            fx.partners
                .create_partner(&acx, &c.key, input())
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    let list = fx
        .partners
        .list_partners(&fx.cx(owner), &c.key, PartnerQuery::default())
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(r["status"], "applied");
    assert_eq!(r["campaign"], c.key);
    assert_eq!(r["partner_id"], json!(list.items[0].id));
    assert_eq!(r["stage"], "researching");
    assert_eq!(r["version"], json!(list.items[0].version));
    assert!(
        !r.to_string().contains(NAME),
        "a stored result holds no names: {r}"
    );
}

#[tokio::test]
async fn a_retried_new_person_creates_one_person_through_a_key_derived_from_the_request() {
    let (fx, owner, c) = setup().await;
    let (acx, _) = agent_member(&fx, 1, true);
    let args = json!({"campaign": c.key, "new_person": {"full_name": "Nia Fictional"}});
    let input =
        || new_partner(json!({"new_person": {"full_name": "Nia Fictional"}, "outlet": "B"}));
    guarded(
        &fx.deps,
        &acx,
        "campaigns.upsert_partner",
        "k1",
        &args,
        || async {
            fx.partners
                .create_partner(&acx, &c.key, input())
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.people.created(), 1);
    // The effect and its row are rolled back, as when the process died before the commit; the
    // person made in the CRM stays. The retry asks the CRM with the same key and gets that person.
    sqlx::query("DELETE FROM campaigns.partner")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM campaigns.agent_request")
        .execute(fx.test.admin())
        .await
        .unwrap();
    guarded(
        &fx.deps,
        &acx,
        "campaigns.upsert_partner",
        "k1",
        &args,
        || async {
            fx.partners
                .create_partner(&acx, &c.key, input())
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fx.people.created(),
        1,
        "the CRM key is stable across the retry"
    );
    let _ = owner;
}

#[tokio::test]
async fn a_retried_patch_and_move_do_not_fail_against_their_own_new_version() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let (acx, _) = agent_member(&fx, 1, true);
    let args = json!({"campaign": c.key, "partner_id": p.id, "version": p.version, "notes": "n"});
    lost(&fx, &acx, "campaigns.upsert_partner", "k1", &args, async {
        fx.partners
            .update_partner(
                &acx,
                &c.key,
                p.id,
                patch(json!({"notes": "Warm lead"})),
                Some(p.version),
            )
            .await
            .map(|_| ())
    })
    .await;
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.upsert_partner",
        "k1",
        &args,
        || async {
            fx.partners
                .update_partner(
                    &acx,
                    &c.key,
                    p.id,
                    patch(json!({"notes": "Warm lead"})),
                    Some(p.version),
                )
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    let now = fx
        .partners
        .partner(&fx.cx(owner.clone()), &c.key, p.id)
        .await
        .unwrap();
    assert_eq!(now.partner.notes, "Warm lead");
    assert_eq!(r["version"], json!(now.partner.version));
    assert_eq!(r["partner_id"], json!(p.id));
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'updated'"
        )
        .await,
        1
    );
    // A move, the same way.
    let v = now.partner.version;
    let args = json!({"campaign": c.key, "partner_id": p.id, "version": v, "stage": "contacted"});
    lost(&fx, &acx, "campaigns.upsert_partner", "k2", &args, async {
        fx.partners
            .move_partner(&acx, &c.key, p.id, mv("contacted"), Some(v))
            .await
            .map(|_| ())
    })
    .await;
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.upsert_partner",
        "k2",
        &args,
        || async {
            fx.partners
                .move_partner(&acx, &c.key, p.id, mv("contacted"), Some(v))
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(r["stage"], "contacted");
    assert_eq!(
        count(
            &fx,
            "SELECT count(*) FROM campaigns.partner_event WHERE kind = 'stage'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn retried_feedback_and_routing_make_one_item_one_task_and_one_note() {
    let (fx, owner, c) = setup().await;
    let p = add(&fx, &owner, &c, "P-1").await;
    let (acx, _) = agent_member(&fx, 1, true);
    fx.notes.space("space-pf", "Product feedback");
    // Add.
    let args = json!({"campaign": c.key, "partner_id": p.id, "quote": "Great"});
    let input = || cmd::<wrapt_campaigns_api::NewFeedback>(json!({"quote": "Great"}));
    lost(&fx, &acx, "campaigns.log_feedback", "k1", &args, async {
        fx.partners
            .add_feedback(&acx, &c.key, p.id, input())
            .await
            .map(|_| ())
    })
    .await;
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.log_feedback",
        "k1",
        &args,
        || async {
            fx.partners
                .add_feedback(&acx, &c.key, p.id, input())
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(
        count(&fx, "SELECT count(*) FROM campaigns.partner_feedback").await,
        1
    );
    let fid: Uuid = r["feedback_id"].as_str().unwrap().parse().unwrap();
    // Route to a task.
    let args = json!({"campaign": c.key, "partner_id": p.id, "feedback_id": fid, "route": "task"});
    lost(&fx, &acx, "campaigns.log_feedback", "k2", &args, async {
        fx.partners
            .feedback_to_task(&acx, &c.key, p.id, fid, cmd(json!({})))
            .await
            .map(|_| ())
    })
    .await;
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.log_feedback",
        "k2",
        &args,
        || async {
            fx.partners
                .feedback_to_task(&acx, &c.key, p.id, fid, cmd(json!({})))
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.tasks.created().len(), 1);
    assert!(
        r["task_key"].as_str().is_some_and(|k| k.starts_with("T-")),
        "{r}"
    );
    // Route to the product space.
    let args =
        json!({"campaign": c.key, "partner_id": p.id, "feedback_id": fid, "route": "product"});
    lost(&fx, &acx, "campaigns.log_feedback", "k3", &args, async {
        fx.partners
            .feedback_to_product(&acx, &c.key, p.id, fid)
            .await
            .map(|_| ())
    })
    .await;
    let r = guarded(
        &fx.deps,
        &acx,
        "campaigns.log_feedback",
        "k3",
        &args,
        || async {
            fx.partners
                .feedback_to_product(&acx, &c.key, p.id, fid)
                .await
                .map(|_| json!({}))
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.notes.pages().len(), 1);
    assert!(r["product_note_key"].as_str().is_some(), "{r}");
    assert!(
        !r.to_string().contains("Great"),
        "a stored result holds no text: {r}"
    );
}
