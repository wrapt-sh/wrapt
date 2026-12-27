//! C18 `CampaignsReads`: the REST access rules through the read contract.

use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns_api::{Basis, Campaign, CampaignsError, CampaignsReads, NewSpend};
use wrapt_core::principal::{DataClass, DataClassSet, Principal};

use crate::support::{Fx, admin, cmd, create, guest, member, patch, user};

fn reads(fx: &Fx) -> std::sync::Arc<dyn CampaignsReads> {
    wrapt_campaigns::campaigns_reads(fx.deps.clone())
}

fn pii(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]))
}

async fn lead(
    fx: &Fx,
    campaign: &Campaign,
    person: &str,
    company: Option<&str>,
    basis: &str,
    at: &str,
) {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, company_key, basis, created_at, last_touch_at) \
         VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $6::timestamptz)",
    )
    .bind(Uuid::now_v7())
    .bind(campaign.id.as_uuid())
    .bind(person)
    .bind(company)
    .bind(basis)
    .bind(at)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn restricted(fx: &Fx, name: &str) -> Campaign {
    fx.service
        .create(
            &fx.cx(member(1)),
            create(json!({"name": name, "visibility": "restricted"})),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_restricted_campaign_is_invisible_through_every_read() {
    let fx = Fx::new().await;
    let r = reads(&fx);
    let open = fx.live(&member(1), "Open").await;
    let secret = restricted(&fx, "Secret").await;
    fx.force_status(&secret.key, "live").await;
    lead(
        &fx,
        &open,
        "P-1",
        Some("C-1"),
        "touch",
        "2026-11-02T10:00:00Z",
    )
    .await;
    lead(
        &fx,
        &secret,
        "P-1",
        Some("C-1"),
        "manual",
        "2026-11-03T10:00:00Z",
    )
    .await;
    for p in [member(2), admin(4), guest(3)] {
        let cx = fx.cx(p);
        assert_eq!(
            r.campaign(&cx, &secret.key).await.unwrap_err(),
            CampaignsError::NotFound
        );
        assert_eq!(
            r.headline(&cx, &secret.key).await.unwrap_err(),
            CampaignsError::NotFound
        );
    }
    let outsider = fx.cx(member(2));
    let keys: Vec<String> = r
        .list_active(&outsider)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.key)
        .collect();
    assert_eq!(keys, vec![open.key.clone()]);
    for t in [
        r.touches_for_person(&outsider, "P-1").await.unwrap(),
        r.touches_for_company(&outsider, "C-1").await.unwrap(),
    ] {
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].campaign_key, open.key);
    }
    // The owner sees both.
    let owner = fx.cx(member(1));
    assert_eq!(r.list_active(&owner).await.unwrap().len(), 2);
    assert_eq!(r.touches_for_person(&owner, "P-1").await.unwrap().len(), 2);
    assert_eq!(
        r.campaign(&owner, &secret.key).await.unwrap().key,
        secret.key
    );
}

#[tokio::test]
async fn people_are_named_only_with_crm_pii_while_counts_and_names_are_not_personal() {
    let fx = Fx::new().await;
    let r = reads(&fx);
    let c = fx.live(&member(1), "Webinar").await;
    lead(&fx, &c, "P-1", Some("C-7"), "touch", "2026-11-02T10:00:00Z").await;
    lead(&fx, &c, "P-2", Some("C-7"), "code", "2026-11-04T10:00:00Z").await;
    let plain = r
        .touches_for_company(&fx.cx(member(2)), "C-7")
        .await
        .unwrap();
    assert_eq!(plain.len(), 1);
    assert_eq!(plain[0].campaign_name, "Webinar");
    assert_eq!(plain[0].leads, 2);
    assert!(plain[0].people.is_empty());
    assert_eq!(plain[0].bases, vec![Basis::Code, Basis::Touch]);
    let named = r.touches_for_company(&fx.cx(pii(2)), "C-7").await.unwrap();
    assert_eq!(named[0].people, vec!["P-1".to_owned(), "P-2".to_owned()]);
    let one = r.touches_for_person(&fx.cx(pii(2)), "P-2").await.unwrap();
    assert_eq!(one[0].people, vec!["P-2".to_owned()]);
    assert_eq!(
        r.touches_for_person(&fx.cx(member(2)), "P-3")
            .await
            .unwrap(),
        vec![]
    );
    assert!(matches!(
        r.touches_for_person(&fx.cx(member(2)), "C-1").await,
        Err(CampaignsError::Invalid(_))
    ));
}

#[tokio::test]
async fn retracted_links_are_not_touches() {
    let fx = Fx::new().await;
    let r = reads(&fx);
    let c = fx.live(&member(1), "Gone soon").await;
    lead(&fx, &c, "P-1", None, "touch", "2026-11-02T10:00:00Z").await;
    sqlx::query("UPDATE campaigns.lead_link SET retracted_at = now() WHERE person_key = 'P-1'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(
        r.touches_for_person(&fx.cx(member(1)), "P-1")
            .await
            .unwrap()
            .is_empty()
    );
}

fn spend(v: serde_json::Value) -> NewSpend {
    cmd(v)
}

#[tokio::test]
async fn the_headline_has_a_cost_per_lead_only_with_spend_and_leads() {
    let fx = Fx::new().await;
    let r = reads(&fx);
    let owner = fx.cx(member(1));
    let c = fx.live(&member(1), "Costed").await;
    let h = r.headline(&owner, &c.key).await.unwrap();
    assert_eq!(
        (h.cost_per_lead.clone(), h.leads, h.spend.clone()),
        (None, 0, None)
    );
    assert_eq!(
        h.goal.as_ref().map(|g| g.metric_key.as_str()),
        Some("MET-1")
    );
    // Spend but no lead.
    fx.service
        .add_spend(
            &owner,
            &c.key,
            spend(
                json!({"date": "2026-11-02", "amount": {"amount_minor": 1000, "currency": "USD"}}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        r.headline(&owner, &c.key).await.unwrap().cost_per_lead,
        None
    );
    // Spend and leads, one currency.
    lead(&fx, &c, "P-1", None, "touch", "2026-11-02T10:00:00Z").await;
    lead(&fx, &c, "P-2", None, "touch", "2026-11-02T11:00:00Z").await;
    let h = r.headline(&owner, &c.key).await.unwrap();
    assert_eq!(h.leads, 2);
    assert_eq!(h.cost_per_lead.as_ref().map(|m| m.amount_minor), Some(500));
}

#[tokio::test]
async fn the_kill_switch_and_a_guest_apply_to_the_reads() {
    let fx = Fx::new().await;
    let r = reads(&fx);
    let c = fx.draft(&member(1), "Switch").await;
    assert_eq!(
        r.list_active(&fx.cx(guest(3))).await.unwrap_err(),
        CampaignsError::Forbidden
    );
    fx.gate(false).await;
    for e in [
        r.campaign(&fx.cx(member(1)), &c.key).await.unwrap_err(),
        r.list_active(&fx.cx(member(1))).await.unwrap_err(),
        r.touches_for_person(&fx.cx(member(1)), "P-1")
            .await
            .unwrap_err(),
    ] {
        assert_eq!(e, CampaignsError::Disabled);
    }
    let _ = (user(1), patch(json!({})));
}
