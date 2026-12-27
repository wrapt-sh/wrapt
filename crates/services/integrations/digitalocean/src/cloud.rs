//! [`CloudServers`] for DigitalOcean (plan D2): who may use a connection, and the droplet calls.
//!
//! Every method first resolves the connection through the core's [`Host`] and checks that it is
//! active and that the caller may use it, so the check runs for every caller, before any call
//! reaches DigitalOcean.

use std::sync::Arc;

use async_trait::async_trait;
use http::Method;
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::SystemClock;
use wrapt_integrations_api::domain::{
    CallCtx, CloudChoices, CloudConnection, CloudError, CloudProviderInfo, CloudRegion,
    CloudServerRef, CloudServerStatus, CloudServers, CloudSize, CreateServer,
};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{ConnCtx, ConnSelector, ConnectorError};

use crate::client::{Client, Reply, Via};
use crate::connector::{DigitalOceanConnector, PROVIDER};
use crate::model::{
    Droplet, DropletReply, DropletsReply, Firewall, FirewallReply, FirewallsReply, RegionsReply,
    SizesReply,
};

/// The smallest size that can run a runner.
const MIN_VCPUS: u32 = 2;
/// The smallest memory, in megabytes (4 GB).
const MIN_MEMORY_MB: u32 = 4096;
/// Items asked for in one page.
const PER_PAGE: &str = "200";

/// A bound on the pages followed in one listing.
const MAX_PAGES: u32 = 50;

/// How a connector failure reads to the caller.
fn cloud_error(error: ConnectorError) -> CloudError {
    match error {
        ConnectorError::Unauthorized
        | ConnectorError::InvalidGrant(_)
        | ConnectorError::Revoked(_) => CloudError::NeedsReauth,
        ConnectorError::RateLimited { .. } => CloudError::RateLimited,
        ConnectorError::Transient(_) | ConnectorError::Unavailable { .. } => {
            CloudError::Unreachable
        }
        ConnectorError::NotFound => CloudError::Refused {
            message: "the cloud provider has no such item".to_owned(),
        },
        ConnectorError::Permanent { code, message } => CloudError::Refused {
            message: if message.is_empty() {
                format!("the cloud provider answered {code}")
            } else {
                message
            },
        },
        _ => CloudError::Unreachable,
    }
}

fn status_of(droplet: &Droplet) -> CloudServerStatus {
    match droplet.status.as_str() {
        "active" => CloudServerStatus::Active,
        "off" => CloudServerStatus::Off,
        "archive" => CloudServerStatus::Gone,
        _ => CloudServerStatus::Creating,
    }
}

fn server_ref(droplet: &Droplet) -> CloudServerRef {
    CloudServerRef {
        provider_ref: droplet.id.to_string(),
        status: status_of(droplet),
        public_ipv4: droplet
            .networks
            .v4
            .iter()
            .find(|n| n.kind == "public" && !n.ip_address.is_empty())
            .map(|n| n.ip_address.clone()),
    }
}

impl DigitalOceanConnector {
    /// This connector as the [`CloudServers`] domain trait.
    #[must_use]
    pub fn cloud_servers(self: &Arc<Self>) -> Arc<dyn CloudServers> {
        self.clone()
    }

    fn system_cx() -> Ctx {
        Ctx::system("digitalocean", Arc::new(SystemClock))
    }

    /// The connection `conn`, when `cx` may use it and it is active.
    async fn authorize(&self, cx: &CallCtx, conn: ConnectionId) -> Result<ConnCtx, CloudError> {
        // The system actor uses exactly the connection it was given: no lookup is needed to
        // refuse any other.
        if let CallCtx::System { connection } = cx
            && *connection != conn
        {
            return Err(CloudError::NotYours);
        }
        let host = self.host().ok_or(CloudError::Unconfigured)?;
        let found = host
            .conn_ctx(&Self::system_cx(), PROVIDER, ConnSelector::Id(conn))
            .await
            .map_err(|_| CloudError::Unreachable)?
            .ok_or(CloudError::ConnectionMissing)?;
        if let CallCtx::Person(user) = cx
            && found.connection.scope_kind == ScopeKind::User
            && found.connection.owner_user_id != Some(user.as_uuid())
        {
            return Err(CloudError::NotYours);
        }
        match found.connection.status {
            Status::Active => Ok(found),
            Status::NeedsReauth => Err(CloudError::NeedsReauth),
            _ => Err(CloudError::ConnectionMissing),
        }
    }

    /// Every firewall of the account, following the pages.
    async fn firewalls(&self, conn: &ConnCtx) -> Result<Vec<Firewall>, CloudError> {
        let mut found = Vec::new();
        for page in 1..=MAX_PAGES {
            let query = [
                ("per_page", PER_PAGE.to_owned()),
                ("page", page.to_string()),
            ];
            let reply: FirewallsReply = self
                .call(conn, Method::GET, &["firewalls"], &query, None)
                .await
                .and_then(|r| r.json())
                .map_err(cloud_error)?;
            let more = reply.links.pages.next.is_some() && !reply.firewalls.is_empty();
            found.extend(reply.firewalls);
            if !more {
                break;
            }
        }
        Ok(found)
    }

    async fn call(
        &self,
        conn: &ConnCtx,
        method: Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&serde_json::Value>,
    ) -> Result<Reply, ConnectorError> {
        let url = Client::url(&self.settings().api_base_url, segments, query);
        self.client()
            .with_tokens(
                conn.tokens.as_ref(),
                Via {
                    gate: conn.gate.as_ref(),
                    now: conn.now,
                },
                method,
                &url,
                body,
            )
            .await
    }
}

#[async_trait]
impl CloudServers for DigitalOceanConnector {
    fn providers(&self) -> Vec<CloudProviderInfo> {
        vec![CloudProviderInfo {
            id: PROVIDER.to_owned(),
            name: "DigitalOcean".to_owned(),
            scopes: vec![ScopeKind::Org, ScopeKind::User],
        }]
    }

    async fn usable(
        &self,
        cx: &CallCtx,
        provider: &str,
    ) -> Result<Vec<CloudConnection>, CloudError> {
        if provider != PROVIDER {
            return Err(CloudError::Unconfigured);
        }
        let CallCtx::Person(user) = cx else {
            // The system actor picks nothing; it uses the connection a server row names.
            return Ok(Vec::new());
        };
        let host = self.host().ok_or(CloudError::Unconfigured)?;
        let all = host
            .active_connections(&Self::system_cx(), PROVIDER)
            .await
            .map_err(|_| CloudError::Unreachable)?;
        Ok(all
            .into_iter()
            .filter(|c| {
                c.scope_kind == ScopeKind::Org
                    || (c.scope_kind == ScopeKind::User && c.owner_user_id == Some(user.as_uuid()))
            })
            .map(|c| CloudConnection {
                id: c.id,
                scope: c.scope_kind,
                label: c
                    .metadata
                    .get("label")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("DigitalOcean account")
                    .to_owned(),
                state: c.status,
                owner: c.owner_user_id.map(UserId::from_uuid),
            })
            .collect())
    }

    async fn may_use(&self, cx: &CallCtx, conn: ConnectionId) -> Result<(), CloudError> {
        self.authorize(cx, conn).await.map(|_| ())
    }

    async fn choices(&self, cx: &CallCtx, conn: ConnectionId) -> Result<CloudChoices, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        let query = [("per_page", PER_PAGE.to_owned())];
        let regions: RegionsReply = self
            .call(&conn, Method::GET, &["regions"], &query, None)
            .await
            .and_then(|r| r.json())
            .map_err(cloud_error)?;
        let sizes: SizesReply = self
            .call(&conn, Method::GET, &["sizes"], &query, None)
            .await
            .and_then(|r| r.json())
            .map_err(cloud_error)?;
        let regions: Vec<CloudRegion> = regions
            .regions
            .into_iter()
            .filter(|r| r.available)
            .map(|r| CloudRegion {
                name: if r.name.is_empty() {
                    r.slug.clone()
                } else {
                    r.name
                },
                slug: r.slug,
            })
            .collect();
        let mut sizes: Vec<CloudSize> = sizes
            .sizes
            .into_iter()
            .filter(|s| s.available && s.vcpus >= MIN_VCPUS && s.memory >= MIN_MEMORY_MB)
            .map(|s| CloudSize {
                regions: s
                    .regions
                    .into_iter()
                    .filter(|slug| regions.iter().any(|r| &r.slug == slug))
                    .collect(),
                slug: s.slug,
                vcpus: s.vcpus,
                memory_mb: s.memory,
                disk_gb: s.disk,
                price_hourly: s.price_hourly,
                price_monthly: s.price_monthly,
            })
            .filter(|s| !s.regions.is_empty())
            .collect();
        sizes.sort_by(|a, b| {
            a.price_monthly
                .total_cmp(&b.price_monthly)
                .then_with(|| a.slug.cmp(&b.slug))
        });
        Ok(CloudChoices { regions, sizes })
    }

    async fn create(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        req: CreateServer,
    ) -> Result<CloudServerRef, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        let body = json!({
            "name": req.name,
            "region": req.region,
            "size": req.size,
            "image": req.image,
            "user_data": req.user_data,
            "tags": req.tags,
        });
        let reply: DropletReply = self
            .call(&conn, Method::POST, &["droplets"], &[], Some(&body))
            .await
            .and_then(|r| r.json())
            .map_err(cloud_error)?;
        Ok(server_ref(&reply.droplet))
    }

    async fn find_by_tag(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        tag: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        let query = [
            ("tag_name", tag.to_owned()),
            ("per_page", PER_PAGE.to_owned()),
        ];
        let reply: DropletsReply = self
            .call(&conn, Method::GET, &["droplets"], &query, None)
            .await
            .and_then(|r| r.json())
            .map_err(cloud_error)?;
        Ok(reply.droplets.first().map(server_ref))
    }

    async fn get(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        match self
            .call(&conn, Method::GET, &["droplets", provider_ref], &[], None)
            .await
        {
            Ok(reply) => {
                let found = reply.json::<DropletReply>().map_err(cloud_error)?.droplet;
                Ok(Some(server_ref(&found)).filter(|r| r.status != CloudServerStatus::Gone))
            }
            Err(ConnectorError::NotFound) => Ok(None),
            Err(error) => Err(cloud_error(error)),
        }
    }

    async fn destroy(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<(), CloudError> {
        let conn = self.authorize(cx, conn).await?;
        match self
            .call(
                &conn,
                Method::DELETE,
                &["droplets", provider_ref],
                &[],
                None,
            )
            .await
        {
            // Already gone: the goal is reached.
            Ok(_) | Err(ConnectorError::NotFound) => Ok(()),
            Err(error) => Err(cloud_error(error)),
        }
    }

    async fn ensure_firewall(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        provider_ref: &str,
        port: u16,
    ) -> Result<String, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        let droplet_id: u64 = provider_ref.parse().map_err(|_| CloudError::Refused {
            message: "the server's id at the cloud provider is not a number".to_owned(),
        })?;
        if let Some(found) = self
            .firewalls(&conn)
            .await?
            .into_iter()
            .find(|f| f.name == name)
        {
            return Ok(found.id);
        }
        let everywhere = json!(["0.0.0.0/0", "::/0"]);
        let body = json!({
            "name": name,
            "droplet_ids": [droplet_id],
            "inbound_rules": [
                {"protocol": "tcp", "ports": port.to_string(), "sources": {"addresses": everywhere}},
            ],
            "outbound_rules": [
                {"protocol": "tcp", "ports": "all", "destinations": {"addresses": everywhere}},
                {"protocol": "udp", "ports": "all", "destinations": {"addresses": everywhere}},
                {"protocol": "icmp", "destinations": {"addresses": everywhere}},
            ],
        });
        let reply: FirewallReply = self
            .call(&conn, Method::POST, &["firewalls"], &[], Some(&body))
            .await
            .and_then(|r| r.json())
            .map_err(cloud_error)?;
        Ok(reply.firewall.id)
    }

    async fn remove_firewall(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
    ) -> Result<(), CloudError> {
        let conn = self.authorize(cx, conn).await?;
        for firewall in self
            .firewalls(&conn)
            .await?
            .into_iter()
            .filter(|f| f.name == name)
        {
            match self
                .call(
                    &conn,
                    Method::DELETE,
                    &["firewalls", &firewall.id],
                    &[],
                    None,
                )
                .await
            {
                Ok(_) | Err(ConnectorError::NotFound) => {}
                Err(error) => return Err(cloud_error(error)),
            }
        }
        Ok(())
    }

    async fn open_firewall_port(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        port: u16,
    ) -> Result<bool, CloudError> {
        let conn = self.authorize(cx, conn).await?;
        let Some(firewall) = self
            .firewalls(&conn)
            .await?
            .into_iter()
            .find(|f| f.name == name)
        else {
            return Err(CloudError::Refused {
                message: "the server's firewall does not exist".to_owned(),
            });
        };
        if firewall.has_tcp_port(port) {
            return Ok(false);
        }
        self.call(
            &conn,
            Method::POST,
            &["firewalls", &firewall.id, "rules"],
            &[],
            Some(&port_rule(port)),
        )
        .await
        .map_err(cloud_error)?;
        Ok(true)
    }

    async fn close_firewall_port(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        port: u16,
    ) -> Result<(), CloudError> {
        let conn = self.authorize(cx, conn).await?;
        for firewall in self
            .firewalls(&conn)
            .await?
            .into_iter()
            .filter(|f| f.name == name && f.has_tcp_port(port))
        {
            match self
                .call(
                    &conn,
                    Method::DELETE,
                    &["firewalls", &firewall.id, "rules"],
                    &[],
                    Some(&port_rule(port)),
                )
                .await
            {
                Ok(_) | Err(ConnectorError::NotFound) => {}
                Err(error) => return Err(cloud_error(error)),
            }
        }
        Ok(())
    }
}

/// The body that adds or removes the one inbound rule for TCP `port` from anywhere.
fn port_rule(port: u16) -> serde_json::Value {
    json!({
        "inbound_rules": [
            {"protocol": "tcp", "ports": port.to_string(),
             "sources": {"addresses": ["0.0.0.0/0", "::/0"]}},
        ],
    })
}
