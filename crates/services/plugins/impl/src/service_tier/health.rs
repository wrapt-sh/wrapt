//! Health of service plugins (PL8 D8): the `plugins.check_health` job calls each enabled service
//! plugin's `health` path every minute and stores `healthy` or `unhealthy` with the time. An
//! unhealthy plugin keeps its token; the MCP proxy answers a tool error while it is unhealthy.

use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins_api::{DataCollectionView, PluginServiceTier, PluginsError, ServiceHealthView};

use super::panels::{panel_origin, panel_refs};

use super::client::{ApprovedService, ServiceCallError, ServiceRequest};
use crate::error::{db, sqlx_err};
use crate::repo;
use crate::service::{Plugins, gate, is_http_service};
use crate::service_tier::repo as tier_repo;

/// How long one health call may take.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(5);
/// The cap on a health response body (it is read and dropped).
const HEALTH_MAX_BODY: usize = 4096;

/// What one run of `plugins.check_health` found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HealthReport {
    /// Plugins checked.
    pub checked: u32,
    /// Of those, healthy.
    pub healthy: u32,
    /// Of those, unhealthy.
    pub unhealthy: u32,
}

/// A short, content-free reason for an unhealthy check.
fn reason(r: &Result<super::client::ServiceResponse, ServiceCallError>) -> Option<String> {
    match r {
        Ok(resp) if (200..300).contains(&resp.status) => None,
        Ok(resp) => Some(format!("status {}", resp.status)),
        Err(ServiceCallError::Timeout) => Some("timeout".to_owned()),
        Err(ServiceCallError::Refused(why)) => Some(format!("address refused: {why}")),
        Err(ServiceCallError::NotApproved) => Some("not approved".to_owned()),
        Err(ServiceCallError::Unreachable) => Some("unreachable".to_owned()),
    }
}

impl Plugins {
    /// Calls the health path of one approved service and records the result. Returns whether it
    /// is healthy; a plugin without a `health` path is not checked (`None`).
    pub(crate) async fn check_health_of(
        &self,
        cx: &Ctx,
        service: &ApprovedService,
    ) -> Result<Option<bool>, PluginsError> {
        let Some(path) = service
            .manifest
            .service
            .as_ref()
            .and_then(|s| s.health.clone())
        else {
            return Ok(None);
        };
        let request = ServiceRequest::get(path)
            .timeout(HEALTH_TIMEOUT)
            .max_response(HEALTH_MAX_BODY);
        let result = self.call_approved(service, &request).await;
        let why = reason(&result);
        let healthy = why.is_none();
        let mut tx = self.begin(cx).await?;
        tier_repo::record_health(&mut tx, &service.id, healthy, why.as_deref(), cx.now())
            .await
            .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(Some(healthy))
    }

    /// The `plugins.check_health` job: checks every enabled service plugin once.
    ///
    /// # Errors
    /// A database failure reading the plugins; a failing plugin is a result, not an error.
    pub async fn check_health(&self, cx: &Ctx) -> Result<HealthReport, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let services = self.approved_services(&mut tx).await?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let mut report = HealthReport::default();
        for service in &services {
            match self.check_health_of(cx, service).await {
                Ok(Some(true)) => {
                    report.checked += 1;
                    report.healthy += 1;
                }
                Ok(Some(false)) => {
                    report.checked += 1;
                    report.unhealthy += 1;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(plugin = %service.id, error = %e, "health check not recorded");
                }
            }
        }
        Ok(report)
    }

    /// A best-effort health check right after an install, upgrade or enable has committed: it
    /// never fails the operation, an unreachable service shows as `unhealthy`.
    pub(crate) async fn health_after_commit(&self, cx: &Ctx, id: &str) {
        match self.approved_service(cx, id).await {
            Ok(Some(service)) => {
                if let Err(e) = self.check_health_of(cx, &service).await {
                    tracing::warn!(plugin = id, error = %e, "the first health check was not recorded");
                }
                // The tools it serves, approved ones only (PL8 D6).
                if let Err(e) = self.refresh_tools_of(cx, &service).await {
                    tracing::warn!(plugin = id, error = %e, "the first tools list was not stored");
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(plugin = id, error = %e, "the first health check was skipped"),
        }
    }
}

#[async_trait]
impl PluginServiceTier for Plugins {
    async fn panel_origins(&self) -> Result<Vec<String>, PluginsError> {
        let cx = Ctx::system(
            "plugins.panel_origins",
            std::sync::Arc::new(wrapt_core::time::SystemClock),
        );
        let mut tx = self.begin(&cx).await?;
        let rows = repo::all(&mut tx, false).await.map_err(sqlx_err)?;
        let mut origins = std::collections::BTreeSet::new();
        for row in rows
            .iter()
            .filter(|r| is_http_service(r) && r.state == "enabled")
        {
            let manifest = repo::version_manifest(&mut tx, &row.id, &row.installed_version)
                .await
                .map_err(sqlx_err)?
                .and_then(|v| serde_json::from_value::<Manifest>(v).ok());
            if let Some(origin) = manifest.as_ref().and_then(panel_origin) {
                origins.insert(origin);
            }
        }
        tx.rollback().await.map_err(|e| db(&e))?;
        Ok(origins.into_iter().collect())
    }

    async fn service_health(&self, cx: &Ctx, id: &str) -> Result<ServiceHealthView, PluginsError> {
        gate(cx, true)?;
        let mut tx = self.begin(cx).await?;
        let rows = repo::all(&mut tx, false).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?;
        if !is_http_service(row) {
            return Err(PluginsError::InvalidState("not_a_service_plugin"));
        }
        let health = tier_repo::health(&mut tx, id).await.map_err(sqlx_err)?;
        let manifest = repo::version_manifest(&mut tx, id, &row.installed_version)
            .await
            .map_err(sqlx_err)?
            .and_then(|v| serde_json::from_value::<Manifest>(v).ok());
        let tools = tier_repo::tool_names(&mut tx, id).await.map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let endpoint = manifest
            .as_ref()
            .and_then(|m| m.service.as_ref())
            .map(|s| s.endpoint.clone());
        let panels = manifest.as_ref().map(panel_refs).unwrap_or_default();
        let (events_publish, events_consume, data_collections) =
            manifest.as_ref().map_or_else(Default::default, |m| {
                (
                    m.permissions.events_publish.clone(),
                    m.permissions.events_consume.clone(),
                    m.permissions
                        .data_collections
                        .iter()
                        .map(|c| DataCollectionView {
                            name: c.name.clone(),
                            data_class: c.data_class.clone(),
                        })
                        .collect(),
                )
            });
        let (status, checked_at, last_error, consecutive_failures, warnings) = health.map_or_else(
            || ("unknown".to_owned(), None, None, 0, serde_json::json!([])),
            |h| {
                (
                    h.status,
                    h.checked_at,
                    h.last_error,
                    h.consecutive_failures,
                    h.warnings,
                )
            },
        );
        Ok(ServiceHealthView {
            endpoint,
            status,
            checked_at,
            last_error,
            consecutive_failures,
            warnings,
            panels,
            events_publish,
            events_consume,
            data_collections,
            tools,
        })
    }

    async fn refresh_tools(
        &self,
        cx: &Ctx,
        id: &str,
    ) -> Result<wrapt_plugins_api::ServiceToolsView, PluginsError> {
        self.refresh_tools_checked(cx, id).await
    }

    async fn deliveries(
        &self,
        cx: &Ctx,
        id: &str,
        status: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<wrapt_plugins_api::DeliveryPage, PluginsError> {
        self.list_deliveries(cx, id, status, cursor, limit).await
    }

    async fn retry_delivery(
        &self,
        cx: &Ctx,
        id: &str,
        delivery: Uuid,
    ) -> Result<wrapt_plugins_api::DeliveryView, PluginsError> {
        self.requeue_delivery(cx, id, delivery).await
    }

    async fn publish_event(
        &self,
        cx: &Ctx,
        id: &str,
        req: wrapt_plugins_api::PublishEventRequest,
    ) -> Result<wrapt_plugins_api::PublishedEvent, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let published = self.publish_event_in(cx, &mut tx, id, req).await?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(published)
    }
}
