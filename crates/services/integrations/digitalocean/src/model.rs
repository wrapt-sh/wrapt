//! The slices of DigitalOcean's JSON the connector reads.

use serde::Deserialize;

/// `GET /v2/account`.
#[derive(Debug, Deserialize)]
pub struct AccountReply {
    pub account: Account,
}

#[derive(Debug, Deserialize)]
pub struct Account {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub team: Option<Team>,
}

#[derive(Debug, Deserialize)]
pub struct Team {
    #[serde(default)]
    pub uuid: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// The token endpoint's answer.
#[derive(Deserialize)]
pub struct TokenReply {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegionsReply {
    #[serde(default)]
    pub regions: Vec<Region>,
}

#[derive(Debug, Deserialize)]
pub struct Region {
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub available: bool,
}

#[derive(Debug, Deserialize)]
pub struct SizesReply {
    #[serde(default)]
    pub sizes: Vec<Size>,
}

#[derive(Debug, Deserialize)]
pub struct Size {
    pub slug: String,
    #[serde(default)]
    pub memory: u32,
    #[serde(default)]
    pub vcpus: u32,
    #[serde(default)]
    pub disk: u32,
    #[serde(default)]
    pub price_monthly: f64,
    #[serde(default)]
    pub price_hourly: f64,
    #[serde(default)]
    pub regions: Vec<String>,
    #[serde(default)]
    pub available: bool,
}

#[derive(Debug, Deserialize)]
pub struct DropletReply {
    pub droplet: Droplet,
}

#[derive(Debug, Deserialize)]
pub struct DropletsReply {
    #[serde(default)]
    pub droplets: Vec<Droplet>,
}

#[derive(Debug, Deserialize)]
pub struct Droplet {
    pub id: u64,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub networks: Networks,
}

#[derive(Debug, Default, Deserialize)]
pub struct Networks {
    #[serde(default)]
    pub v4: Vec<V4>,
}

#[derive(Debug, Deserialize)]
pub struct V4 {
    #[serde(default)]
    pub ip_address: String,
    #[serde(default, rename = "type")]
    pub kind: String,
}

/// `GET /v2/firewalls`.
#[derive(Debug, Deserialize)]
pub struct FirewallsReply {
    #[serde(default)]
    pub firewalls: Vec<Firewall>,
    #[serde(default)]
    pub links: Links,
}

/// `POST /v2/firewalls`.
#[derive(Debug, Deserialize)]
pub struct FirewallReply {
    pub firewall: Firewall,
}

#[derive(Debug, Deserialize)]
pub struct Firewall {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub inbound_rules: Vec<FirewallRule>,
}

impl Firewall {
    /// Whether an inbound TCP rule names exactly `port`.
    pub fn has_tcp_port(&self, port: u16) -> bool {
        let want = port.to_string();
        self.inbound_rules
            .iter()
            .any(|r| r.protocol == "tcp" && r.ports == want)
    }
}

/// One inbound rule of a firewall: only what the connector reads.
#[derive(Debug, Default, Deserialize)]
pub struct FirewallRule {
    #[serde(default)]
    pub protocol: String,
    #[serde(default)]
    pub ports: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct Links {
    #[serde(default)]
    pub pages: Pages,
}

#[derive(Debug, Default, Deserialize)]
pub struct Pages {
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ErrorBody {
    #[serde(default)]
    pub message: Option<String>,
}
