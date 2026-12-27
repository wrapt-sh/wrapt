//! A stand-in for the integrations service: the connections list the recorder status reads.
#![allow(dead_code, clippy::unwrap_used)]

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::{
    CatalogEntry, ConnectRequest, Connection, ConnectionId, IntegrationsError, IntegrationsService,
    ReconnectRequest,
};

#[derive(Default)]
pub struct FakeIntegrations {
    pub connections: Mutex<Vec<Connection>>,
}

/// A connection of `provider` in `status` (`active`, `needs_reauth`, ...), owned by a user when
/// `owner` is given (then a user connection).
pub fn connection(provider: &str, owner: Option<Uuid>, status: &str) -> Connection {
    serde_json::from_value(json!({
        "id": Uuid::now_v7(),
        "provider": provider,
        "provider_name": provider,
        "scope_kind": if owner.is_some() { "user" } else { "org" },
        "owner": owner.map(|id| json!({"id": id, "name": "Fictional Owner"})),
        "external_account_id": "acct-1",
        "display_name": "Fictional account",
        "granted_scopes": [],
        "status": status,
        "status_detail": null,
        "last_error": null,
        "config": {},
        "configured_by_environment": false,
        "streams": [],
        "webhook_path": null,
        "created_at": "2026-10-01T00:00:00Z",
        "updated_at": "2026-10-01T00:00:00Z"
    }))
    .unwrap()
}

#[async_trait]
impl IntegrationsService for FakeIntegrations {
    async fn catalog(&self, _: &Ctx) -> Result<Vec<CatalogEntry>, IntegrationsError> {
        Ok(Vec::new())
    }

    async fn list_connections(&self, _: &Ctx) -> Result<Vec<Connection>, IntegrationsError> {
        Ok(self.connections.lock().unwrap().clone())
    }

    async fn connect(&self, _: &Ctx, _: ConnectRequest) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }

    async fn reconnect(
        &self,
        _: &Ctx,
        _: ConnectionId,
        _: ReconnectRequest,
    ) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }

    async fn disconnect(&self, _: &Ctx, _: ConnectionId) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }
}
