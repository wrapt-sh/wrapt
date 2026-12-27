use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaneRole {
    Mirror,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlaneContainer {
    pub name: String,
    pub role: PlaneRole,
    pub aliases: Vec<String>,
}

/// Host a thread uses to reach the Mac-side core on the default Lima network.
pub const DEFAULT_GUEST_CORE_HOST: &str = "host.lima.internal";

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalConfig {
    pub image_repository: String,
    pub domain: String,
    pub core_url: String,
    pub zone: String,
    pub max_running: u32,
    pub thread_cpu_cap: Option<u32>,
    pub thread_memory_cap_mib: u64,
    pub ready_timeout_secs: u32,
    pub stop_timeout_secs: u32,
    pub plane: Vec<PlaneContainer>,
    pub mirror_port: u16,
    pub ssh_user_ca: Option<String>,
    pub threadd_tunnel_addr: Option<String>,
    pub threadd_tunnel_server_name: Option<String>,
    /// Create thread containers unprivileged under the `sysbox-runc` runtime (a Sysbox
    /// profile); off means a privileged container in a dedicated VM.
    pub sysbox: bool,
}

impl Default for LocalConfig {
    fn default() -> Self {
        Self {
            image_repository: "wrapt-thread".into(),
            domain: "sb.wrapt.example".into(),
            core_url: format!("http://{DEFAULT_GUEST_CORE_HOST}:8081"),
            zone: "local".into(),
            max_running: 3,
            thread_cpu_cap: None,
            thread_memory_cap_mib: 6144,
            ready_timeout_secs: 120,
            stop_timeout_secs: 30,
            plane: vec![PlaneContainer {
                name: "workplace-mirror".into(),
                role: PlaneRole::Mirror,
                aliases: vec!["mirror".into()],
            }],
            mirror_port: 5000,
            ssh_user_ca: None,
            threadd_tunnel_addr: None,
            threadd_tunnel_server_name: None,
            sysbox: false,
        }
    }
}
