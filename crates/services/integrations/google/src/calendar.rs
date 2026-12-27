//! `GoogleCalendar::instances` (SV3b D14): a series' instances for Meetings, read through the
//! connection's own grant.

use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::domain::GoogleCalendar;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::error::IntegrationsError;
use wrapt_integrations_api::events::GoogleCalendarEvent;
use wrapt_integrations_api::sdk::{ConnSelector, ConnectorError};

use crate::client::{Client, Surface, Via};
use crate::connector::{GoogleConnector, PROVIDER};
use crate::minimize::map_event;
use crate::model::EventsPage;
use crate::sync::CALENDAR;

/// Pages read at most.
const MAX_PAGES: usize = 20;

fn failure(error: ConnectorError) -> IntegrationsError {
    match error {
        ConnectorError::NotFound => IntegrationsError::NotFound,
        ConnectorError::InvalidGrant(code) | ConnectorError::Revoked(code) => {
            IntegrationsError::ProviderRejected(code)
        }
        ConnectorError::Unauthorized => {
            IntegrationsError::ProviderRejected("unauthorized".to_owned())
        }
        ConnectorError::RateLimited { .. }
        | ConnectorError::Unavailable { .. }
        | ConnectorError::Transient(_)
        | ConnectorError::Permanent { .. } => IntegrationsError::ProviderUnavailable,
        _ => IntegrationsError::ProviderUnavailable,
    }
}

impl GoogleConnector {
    /// This connector as the [`GoogleCalendar`] domain trait.
    #[must_use]
    pub fn calendar(self: &Arc<Self>) -> Arc<dyn GoogleCalendar> {
        self.clone()
    }
}

#[async_trait]
impl GoogleCalendar for GoogleConnector {
    async fn instances(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        event_id: &str,
        time_min: Timestamp,
        time_max: Timestamp,
    ) -> Result<Vec<GoogleCalendarEvent>, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        let host = self
            .host()
            .ok_or(IntegrationsError::ProviderUnavailable)?
            .clone();
        let conn = host
            .conn_ctx(cx, PROVIDER, ConnSelector::Id(connection_id))
            .await?
            .ok_or(IntegrationsError::NotFound)?;
        let via = Via {
            gate: conn.gate.as_ref(),
            now: conn.now,
        };
        let mut out = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut query = vec![
                ("timeMin", time_min.to_string()),
                ("timeMax", time_max.to_string()),
                ("showDeleted", "true".to_owned()),
                ("maxResults", self.settings().page_size.to_string()),
            ];
            if let Some(token) = &page_token {
                query.push(("pageToken", token.clone()));
            }
            let url = Client::url(
                &self.settings().api_base_url,
                &[
                    "calendar",
                    "v3",
                    "calendars",
                    CALENDAR,
                    "events",
                    event_id,
                    "instances",
                ],
                &query,
            );
            let reply = self
                .client()
                .with_tokens(
                    conn.tokens.as_ref(),
                    via,
                    Surface::Calendar,
                    Method::GET,
                    &url,
                    None,
                )
                .await
                .map_err(failure)?;
            let page: EventsPage = reply.json().map_err(failure)?;
            out.extend(page.events().iter().map(map_event));
            page_token = page.next_page_token.filter(|t| !t.is_empty());
            if page_token.is_none() {
                break;
            }
        }
        Ok(out)
    }
}
