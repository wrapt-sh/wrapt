use crate::provider::{ImageChannel, SandboxError, Zone};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VolumeMode {
    Filesystem,
    Block,
}

impl VolumeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Filesystem => "Filesystem",
            Self::Block => "Block",
        }
    }
}

/// How a thread pod is isolated. Configuration, not code (ADR-0050 amendment): Sysbox
/// first, Kata behind the same fields. Pod overhead belongs to the RuntimeClass, which
/// the API server copies into every pod that names it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuntimeProfile {
    pub runtime_class_name: String,
    pub privileged: bool,
    /// `false` gives the pod a user namespace. Sysbox on containerd 2.x requires it.
    pub host_users: bool,
    pub volume_mode: VolumeMode,
    /// Where a block-mode workspace appears in the container. The image mounts it on /data.
    pub block_device_path: String,
}

impl RuntimeProfile {
    pub fn sysbox() -> Self {
        Self {
            runtime_class_name: "sysbox-runc".into(),
            privileged: false,
            host_users: false,
            volume_mode: VolumeMode::Filesystem,
            block_device_path: "/dev/wrapt-data".into(),
        }
    }

    pub fn kata() -> Self {
        Self {
            runtime_class_name: "kata".into(),
            privileged: true,
            host_users: true,
            volume_mode: VolumeMode::Block,
            block_device_path: "/dev/wrapt-data".into(),
        }
    }
}

impl Default for RuntimeProfile {
    fn default() -> Self {
        Self::sysbox()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TolerationConfig {
    pub key: String,
    pub value: String,
    pub effect: String,
    /// Operator `Exists` (a toleration written `key:Effect`, no `=`); otherwise `Equal`.
    #[serde(default)]
    pub exists: bool,
}

/// The default label domain. An installation sets its own (profile `label_domain`, flag
/// `--k8s-label-domain`, `WRAPT_SANDBOX_K8S_LABEL_DOMAIN`), the one its nodes are labelled with.
pub const DEFAULT_LABEL_DOMAIN: &str = "sandbox.example";

fn default_node_selector(domain: &str) -> BTreeMap<String, String> {
    [(format!("{domain}/runtime"), "sysbox".into())].into()
}

fn default_tolerations(domain: &str) -> Vec<TolerationConfig> {
    vec![TolerationConfig {
        key: format!("{domain}/harness-thread"),
        value: "true".into(),
        effect: "NoSchedule".into(),
        exists: false,
    }]
}

/// A DNS subdomain: lowercase letters, digits, hyphens and dots; every label 1-63 characters
/// starting and ending with a letter or digit; at most 253 characters in all.
fn is_dns_subdomain(value: &str) -> bool {
    value.len() <= 253
        && value.split('.').all(|label| {
            let bytes = label.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
                && bytes[0] != b'-'
                && bytes[bytes.len() - 1] != b'-'
        })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct K8sConfig {
    /// The threads namespace. The control plane's Role is limited to it.
    pub namespace: String,
    /// The image reference reported to the core, as `<repository>:<channel>`.
    pub image_repository: String,
    /// The pinned image each channel resolves to, preferably by digest. A channel
    /// without an entry fails claims with `ImageMissing`.
    pub images: BTreeMap<ImageChannel, String>,
    /// Reported zone. EBS volumes are zonal; the scheduler keeps a resumed pod in its
    /// volume's zone, so the provider does not pin one.
    pub zone: String,
    pub max_running: u32,
    pub thread_cpu_cap: u32,
    pub thread_memory_cap_mib: u64,
    pub runtime: RuntimeProfile,
    /// The DNS domain of the node labels and taints the default node selector and toleration
    /// use (`<domain>/runtime`, `<domain>/harness-thread`). Set it with
    /// [`K8sConfig::set_label_domain`] so the defaults follow it.
    pub label_domain: String,
    pub node_selector: BTreeMap<String, String>,
    pub tolerations: Vec<TolerationConfig>,
    /// The workspace claims' StorageClass. Empty: the claim names none, so the cluster's default
    /// applies.
    pub storage_class: String,
    pub snapshot_class: Option<String>,
    /// A ServiceAccount without a Pod Identity association. Its token is never mounted.
    pub service_account: String,
    pub core_url: String,
    pub ready_timeout_secs: u32,
    pub stop_timeout_secs: u32,
    pub snapshot_timeout_secs: u32,
    pub ssh_user_ca: Option<String>,
    pub threadd_tunnel_addr: Option<String>,
    pub threadd_tunnel_server_name: Option<String>,
}

impl Default for K8sConfig {
    fn default() -> Self {
        Self {
            namespace: "harness-threads".into(),
            image_repository: "wrapt-thread".into(),
            images: BTreeMap::new(),
            zone: "eu-west-1".into(),
            max_running: 60,
            thread_cpu_cap: 16,
            thread_memory_cap_mib: 64 * 1024,
            runtime: RuntimeProfile::sysbox(),
            label_domain: DEFAULT_LABEL_DOMAIN.into(),
            node_selector: default_node_selector(DEFAULT_LABEL_DOMAIN),
            tolerations: default_tolerations(DEFAULT_LABEL_DOMAIN),
            storage_class: "gp3".into(),
            snapshot_class: None,
            service_account: "harness-thread".into(),
            core_url: "http://wrapt-server.wrapt.svc:8081".into(),
            // A cold node takes about 2 min 30 s before the first Sysbox pod schedules, plus the
            // image pull and boot.
            ready_timeout_secs: 420,
            stop_timeout_secs: 30,
            snapshot_timeout_secs: 900,
            ssh_user_ca: None,
            threadd_tunnel_addr: None,
            threadd_tunnel_server_name: None,
        }
    }
}

impl K8sConfig {
    /// Changes the label domain. The default node selector and toleration of the old domain
    /// move to the new one; a node selector or tolerations that were set explicitly (they differ
    /// from those defaults) are left alone, so an explicit value always wins and the order in
    /// which sources apply does not matter.
    pub fn set_label_domain(&mut self, domain: &str) {
        if self.node_selector == default_node_selector(&self.label_domain) {
            self.node_selector = default_node_selector(domain);
        }
        if self.tolerations == default_tolerations(&self.label_domain) {
            self.tolerations = default_tolerations(domain);
        }
        domain.clone_into(&mut self.label_domain);
    }

    pub fn validate(&self) -> Result<(), SandboxError> {
        let _: Zone = self.zone.parse()?;
        let invalid = |message: &str| Err(SandboxError::InvalidRequest(message.into()));
        if self.namespace.is_empty() || self.runtime.runtime_class_name.is_empty() {
            return invalid("namespace and runtime class must not be empty");
        }
        if !is_dns_subdomain(&self.label_domain) {
            return invalid("label_domain must be a DNS subdomain such as sandbox.example");
        }
        if self.max_running == 0 || self.thread_cpu_cap == 0 {
            return invalid("CPU and capacity must be positive");
        }
        if self.thread_memory_cap_mib < 1024 {
            return invalid(
                "thread_memory_cap_mib requires a supported minimum of 1 GiB (1024 MiB)",
            );
        }
        if self.runtime.volume_mode == VolumeMode::Block
            && !self.runtime.block_device_path.starts_with("/dev/")
        {
            return invalid("block_device_path must be under /dev/");
        }
        Ok(())
    }
}

#[cfg(test)]
mod label_domain {
    use super::{K8sConfig, TolerationConfig};
    use std::collections::BTreeMap;

    #[test]
    fn the_default_label_domain_is_neutral() {
        let config = K8sConfig::default();
        assert_eq!(config.label_domain, super::DEFAULT_LABEL_DOMAIN);
        assert_eq!(
            config.node_selector,
            [("sandbox.example/runtime".to_string(), "sysbox".to_string())].into()
        );
        assert_eq!(config.tolerations[0].key, "sandbox.example/harness-thread");
    }

    #[test]
    fn an_explicit_domain_replaces_the_default() {
        let mut config = K8sConfig::default();
        config.set_label_domain("threads.acme.example");
        assert_eq!(config.label_domain, "threads.acme.example");
        assert_eq!(
            config.node_selector,
            [(
                "threads.acme.example/runtime".to_string(),
                "sysbox".to_string()
            )]
            .into()
        );
        assert_eq!(
            config.tolerations[0].key,
            "threads.acme.example/harness-thread"
        );
    }

    #[test]
    fn explicit_scheduling_values_win_over_the_domain() {
        let explicit_selector: BTreeMap<String, String> =
            [("pool".to_string(), "t".to_string())].into();
        let explicit_tolerations = vec![TolerationConfig {
            key: "dedicated".into(),
            value: "threads".into(),
            effect: "NoExecute".into(),
            exists: false,
        }];
        let mut config = K8sConfig {
            node_selector: explicit_selector.clone(),
            tolerations: explicit_tolerations.clone(),
            ..K8sConfig::default()
        };
        config.set_label_domain("threads.acme.example");
        assert_eq!(config.node_selector, explicit_selector);
        assert_eq!(config.tolerations, explicit_tolerations);
        assert_eq!(config.label_domain, "threads.acme.example");
        // Cleared values stay cleared.
        let mut cleared = K8sConfig {
            node_selector: BTreeMap::new(),
            tolerations: Vec::new(),
            ..K8sConfig::default()
        };
        cleared.set_label_domain("threads.acme.example");
        assert!(cleared.node_selector.is_empty() && cleared.tolerations.is_empty());
    }

    #[test]
    fn a_label_domain_must_be_a_dns_subdomain() {
        let long_label = "a".repeat(64);
        let too_long = vec!["abcdefghi"; 30].join(".");
        for bad in [
            "",
            "Sandbox.example",
            "sandbox_example",
            "-a.example",
            "a-.example",
            "a..example",
            ".example",
            "sandbox.example/",
            "sandbox example",
            long_label.as_str(),
            too_long.as_str(),
        ] {
            let mut config = K8sConfig::default();
            config.set_label_domain(bad);
            assert!(config.validate().is_err(), "{bad:?}");
        }
        for good in ["sandbox.example", "a", "a-b.c1.example"] {
            let mut config = K8sConfig::default();
            config.set_label_domain(good);
            config.validate().unwrap();
        }
    }
}
