//! The outbound client and the health job of the service tier (PL8 T4, D3, D8): loopback is
//! reachable only at the exact host and port of the approved endpoint of an enabled plugin, a
//! redirect is not followed, an oversize body is cut, a slow service times out, and the health
//! check marks a plugin unhealthy and back. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::fake_service::FakeService;
use support::service::{ID, Sw, perms};
use url::Url;
use wrapt_egress_api::DenyReason;
use wrapt_plugins::{ApprovedEndpoint, ServiceCallError, ServiceClient, ServiceRequest};
use wrapt_plugins_api::{PluginServiceTier, PluginsService};

async fn sw() -> Sw {
    Sw::start(perms(&[], &[])).await
}

#[tokio::test]
async fn the_approved_loopback_endpoint_is_reached_and_the_request_carries_no_credentials_of_ours()
{
    let s = sw().await;
    let r =
        s.w.plugins
            .service_call(&s.w.admin(), ID, &ServiceRequest::get("/healthz"))
            .await
            .unwrap();
    assert_eq!(r.status, 200);
    let seen = s.svc.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/healthz");
    assert!(seen[0].header("authorization").is_none());
}

#[tokio::test]
async fn another_loopback_port_is_refused_even_with_an_approved_endpoint() {
    let s = sw().await;
    let other = FakeService::start().await;
    let approved = ApprovedEndpoint::of(&Url::parse(&s.svc.endpoint()).unwrap()).unwrap();
    let url = Url::parse(&format!("{}/healthz", other.endpoint())).unwrap();
    let e = ServiceClient
        .send(&url, Some(&approved), &ServiceRequest::get("/healthz"))
        .await
        .unwrap_err();
    assert_eq!(e, ServiceCallError::Refused(DenyReason::ForbiddenAddress));
    assert!(other.requests().is_empty());
    // Without any approval not even the first one is reachable.
    let own = Url::parse(&format!("{}/healthz", s.svc.endpoint())).unwrap();
    let e = ServiceClient
        .send(&own, None, &ServiceRequest::get("/healthz"))
        .await
        .unwrap_err();
    assert_eq!(e, ServiceCallError::Refused(DenyReason::ForbiddenAddress));
    // And the exact approved port works.
    let ok = ServiceClient
        .send(&own, Some(&approved), &ServiceRequest::get("/healthz"))
        .await
        .unwrap();
    assert_eq!(ok.status, 200);
}

#[tokio::test]
async fn a_disabled_plugin_is_not_called() {
    let s = sw().await;
    s.w.plugins.disable(&s.w.admin(), ID).await.unwrap();
    s.svc.clear();
    let e =
        s.w.plugins
            .service_call(&s.w.admin(), ID, &ServiceRequest::get("/healthz"))
            .await
            .unwrap_err();
    assert_eq!(e, ServiceCallError::NotApproved);
    assert!(s.svc.requests().is_empty());
    let e =
        s.w.plugins
            .service_call(&s.w.admin(), "no-such-plugin", &ServiceRequest::get("/"))
            .await
            .unwrap_err();
    assert_eq!(e, ServiceCallError::NotApproved);
}

#[tokio::test]
async fn a_redirect_is_returned_and_never_followed() {
    let s = sw().await;
    let elsewhere = FakeService::start().await;
    s.svc
        .behave(|b| b.redirect_to = Some(format!("{}/healthz", elsewhere.endpoint())));
    let r =
        s.w.plugins
            .service_call(&s.w.admin(), ID, &ServiceRequest::get("/redirect"))
            .await
            .unwrap();
    assert_eq!(r.status, 302);
    assert!(elsewhere.requests().is_empty());
}

#[tokio::test]
async fn an_oversize_body_is_cut_at_the_cap() {
    let s = sw().await;
    s.svc.behave(|b| b.big_bytes = 200_000);
    let r =
        s.w.plugins
            .service_call(
                &s.w.admin(),
                ID,
                &ServiceRequest::get("/big").max_response(1000),
            )
            .await
            .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body.len(), 1000);
    assert!(r.truncated);
}

#[tokio::test]
async fn a_slow_service_times_out() {
    let s = sw().await;
    s.svc.behave(|b| b.delay_ms = 600);
    let e =
        s.w.plugins
            .service_call(
                &s.w.admin(),
                ID,
                &ServiceRequest::get("/healthz").timeout(Duration::from_millis(100)),
            )
            .await
            .unwrap_err();
    assert_eq!(e, ServiceCallError::Timeout);
}

#[tokio::test]
async fn install_checks_health_once_and_the_job_marks_unhealthy_and_recovers() {
    let s = sw().await;
    // The install did a best-effort first check against the fake.
    let h = s.w.plugins.service_health(&s.w.admin(), ID).await.unwrap();
    assert_eq!(h.status, "healthy");
    assert!(h.checked_at.is_some());

    s.svc.fail_with(Some(500));
    s.advance(60);
    let report = s.w.plugins.check_health(&s.w.admin()).await.unwrap();
    assert_eq!(
        (report.checked, report.healthy, report.unhealthy),
        (1, 0, 1)
    );
    let h = s.w.plugins.service_health(&s.w.admin(), ID).await.unwrap();
    assert_eq!(h.status, "unhealthy");
    assert_eq!(h.consecutive_failures, 1);
    assert_eq!(h.last_error.as_deref(), Some("status 500"));
    assert_eq!(h.checked_at, Some(s.now()));

    s.advance(60);
    s.w.plugins.check_health(&s.w.admin()).await.unwrap();
    let h = s.w.plugins.service_health(&s.w.admin(), ID).await.unwrap();
    assert_eq!(h.consecutive_failures, 2);

    s.svc.fail_with(None);
    s.advance(60);
    s.w.plugins.check_health(&s.w.admin()).await.unwrap();
    let h = s.w.plugins.service_health(&s.w.admin(), ID).await.unwrap();
    assert_eq!((h.status.as_str(), h.consecutive_failures), ("healthy", 0));
    assert!(h.last_error.is_none());

    // A plugin that is not enabled is not checked.
    s.w.plugins.disable(&s.w.admin(), ID).await.unwrap();
    let report = s.w.plugins.check_health(&s.w.admin()).await.unwrap();
    assert_eq!(report.checked, 0);
}

#[tokio::test]
async fn an_unreachable_service_never_fails_the_install_and_shows_unhealthy() {
    // Nothing listens on the endpoint: the fake is dropped before the plugin is installed.
    let s = sw().await;
    drop(s.svc);
    s.w.plugins.disable(&s.w.admin(), ID).await.unwrap();
    // Enabling checks health after commit and must succeed though the service is gone.
    let view = s.w.plugins.enable(&s.w.admin(), ID).await.unwrap();
    assert_eq!(view.state, wrapt_plugins_api::PluginState::Enabled);
    let h = s.w.plugins.service_health(&s.w.admin(), ID).await.unwrap();
    assert_eq!(h.status, "unhealthy");
}
