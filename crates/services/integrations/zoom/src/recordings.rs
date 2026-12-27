//! `ZoomRecordings` (CC1b D7): the recording of a meeting instance and the streamed download of
//! its files, read through the organisation's Zoom connection.
//!
//! * Callers: system and service-account contexts only.
//! * `recording` reads `GET /meetings/{uuid}/recordings`; a UUID that starts with `/` or contains
//!   `//` is double URL-encoded ([`encode_uuid`](crate::client::encode_uuid)).
//! * `download` re-reads the recording for the file's fresh `download_url`, then streams it with
//!   the bearer token; redirects are followed only to `https` hosts and the token is not sent to
//!   another host (see [`Client::download`](crate::client::Client::download)).
//! * Failures are answers or [`IntegrationsError`]s; they never change the connection's status
//!   (a refused token mint does, in the core's refresh path).

use std::sync::Arc;

use async_trait::async_trait;
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::ByteStream;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::ZoomRecordings;
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectorError};
use wrapt_integrations_api::zoom::ZoomRecordingRead;

use crate::client::REDIRECT_REFUSED;
use crate::config::validate_base_url;
use crate::connector::{PROVIDER, ZoomConnector};

fn failure(error: ConnectorError) -> IntegrationsError {
    match error {
        ConnectorError::NotFound => IntegrationsError::NotFound,
        ConnectorError::InvalidGrant(_)
        | ConnectorError::Revoked(_)
        | ConnectorError::Unauthorized => {
            IntegrationsError::ProviderRejected("zoom_app_rejected".to_owned())
        }
        ConnectorError::Permanent { code, .. } if code == REDIRECT_REFUSED => {
            IntegrationsError::ProviderRejected(code)
        }
        ConnectorError::Permanent { code, .. } if code == "http_403" => {
            IntegrationsError::ProviderRejected("forbidden".to_owned())
        }
        ConnectorError::Permanent { code, .. } if code == "bad_response" => {
            IntegrationsError::ProviderRejected(code)
        }
        ConnectorError::Permanent { .. } => {
            IntegrationsError::ProviderRejected("request_refused".to_owned())
        }
        _ => IntegrationsError::ProviderUnavailable,
    }
}

impl ZoomConnector {
    async fn conn_for(&self, cx: &Ctx) -> Result<ConnCtx, IntegrationsError> {
        if !matches!(
            cx.principal().kind,
            PrincipalKind::System | PrincipalKind::ServiceAccount
        ) {
            return Err(IntegrationsError::Forbidden);
        }
        let host = self
            .host
            .get()
            .ok_or(IntegrationsError::ProviderUnavailable)?
            .clone();
        host.conn_ctx(cx, PROVIDER, ConnSelector::FirstActive)
            .await?
            .ok_or(IntegrationsError::ProviderUnavailable)
    }
}

#[async_trait]
impl ZoomRecordings for ZoomConnector {
    async fn recording(
        &self,
        cx: &Ctx,
        meeting_uuid: &str,
    ) -> Result<ZoomRecordingRead, IntegrationsError> {
        let conn = self.conn_for(cx).await?;
        let via = self.via(&conn);
        match self.client.meeting_recordings(&via, meeting_uuid).await {
            Ok(meeting) => meeting
                .to_domain()
                .map(ZoomRecordingRead::Found)
                .ok_or_else(|| IntegrationsError::ProviderRejected("bad_response".to_owned())),
            Err(ConnectorError::NotFound) => Ok(ZoomRecordingRead::NotFound),
            Err(error) => Err(failure(error)),
        }
    }

    async fn download(
        &self,
        cx: &Ctx,
        meeting_uuid: &str,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        let conn = self.conn_for(cx).await?;
        let via = self.via(&conn);
        let meeting = self
            .client
            .meeting_recordings(&via, meeting_uuid)
            .await
            .map_err(failure)?;
        let file = meeting
            .recording_files
            .iter()
            .find(|f| f.id == file_id)
            .ok_or(IntegrationsError::NotFound)?;
        if !file.is_completed() {
            // Zoom is still processing it: try again later.
            return Err(IntegrationsError::ProviderUnavailable);
        }
        let url = file
            .download_url
            .as_deref()
            .and_then(|u| Url::parse(u).ok())
            .filter(|u| validate_base_url(u).is_ok())
            .ok_or_else(|| IntegrationsError::ProviderRejected("bad_download_url".to_owned()))?;
        self.client.download(&via, &url).await.map_err(failure)
    }

    async fn meeting_in_account(
        &self,
        cx: &Ctx,
        meeting_id: i64,
    ) -> Result<Option<bool>, IntegrationsError> {
        let conn = self.conn_for(cx).await?;
        let via = self.via(&conn);
        Ok(match self.client.meeting_exists(&via, meeting_id).await {
            Ok(()) => Some(true),
            Err(ConnectorError::NotFound) => Some(false),
            Err(_) => None,
        })
    }
}

/// Keeps the `Arc` import honest for callers that build the trait object.
#[allow(dead_code)]
fn _assert_object_safe(connector: Arc<ZoomConnector>) -> Arc<dyn ZoomRecordings> {
    connector
}
