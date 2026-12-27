//! `GoogleCalendar::instances` (SV3b D14).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use support::*;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_integrations_api::domain::GoogleCalendar;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::error::IntegrationsError;
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectionInfo, Host};

struct FakeHost {
    ctx: ConnCtx,
}

#[async_trait]
impl Host for FakeHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        assert_eq!(provider, "google");
        Ok(match selector {
            ConnSelector::Id(id) if id == self.ctx.connection.id => Some(self.ctx.clone()),
            _ => None,
        })
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(vec![self.ctx.connection.clone()])
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _metadata: Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

async fn setup(page_size: u32) -> (World, Arc<dyn GoogleCalendar>) {
    let w = World::with_settings(move |s| s.page_size = page_size).await;
    let cx = w.conn_ctx_at("2026-11-02T09:00:00Z");
    w.connector.bind_host(Arc::new(FakeHost { ctx: cx }));
    let calendar = w.connector.calendar();
    (w, calendar)
}

fn member(w: &World) -> Ctx {
    let user = UserId::new();
    Ctx::builder(
        Actor::User { user_id: user },
        Principal::new(user, Role::Member, PrincipalKind::Session),
        w.clock.clone(),
    )
    .build()
    .unwrap()
}

#[tokio::test]
async fn instances_pages_and_filters_to_the_window() {
    let (w, calendar) = setup(2).await;
    let got = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "evt-weekly-sync",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await
        .unwrap();
    // Weekly Mondays 15:00Z from 2025-11-03: Nov 2, 9 (moved), 16 (cancelled), 23 and 30.
    let ids: Vec<_> = got.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids.len(), 5, "{ids:?}");
    assert!(ids.contains(&"evt-weekly-sync_20261109T150000Z"));
    assert!(got.iter().any(|e| e.status == "cancelled"), "showDeleted");
    assert!(
        w.fake
            .requests()
            .iter()
            .filter(|r| r.path.ends_with("/instances"))
            .count()
            >= 2
    );
    let q = w
        .fake
        .requests()
        .into_iter()
        .find(|r| r.path.ends_with("/instances"))
        .unwrap()
        .query_pairs();
    assert_eq!(q["showDeleted"], "true");
    assert_eq!(q["maxResults"], "2");
    assert_eq!(q["timeMin"], "2026-11-01T00:00:00Z");
    assert_eq!(q["timeMax"], "2026-12-01T00:00:00Z");
    assert!(
        w.gate
            .keys()
            .iter()
            .all(|(k, n)| k == "google:calendar" && *n == 1200)
    );
}

#[tokio::test]
async fn instances_of_a_private_series_are_minimised() {
    let (w, calendar) = setup(250).await;
    w.fake.add_event(json!({
        "id": "evt-private-series", "status": "confirmed", "visibility": "private",
        "summary": "Secret standing meeting", "description": "do not leak",
        "start": {"dateTime": "2026-11-02T12:00:00Z", "timeZone": "UTC"},
        "end": {"dateTime": "2026-11-02T12:30:00Z", "timeZone": "UTC"},
        "recurrence": ["RRULE:FREQ=DAILY"],
        "attendees": [{"email": "jon@northwind.example"}]
    }));
    let got = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "evt-private-series",
            ts("2026-11-02T00:00:00Z"),
            ts("2026-11-05T00:00:00Z"),
        )
        .await
        .unwrap();
    assert!(!got.is_empty());
    for e in &got {
        assert!(e.minimized);
        assert_eq!(e.summary, None);
        assert_eq!(e.description, None);
        assert!(e.attendees.is_empty());
    }
}

#[tokio::test]
async fn a_member_is_forbidden() {
    let (w, calendar) = setup(250).await;
    let result = calendar
        .instances(
            &member(&w),
            w.conn_id,
            "evt-weekly-sync",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::Forbidden)),
        "{result:?}"
    );
    assert!(w.fake.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_connection_is_not_found() {
    let (w, calendar) = setup(250).await;
    let result = calendar
        .instances(
            &w.ctx(),
            ConnectionId::new(),
            "evt-weekly-sync",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::NotFound)),
        "{result:?}"
    );
}

#[tokio::test]
async fn no_host_is_provider_unavailable() {
    let w = World::new().await;
    let result = w
        .connector
        .calendar()
        .instances(
            &w.ctx(),
            w.conn_id,
            "x",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::ProviderUnavailable)),
        "{result:?}"
    );
}

#[tokio::test]
async fn google_404_is_not_found() {
    let (w, calendar) = setup(250).await;
    let result = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "no-such-series",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::NotFound)),
        "{result:?}"
    );
}

#[tokio::test]
async fn an_event_id_is_url_encoded() {
    let (w, calendar) = setup(250).await;
    let _ = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "a/b c",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    let record = w.fake.requests().into_iter().next().unwrap();
    assert!(record.path.contains("a%2Fb%20c"), "{}", record.path);
}

#[tokio::test]
async fn rate_limited_is_provider_unavailable() {
    let (w, calendar) = setup(250).await;
    w.fake.rate_limit_next(1);
    let result = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "evt-weekly-sync",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::ProviderUnavailable)),
        "{result:?}"
    );
}

#[tokio::test]
async fn invalid_grant_is_provider_rejected() {
    let (w, calendar) = setup(250).await;
    w.fake.revoke_calendar_access();
    let result = calendar
        .instances(
            &w.ctx(),
            w.conn_id,
            "evt-weekly-sync",
            ts("2026-11-01T00:00:00Z"),
            ts("2026-12-01T00:00:00Z"),
        )
        .await;
    assert!(
        matches!(result, Err(IntegrationsError::ProviderRejected(_))),
        "{result:?}"
    );
}
