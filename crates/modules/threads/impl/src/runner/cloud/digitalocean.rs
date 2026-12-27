//! DigitalOcean for Threads (OV4d, plan D2, D3): every call goes through the integrations
//! service's [`CloudServers`] trait, never to the provider's API or its connector crate
//! (ADR-0002). The system actor of the reconcile job acts with the connection a row names, and
//! with nothing else.

use std::time::Duration;

use uuid::Uuid;
use wrapt_integrations_api::{
    CallCtx, CloudChoices, CloudConnection, CloudError, CloudServerRef, CloudServers, ConnectionId,
    CreateServer,
};
use wrapt_threads_api::ThreadsError;

/// The provider id the integrations service knows DigitalOcean by.
pub(crate) const PROVIDER: &str = "digitalocean";

/// How long one call to the provider may take before the answer is treated as lost.
const CALL_TIMEOUT: Duration = Duration::from_secs(45);

/// Whether this server has a DigitalOcean app configured.
pub(crate) fn set_up(cloud: &dyn CloudServers) -> bool {
    cloud.providers().iter().any(|p| p.id == PROVIDER)
}

/// The caller's own and the organization's connections.
pub(crate) async fn usable(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
) -> Result<Vec<CloudConnection>, CloudError> {
    within(cloud.usable(cx, PROVIDER)).await
}

pub(crate) async fn may_use(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
) -> Result<(), CloudError> {
    within(cloud.may_use(cx, ConnectionId::from_uuid(conn))).await
}

pub(crate) async fn choices(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
) -> Result<CloudChoices, CloudError> {
    within(cloud.choices(cx, ConnectionId::from_uuid(conn))).await
}

pub(crate) async fn create(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    req: CreateServer,
) -> Result<CloudServerRef, CloudError> {
    within(cloud.create(cx, ConnectionId::from_uuid(conn), req)).await
}

pub(crate) async fn find_by_tag(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    tag: &str,
) -> Result<Option<CloudServerRef>, CloudError> {
    within(cloud.find_by_tag(cx, ConnectionId::from_uuid(conn), tag)).await
}

pub(crate) async fn get(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    provider_ref: &str,
) -> Result<Option<CloudServerRef>, CloudError> {
    within(cloud.get(cx, ConnectionId::from_uuid(conn), provider_ref)).await
}

/// Deletes a server; a server that is already gone counts as deleted.
pub(crate) async fn destroy(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    provider_ref: &str,
) -> Result<(), CloudError> {
    within(cloud.destroy(cx, ConnectionId::from_uuid(conn), provider_ref)).await
}

/// Makes the firewall of a droplet that opens only `port` inbound, or finds the one named `name`
/// (OV4d2); returns its id.
pub(crate) async fn ensure_firewall(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    name: &str,
    provider_ref: &str,
    port: u16,
) -> Result<String, CloudError> {
    within(cloud.ensure_firewall(cx, ConnectionId::from_uuid(conn), name, provider_ref, port)).await
}

/// Deletes the firewalls named `name`; none counts as done (OV4d2).
pub(crate) async fn remove_firewall(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: Uuid,
    name: &str,
) -> Result<(), CloudError> {
    within(cloud.remove_firewall(cx, ConnectionId::from_uuid(conn), name)).await
}

/// Opens inbound TCP `port` in the firewall named `name` (OV4g2 D8); whether a rule was added.
pub(crate) async fn open_port(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: ConnectionId,
    name: &str,
    port: u16,
) -> Result<bool, CloudError> {
    within(cloud.open_firewall_port(cx, conn, name, port)).await
}

/// Takes back the inbound TCP `port` rule that [`open_port`] added.
pub(crate) async fn close_port(
    cloud: &dyn CloudServers,
    cx: &CallCtx,
    conn: ConnectionId,
    name: &str,
    port: u16,
) -> Result<(), CloudError> {
    within(cloud.close_firewall_port(cx, conn, name, port)).await
}

/// A call that does not answer in time is as good as unreachable.
async fn within<T>(
    call: impl std::future::Future<Output = Result<T, CloudError>>,
) -> Result<T, CloudError> {
    tokio::time::timeout(CALL_TIMEOUT, call)
        .await
        .unwrap_or(Err(CloudError::Unreachable))
}

/// What an admin is told for a failed provider call. Texts never name packages or documents.
pub(crate) fn to_threads(error: CloudError) -> ThreadsError {
    match error {
        CloudError::Unconfigured => ThreadsError::CloudUnavailable(
            "Not set up on this server: the server's operator adds a DigitalOcean app.".to_owned(),
        ),
        CloudError::ConnectionMissing => ThreadsError::CloudConnectionMissing,
        CloudError::NotYours => ThreadsError::CloudConnectionNotYours,
        CloudError::NeedsReauth => ThreadsError::CloudReauthNeeded,
        CloudError::Refused { message } => ThreadsError::CloudRefused(message),
        CloudError::RateLimited => ThreadsError::CloudRateLimited,
        CloudError::Unreachable => ThreadsError::CloudUnreachable,
    }
}

/// Whether a failed call leaves the outcome open (the provider may still have acted): the row
/// stays and the reconcile job settles it.
pub(crate) fn is_open(error: &CloudError) -> bool {
    matches!(error, CloudError::Unreachable | CloudError::RateLimited)
}
