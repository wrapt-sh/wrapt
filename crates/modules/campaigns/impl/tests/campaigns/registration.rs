//! The module's registration items: prefix, link kinds, settings, the registry source.

use futures_util::TryStreamExt;
use wrapt_core::refs::Prefix;
use wrapt_graph::EntityState;

use crate::support::{Fx, member};

#[tokio::test]
async fn the_prefix_is_mc_and_keys_count_up() {
    let fx = Fx::new().await;
    let a = fx.draft(&member(1), "First one").await;
    let b = fx.draft(&member(1), "Second one").await;
    assert!(a.key.starts_with("MC-"), "{}", a.key);
    let n = |k: &str| k.trim_start_matches("MC-").parse::<u64>().unwrap();
    assert_eq!(n(&b.key), n(&a.key) + 1);
    assert_eq!(wrapt_campaigns_api::PREFIX, Prefix::new("MC"));
}

#[test]
fn the_graph_declares_the_campaign_link_kinds() {
    let g = wrapt_campaigns::module_graph();
    let kinds: Vec<&str> = g.link_kinds.iter().map(|k| k.kind).collect();
    assert_eq!(kinds, ["sourced_from", "partner_of"]);
    assert_eq!(g.prefixes.len(), 1);
    assert!(!g.prefixes[0].autodetect);
}

#[tokio::test]
async fn the_kill_switch_is_a_registered_gate_on_by_default() {
    let specs = wrapt_campaigns::settings();
    assert_eq!(specs.len(), 9);
    assert_eq!(wrapt_campaigns::ENABLED.name(), "campaigns.enabled");
    assert_eq!(wrapt_campaigns::LINK_HOSTS.name(), "campaigns.link_hosts");
    let fx = Fx::new().await;
    assert!(
        fx.deps
            .settings
            .is_on(&wrapt_campaigns::ENABLED, &member(1))
    );
}

#[tokio::test]
async fn the_registry_source_lists_every_campaign_with_its_state() {
    let fx = Fx::new().await;
    let a = fx.draft(&member(1), "Visible in the registry").await;
    let b = fx.live(&member(1), "Live in the registry").await;
    let rows: Vec<_> = wrapt_campaigns::registry_source(fx.test.db().clone())
        .registry_rows(None)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let find =
        |id: wrapt_campaigns_api::CampaignId| rows.iter().find(|r| r.id == id.as_uuid()).unwrap();
    assert_eq!(find(a.id).title, "Visible in the registry");
    assert_eq!(find(a.id).chip_state.as_deref(), Some("draft"));
    assert_eq!(find(b.id).chip_state.as_deref(), Some("live"));
    assert!(rows.iter().all(|r| r.state == EntityState::Active));
}

#[tokio::test]
async fn the_graph_registry_agrees_with_the_module_rows_after_every_kind_of_write() {
    let fx = Fx::new().await;
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let a = fx.draft(&owner, "Graph agreement").await;
    let b = fx.live(&owner, "Graph agreement live").await;
    let c = fx.draft(&owner, "Graph agreement gone").await;
    fx.service
        .update(
            &cx,
            &a.key,
            crate::support::patch(serde_json::json!({
                "name": "Graph agreement renamed", "visibility": "restricted"
            })),
            None,
        )
        .await
        .unwrap();
    fx.service
        .delete(&fx.cx(crate::support::admin(2)), &c.key, None)
        .await
        .unwrap();
    let _ = b;
    let report = fx
        .graph
        .check_consistency(
            fx.test.db(),
            &fx.cx(crate::support::admin(1)),
            &[wrapt_campaigns::registry_source(fx.test.db().clone())],
        )
        .await
        .unwrap();
    assert!(report.is_consistent(), "{report:?}");
    assert_eq!(report.module("campaigns").unwrap().checked, 3);
}
