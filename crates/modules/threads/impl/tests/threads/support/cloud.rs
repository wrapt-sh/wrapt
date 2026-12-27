//! An in-memory `CloudServers` for the OV4d tests: a provider with a few regions and sizes,
//! switches for each failure, a create whose answer is lost, and a record of every call.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_core::id::UserId;
use wrapt_integrations_api::{
    CallCtx, CloudChoices, CloudConnection, CloudError, CloudProviderInfo, CloudRegion,
    CloudServerRef, CloudServerStatus, CloudServers, CloudSize, ConnectionId, CreateServer,
    ScopeKind, Status,
};

/// One call the module made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub op: &'static str,
    pub ctx: CallCtx,
    pub connection: Option<ConnectionId>,
    /// The tag looked up, or the provider reference read or destroyed.
    pub target: Option<String>,
}

/// One `ensure_firewall` call: what the module asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallCall {
    pub name: String,
    pub provider_ref: String,
    pub port: u16,
}

/// A server at the fake provider.
#[derive(Debug, Clone)]
pub struct Droplet {
    pub provider_ref: String,
    pub name: String,
    pub tags: Vec<String>,
    pub user_data: String,
    pub status: CloudServerStatus,
    pub public_ipv4: Option<String>,
    pub connection: ConnectionId,
    pub region: String,
    pub size: String,
}

#[derive(Default)]
struct State {
    connections: Vec<CloudConnection>,
    /// What `create` fails with.
    create_error: Option<CloudError>,
    /// `create` succeeds at the provider but the call answers `Unreachable`.
    lose_answer: bool,
    /// What `find_by_tag` fails with.
    find_error: Option<CloudError>,
    /// What `get` fails with.
    get_error: Option<CloudError>,
    /// What `may_use` fails with, whatever the connection.
    may_use_error: Option<CloudError>,
    /// What `destroy` fails with (the server stays).
    destroy_error: Option<CloudError>,
    servers: BTreeMap<String, Droplet>,
    /// Firewalls by name: the id the provider gave.
    firewalls: BTreeMap<String, String>,
    /// What `ensure_firewall` fails with, and how many more times.
    firewall_error: Option<(CloudError, u32)>,
    /// What `remove_firewall` fails with, and how many more times.
    firewall_remove_error: Option<(CloudError, u32)>,
    /// The address new droplets get (default `203.0.113.10`).
    new_ip: Option<String>,
    /// The arguments of every `ensure_firewall`.
    firewall_calls: Vec<FirewallCall>,
    /// The ports `open_firewall_port` opened, by firewall name.
    open_ports: BTreeMap<String, Vec<u16>>,
    /// Every `open_firewall_port` and `close_firewall_port` call, in order: `(op, name, port)`.
    port_calls: Vec<(&'static str, String, u16)>,
    calls: Vec<Call>,
    next: u64,
    /// New servers start `active` (default) or `new`.
    start_active: bool,
}

pub struct FakeCloud {
    state: Mutex<State>,
}

pub fn org_connection(label: &str) -> CloudConnection {
    CloudConnection {
        id: ConnectionId::from_uuid(uuid::Uuid::now_v7()),
        scope: ScopeKind::Org,
        label: label.to_owned(),
        state: Status::Active,
        owner: None,
    }
}

pub fn user_connection(label: &str, owner: UserId) -> CloudConnection {
    CloudConnection {
        id: ConnectionId::from_uuid(uuid::Uuid::now_v7()),
        scope: ScopeKind::User,
        label: label.to_owned(),
        state: Status::Active,
        owner: Some(owner),
    }
}

impl FakeCloud {
    /// A provider with one organization connection, `Example Team`.
    pub fn new() -> Arc<Self> {
        let me = Arc::new(Self {
            state: Mutex::new(State {
                start_active: true,
                ..State::default()
            }),
        });
        me.add(org_connection("Example Team (ops@wrapt.example)"));
        me
    }

    /// A provider nobody has connected an account to.
    pub fn without_connections() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                start_active: true,
                ..State::default()
            }),
        })
    }

    pub fn add(&self, connection: CloudConnection) -> ConnectionId {
        let id = connection.id;
        self.state.lock().unwrap().connections.push(connection);
        id
    }

    /// The first connection (the organization's).
    pub fn org(&self) -> ConnectionId {
        self.state
            .lock()
            .unwrap()
            .connections
            .iter()
            .find(|c| c.scope == ScopeKind::Org)
            .unwrap()
            .id
    }

    pub fn fail_create(&self, error: Option<CloudError>) {
        self.state.lock().unwrap().create_error = error;
    }
    pub fn lose_the_answer(&self, lose: bool) {
        self.state.lock().unwrap().lose_answer = lose;
    }
    pub fn fail_find(&self, error: Option<CloudError>) {
        self.state.lock().unwrap().find_error = error;
    }
    pub fn fail_get(&self, error: Option<CloudError>) {
        self.state.lock().unwrap().get_error = error;
    }
    pub fn fail_may_use(&self, error: Option<CloudError>) {
        self.state.lock().unwrap().may_use_error = error;
    }
    pub fn fail_destroy(&self, error: Option<CloudError>) {
        self.state.lock().unwrap().destroy_error = error;
    }
    /// `ensure_firewall` fails with `error` for the next `times` calls.
    pub fn fail_firewall(&self, error: CloudError, times: u32) {
        self.state.lock().unwrap().firewall_error = Some((error, times));
    }
    /// `remove_firewall` fails with `error` for the next `times` calls.
    pub fn fail_firewall_removal(&self, error: CloudError, times: u32) {
        self.state.lock().unwrap().firewall_remove_error = Some((error, times));
    }
    /// The public address new droplets get once active.
    pub fn new_droplets_get(&self, ip: &str) {
        self.state.lock().unwrap().new_ip = Some(ip.to_owned());
    }
    /// The names of the firewalls that exist.
    pub fn firewalls(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .firewalls
            .keys()
            .cloned()
            .collect()
    }
    /// The extra TCP ports opened in the firewall `name` (OV4g2).
    pub fn open_ports(&self, name: &str) -> Vec<u16> {
        self.state
            .lock()
            .unwrap()
            .open_ports
            .get(name)
            .cloned()
            .unwrap_or_default()
    }
    /// Every `open_firewall_port` and `close_firewall_port` call: `(op, firewall name, port)`.
    pub fn port_calls(&self) -> Vec<(&'static str, String, u16)> {
        self.state.lock().unwrap().port_calls.clone()
    }
    /// Every `ensure_firewall` call, with its arguments.
    pub fn firewall_calls(&self) -> Vec<FirewallCall> {
        self.state.lock().unwrap().firewall_calls.clone()
    }
    /// New servers start as `new` (still being created) until `activate`.
    pub fn start_creating(&self) {
        self.state.lock().unwrap().start_active = false;
    }
    pub fn activate(&self, provider_ref: &str, ip: &str) {
        let mut s = self.state.lock().unwrap();
        let d = s.servers.get_mut(provider_ref).unwrap();
        d.status = CloudServerStatus::Active;
        d.public_ipv4 = Some(ip.to_owned());
    }
    /// Someone deletes the server at the provider.
    pub fn delete_outside(&self, provider_ref: &str) {
        self.state.lock().unwrap().servers.remove(provider_ref);
    }

    pub fn servers(&self) -> Vec<Droplet> {
        self.state
            .lock()
            .unwrap()
            .servers
            .values()
            .cloned()
            .collect()
    }
    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }
    pub fn calls_of(&self, op: &str) -> Vec<Call> {
        self.calls().into_iter().filter(|c| c.op == op).collect()
    }
    /// The user data of the one server created.
    pub fn user_data(&self) -> String {
        let servers = self.servers();
        assert_eq!(servers.len(), 1, "{servers:?}");
        servers[0].user_data.clone()
    }

    fn allowed(s: &State, cx: &CallCtx, conn: ConnectionId) -> Result<(), CloudError> {
        if let Some(error) = &s.may_use_error {
            return Err(error.clone());
        }
        let Some(c) = s.connections.iter().find(|c| c.id == conn) else {
            return Err(CloudError::ConnectionMissing);
        };
        match cx {
            CallCtx::System { connection } if *connection != conn => Err(CloudError::NotYours),
            CallCtx::System { .. } => Ok(()),
            CallCtx::Person(user) => match (c.scope, c.owner) {
                (ScopeKind::Org, _) => Ok(()),
                (ScopeKind::User, Some(owner)) if owner == *user => Ok(()),
                _ => Err(CloudError::NotYours),
            },
        }
    }

    fn record(
        s: &mut State,
        op: &'static str,
        cx: &CallCtx,
        conn: Option<ConnectionId>,
        target: Option<&str>,
    ) {
        s.calls.push(Call {
            op,
            ctx: *cx,
            connection: conn,
            target: target.map(str::to_owned),
        });
    }
}

fn as_ref(d: &Droplet) -> CloudServerRef {
    CloudServerRef {
        provider_ref: d.provider_ref.clone(),
        status: d.status,
        public_ipv4: d.public_ipv4.clone(),
    }
}

#[async_trait]
impl CloudServers for FakeCloud {
    fn providers(&self) -> Vec<CloudProviderInfo> {
        vec![CloudProviderInfo {
            id: "digitalocean".to_owned(),
            name: "DigitalOcean".to_owned(),
            scopes: vec![ScopeKind::Org, ScopeKind::User],
        }]
    }

    async fn usable(
        &self,
        cx: &CallCtx,
        provider: &str,
    ) -> Result<Vec<CloudConnection>, CloudError> {
        if provider != "digitalocean" {
            return Err(CloudError::Unconfigured);
        }
        let s = self.state.lock().unwrap();
        Ok(match cx {
            CallCtx::System { .. } => Vec::new(),
            CallCtx::Person(user) => s
                .connections
                .iter()
                .filter(|c| c.scope == ScopeKind::Org || c.owner == Some(*user))
                .cloned()
                .collect(),
        })
    }

    async fn may_use(&self, cx: &CallCtx, conn: ConnectionId) -> Result<(), CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "may_use", cx, Some(conn), None);
        Self::allowed(&s, cx, conn)
    }

    async fn choices(&self, cx: &CallCtx, conn: ConnectionId) -> Result<CloudChoices, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "choices", cx, Some(conn), None);
        Self::allowed(&s, cx, conn)?;
        Ok(CloudChoices {
            regions: vec![
                CloudRegion {
                    slug: "fra1".to_owned(),
                    name: "Frankfurt 1".to_owned(),
                },
                CloudRegion {
                    slug: "nyc3".to_owned(),
                    name: "New York 3".to_owned(),
                },
            ],
            sizes: vec![
                CloudSize {
                    slug: "s-2vcpu-4gb".to_owned(),
                    vcpus: 2,
                    memory_mb: 4096,
                    disk_gb: 80,
                    price_hourly: 0.03571,
                    price_monthly: 24.0,
                    regions: vec!["fra1".to_owned(), "nyc3".to_owned()],
                },
                CloudSize {
                    slug: "s-4vcpu-8gb".to_owned(),
                    vcpus: 4,
                    memory_mb: 8192,
                    disk_gb: 160,
                    price_hourly: 0.07143,
                    price_monthly: 48.0,
                    regions: vec!["nyc3".to_owned()],
                },
            ],
        })
    }

    async fn create(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        req: CreateServer,
    ) -> Result<CloudServerRef, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "create", cx, Some(conn), Some(&req.name));
        Self::allowed(&s, cx, conn)?;
        if let Some(error) = s.create_error.clone() {
            return Err(error);
        }
        s.next += 1;
        let provider_ref = format!("{}", 1_000 + s.next);
        let active = s.start_active;
        let droplet = Droplet {
            provider_ref: provider_ref.clone(),
            name: req.name.clone(),
            tags: req.tags.clone(),
            user_data: req.user_data.clone(),
            status: if active {
                CloudServerStatus::Active
            } else {
                CloudServerStatus::Creating
            },
            public_ipv4: active.then(|| {
                s.new_ip
                    .clone()
                    .unwrap_or_else(|| "203.0.113.10".to_owned())
            }),
            connection: conn,
            region: req.region.clone(),
            size: req.size.clone(),
        };
        let out = as_ref(&droplet);
        s.servers.insert(provider_ref, droplet);
        if s.lose_answer {
            return Err(CloudError::Unreachable);
        }
        Ok(out)
    }

    async fn find_by_tag(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        tag: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "find_by_tag", cx, Some(conn), Some(tag));
        Self::allowed(&s, cx, conn)?;
        if let Some(error) = s.find_error.clone() {
            return Err(error);
        }
        Ok(s.servers
            .values()
            .find(|d| d.connection == conn && d.tags.iter().any(|t| t == tag))
            .map(as_ref))
    }

    async fn get(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<Option<CloudServerRef>, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "get", cx, Some(conn), Some(provider_ref));
        Self::allowed(&s, cx, conn)?;
        if let Some(error) = s.get_error.clone() {
            return Err(error);
        }
        Ok(s.servers.get(provider_ref).map(as_ref))
    }

    async fn destroy(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        provider_ref: &str,
    ) -> Result<(), CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "destroy", cx, Some(conn), Some(provider_ref));
        Self::allowed(&s, cx, conn)?;
        if let Some(error) = s.destroy_error.clone() {
            return Err(error);
        }
        s.servers.remove(provider_ref);
        Ok(())
    }

    async fn ensure_firewall(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        provider_ref: &str,
        port: u16,
    ) -> Result<String, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "ensure_firewall", cx, Some(conn), Some(name));
        s.firewall_calls.push(FirewallCall {
            name: name.to_owned(),
            provider_ref: provider_ref.to_owned(),
            port,
        });
        Self::allowed(&s, cx, conn)?;
        if let Some((error, times)) = s.firewall_error.clone()
            && times > 0
        {
            s.firewall_error = Some((error.clone(), times - 1));
            return Err(error);
        }
        let next = s.firewalls.len() + 1;
        Ok(s.firewalls
            .entry(name.to_owned())
            .or_insert_with(|| format!("fw-{next}"))
            .clone())
    }

    async fn remove_firewall(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
    ) -> Result<(), CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "remove_firewall", cx, Some(conn), Some(name));
        Self::allowed(&s, cx, conn)?;
        if let Some((error, times)) = s.firewall_remove_error.clone()
            && times > 0
        {
            s.firewall_remove_error = Some((error.clone(), times - 1));
            return Err(error);
        }
        s.firewalls.remove(name);
        Ok(())
    }

    async fn open_firewall_port(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        port: u16,
    ) -> Result<bool, CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "open_firewall_port", cx, Some(conn), Some(name));
        s.port_calls.push(("open", name.to_owned(), port));
        Self::allowed(&s, cx, conn)?;
        if !s.firewalls.contains_key(name) {
            return Err(CloudError::Refused {
                message: "no such firewall".to_owned(),
            });
        }
        let ports = s.open_ports.entry(name.to_owned()).or_default();
        if ports.contains(&port) {
            return Ok(false);
        }
        ports.push(port);
        Ok(true)
    }

    async fn close_firewall_port(
        &self,
        cx: &CallCtx,
        conn: ConnectionId,
        name: &str,
        port: u16,
    ) -> Result<(), CloudError> {
        let mut s = self.state.lock().unwrap();
        Self::record(&mut s, "close_firewall_port", cx, Some(conn), Some(name));
        s.port_calls.push(("close", name.to_owned(), port));
        Self::allowed(&s, cx, conn)?;
        if let Some(ports) = s.open_ports.get_mut(name) {
            ports.retain(|p| *p != port);
        }
        Ok(())
    }
}
