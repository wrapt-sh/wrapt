//! `GoogleMeetRecordings` (CC1b D6): Drive file metadata and the streamed download of a Meet
//! recording, read through the connection that found it.

use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::domain::GoogleMeetRecordings;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::error::IntegrationsError;
use wrapt_integrations_api::meet::{ByteStream, DriveFileMeta, DriveFileRead};
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectorError};

use crate::client::{Client, Surface, Via};
use crate::connector::{GoogleConnector, PROVIDER};

/// The fields asked of `files.get`: never the name.
const FIELDS: &str = "id,mimeType,size,md5Checksum,trashed,videoMediaMetadata(durationMillis)";

fn failure(error: ConnectorError) -> IntegrationsError {
    match error {
        ConnectorError::NotFound => IntegrationsError::NotFound,
        ConnectorError::InvalidGrant(code) | ConnectorError::Revoked(code) => {
            IntegrationsError::ProviderRejected(code)
        }
        ConnectorError::Unauthorized => {
            IntegrationsError::ProviderRejected("unauthorized".to_owned())
        }
        ConnectorError::Permanent { code, .. } if code == "http_403" => {
            IntegrationsError::ProviderRejected("forbidden".to_owned())
        }
        _ => IntegrationsError::ProviderUnavailable,
    }
}

impl GoogleConnector {
    /// This connector as the [`GoogleMeetRecordings`] domain trait.
    #[must_use]
    pub fn meet_recordings(self: &Arc<Self>) -> Arc<dyn GoogleMeetRecordings> {
        self.clone()
    }

    async fn conn_for(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
    ) -> Result<ConnCtx, IntegrationsError> {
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
        host.conn_ctx(cx, PROVIDER, ConnSelector::Id(connection_id))
            .await?
            .ok_or(IntegrationsError::NotFound)
    }
}

fn number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

#[async_trait]
impl GoogleMeetRecordings for GoogleConnector {
    async fn drive_file(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<DriveFileRead, IntegrationsError> {
        let conn = self.conn_for(cx, connection_id).await?;
        let url = Client::url(
            &self.settings().drive_base_url,
            &["drive", "v3", "files", file_id],
            &[
                ("fields", FIELDS.to_owned()),
                ("supportsAllDrives", "true".to_owned()),
            ],
        );
        let reply = self
            .client()
            .with_tokens(
                conn.tokens.as_ref(),
                Via {
                    gate: conn.gate.as_ref(),
                    now: conn.now,
                },
                Surface::Drive,
                Method::GET,
                &url,
                None,
            )
            .await;
        let reply = match reply {
            Ok(reply) => reply,
            Err(ConnectorError::NotFound) => return Ok(DriveFileRead::NotFound),
            Err(ConnectorError::Permanent { code, .. }) if code == "http_403" => {
                return Ok(DriveFileRead::Forbidden);
            }
            Err(error) => return Err(failure(error)),
        };
        let body: Value = reply.json().map_err(failure)?;
        Ok(DriveFileRead::Found(DriveFileMeta {
            size: number(&body["size"]),
            mime_type: body["mimeType"].as_str().unwrap_or_default().to_owned(),
            md5: body["md5Checksum"].as_str().map(str::to_owned),
            duration_ms: number(&body["videoMediaMetadata"]["durationMillis"]),
            trashed: body["trashed"].as_bool().unwrap_or(false),
        }))
    }

    async fn download(
        &self,
        cx: &Ctx,
        connection_id: ConnectionId,
        file_id: &str,
    ) -> Result<ByteStream, IntegrationsError> {
        let conn = self.conn_for(cx, connection_id).await?;
        let url = Client::url(
            &self.settings().drive_base_url,
            &["drive", "v3", "files", file_id],
            &[
                ("alt", "media".to_owned()),
                ("supportsAllDrives", "true".to_owned()),
            ],
        );
        self.client()
            .download(
                conn.tokens.as_ref(),
                Via {
                    gate: conn.gate.as_ref(),
                    now: conn.now,
                },
                Surface::Drive,
                &url,
            )
            .await
            .map_err(failure)
    }
}
