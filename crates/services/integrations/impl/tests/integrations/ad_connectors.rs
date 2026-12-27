//! The ad-connector catalog port (CM6d): a provider whose descriptor lists a stream named
//! `<platform>_ad_report_day` is an ad connector; `installed` follows the provider gate (the
//! catalog's `configured`) and `connected` is whether an organization connection exists. Other
//! providers never appear, and an unbound handle answers an empty list.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use support::World;
use wrapt_integrations::testing::FakeConnector;
use wrapt_integrations_api::ads::{
    AdConnector, AdConnectorCatalog as _, AdConnectorHandle, ad_stream_platform,
};

fn connectors() -> Vec<Arc<dyn wrapt_integrations_api::sdk::Connector>> {
    vec![
        FakeConnector::with_streams("meta_ads", "Meta Ads", &["meta_ad_report_day"]),
        FakeConnector::with_streams("google_ads", "Google Ads", &["google_ad_report_day"]),
        FakeConnector::with_streams("li_ads", "LinkedIn Ads", &["linkedin_ad_report_day"]),
    ]
}

fn row(list: &[AdConnector], provider: &str) -> AdConnector {
    list.iter()
        .find(|c| c.provider == provider)
        .unwrap()
        .clone()
}

#[test]
fn the_stream_name_helper_reads_the_platform_and_nothing_else() {
    assert_eq!(ad_stream_platform("meta_ad_report_day"), Some("meta"));
    assert_eq!(
        ad_stream_platform("linkedin_ad_report_day"),
        Some("linkedin")
    );
    assert_eq!(ad_stream_platform("_ad_report_day"), None);
    assert_eq!(ad_stream_platform("github_pull_request"), None);
    assert_eq!(ad_stream_platform("meta_ad_report_day_extra"), None);
}

#[tokio::test]
async fn installed_follows_the_gate_connected_follows_an_org_connection_and_others_are_absent() {
    let w = World::with_extra(connectors()).await;
    let open = Arc::new(AtomicBool::new(true));
    let flag = open.clone();
    // Google Ads is not installed (its plugin is not active); the others are.
    w.svc.bind_provider_gate(Arc::new(move |provider| {
        provider != "google_ads" || flag.load(Ordering::SeqCst)
    }));
    open.store(false, Ordering::SeqCst);
    w.connect("meta_ads", json!({})).await;

    let list = w.svc.ad_connectors(&w.member()).await.unwrap();
    let providers: Vec<_> = list.iter().map(|c| c.provider.as_str()).collect();
    assert_eq!(
        providers,
        ["meta_ads", "google_ads", "li_ads"],
        "no fake or github row"
    );
    let meta = row(&list, "meta_ads");
    assert_eq!(
        (
            meta.name.as_str(),
            meta.platform.as_str(),
            meta.installed,
            meta.connected
        ),
        ("Meta Ads", "meta", true, true)
    );
    let google = row(&list, "google_ads");
    assert_eq!(
        (google.platform.as_str(), google.installed, google.connected),
        ("google", false, false)
    );
    let linkedin = row(&list, "li_ads");
    assert_eq!(
        (
            linkedin.platform.as_str(),
            linkedin.installed,
            linkedin.connected
        ),
        ("linkedin", true, false),
        "installed but not connected"
    );

    // Installing the plugin again flips only `installed`.
    open.store(true, Ordering::SeqCst);
    let list = w.svc.ad_connectors(&w.member()).await.unwrap();
    assert!(row(&list, "google_ads").installed);
}

#[tokio::test]
async fn connected_turns_true_with_an_org_connection() {
    let extra: Vec<Arc<dyn wrapt_integrations_api::sdk::Connector>> =
        vec![FakeConnector::with_streams(
            "meta_ads",
            "Meta Ads",
            &["meta_ad_report_day"],
        )];
    let w = World::with_extra(extra).await;
    let list = w.svc.ad_connectors(&w.member()).await.unwrap();
    assert!(!row(&list, "meta_ads").connected);
    w.connect("meta_ads", json!({})).await;
    let list = w.svc.ad_connectors(&w.member()).await.unwrap();
    assert!(row(&list, "meta_ads").connected);
}

#[tokio::test]
async fn an_unbound_handle_answers_an_empty_list_and_a_bound_one_the_service() {
    let w = World::with_extra(connectors()).await;
    let handle = AdConnectorHandle::new();
    assert!(!handle.is_bound());
    assert!(
        handle
            .get()
            .ad_connectors(&w.member())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(handle.set(Arc::new(w.svc.clone())));
    assert!(handle.is_bound());
    assert!(!handle.set(Arc::new(w.svc.clone())), "bound once");
    assert_eq!(
        handle.get().ad_connectors(&w.member()).await.unwrap().len(),
        3
    );
}
