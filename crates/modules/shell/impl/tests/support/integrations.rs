//! A stand-in for the integrations service: the shell tests do not read connections.
#![allow(dead_code)]

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_integrations_api::{
    CatalogEntry, ConnectRequest, Connection, ConnectionId, IntegrationsError, IntegrationsService,
    ReconnectRequest,
};

/// Knows no providers and no connections.
#[derive(Debug, Default)]
pub struct NoIntegrations;

#[async_trait]
impl IntegrationsService for NoIntegrations {
    async fn catalog(&self, _: &Ctx) -> Result<Vec<CatalogEntry>, IntegrationsError> {
        Ok(Vec::new())
    }

    async fn list_connections(&self, _: &Ctx) -> Result<Vec<Connection>, IntegrationsError> {
        Ok(Vec::new())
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
