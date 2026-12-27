//! A profile fetched from the core becomes a provider configuration here (OS4b).
//!
//! The core holds the non-secret `config` and the `secret_refs` of a profile: names, never
//! values. A reference is controller-local: `env:NAME` reads the environment variable
//! NAME of this process (a bare `NAME` means the same), `file:NAME` reads the file NAME under the
//! configured `--secrets-dir`, and `store:NAME` is a value the control plane fetched from the
//! core's credential store before building (OS4b-4; the resolver stays synchronous and holds
//! the fetched values in memory). The control plane resolves them itself; nothing here logs or
//! returns a resolved value, and the errors name the reference only.
use super::{RunnerError, check_kind};
use crate::{
    cli::{node_selector, plane_list, tolerations},
    k8s::{K8sConfig, RuntimeProfile},
    local::LocalConfig,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use wrapt_threads_api::internal::RunnerProfileView;

type EnvLookup = dyn Fn(&str) -> Option<String> + Send + Sync;

/// Resolves controller-local secret references.
#[derive(Clone)]
pub struct SecretResolver {
    dir: Option<PathBuf>,
    env: Arc<EnvLookup>,
    /// `store:NAME` values fetched from the core, by NAME (never printed).
    store: BTreeMap<String, SecretString>,
}

impl fmt::Debug for SecretResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretResolver")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl SecretResolver {
    /// Reads the process environment and files under `dir`.
    #[must_use]
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            env: Arc::new(|name| std::env::var(name).ok()),
            store: BTreeMap::new(),
        }
    }

    /// The prefetched `store:` values, by secret NAME (replaces any earlier ones).
    #[must_use]
    pub fn with_store(mut self, store: BTreeMap<String, SecretString>) -> Self {
        self.store = store;
        self
    }

    /// One prefetched `store:NAME` value.
    #[must_use]
    pub fn with_store_value(mut self, name: &str, value: SecretString) -> Self {
        self.store.insert(name.to_owned(), value);
        self
    }

    /// Uses `env` instead of the process environment (tests).
    #[must_use]
    pub fn with_env(
        mut self,
        env: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        self.env = Arc::new(env);
        self
    }

    /// # Errors
    /// `Secret` when the variable or file is missing, empty or outside the secrets directory.
    pub fn resolve(&self, reference: &str) -> Result<SecretString, RunnerError> {
        let fail = || RunnerError::Secret {
            reference: reference.into(),
        };
        let value = match reference.split_once(':') {
            Some(("file", name)) => {
                let dir = self.dir.as_deref().ok_or_else(fail)?;
                let relative = Path::new(name);
                if name.is_empty()
                    || !relative
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err(fail());
                }
                std::fs::read_to_string(dir.join(relative)).map_err(|_| fail())?
            }
            Some(("env", name)) => (self.env)(name).ok_or_else(fail)?,
            Some(("store", name)) => self
                .store
                .get(name)
                .map(|v| v.expose_secret().to_owned())
                .ok_or_else(fail)?,
            Some(_) => return Err(fail()),
            None => (self.env)(reference).ok_or_else(fail)?,
        };
        let value = value.trim();
        if value.is_empty() {
            return Err(fail());
        }
        Ok(SecretString::from(value.to_owned()))
    }
}

/// What a profile builds on: the process's own flags (image repository, core URL, tunnel,
/// plane), which a profile's `config` overrides.
#[derive(Clone)]
pub struct Defaults {
    pub local: LocalConfig,
    pub k8s: K8sConfig,
    /// `--guest-core-url` was given: `local.core_url` is that URL, and a profile's
    /// `guest_core_host` does not edit it (OV4b).
    pub guest_core_url_set: bool,
}

/// Where a k8s profile's credentials come from.
pub enum Kubeconfig {
    /// A file on the controller (a non-secret path in the profile `config`).
    Path(PathBuf),
    /// The content, from a secret reference.
    Secret(SecretString),
}

/// A provider configuration, with its secrets resolved. `Debug` shows no secret.
pub enum ProviderSpec {
    Docker {
        host: SecretString,
        config: Box<LocalConfig>,
    },
    K8s {
        config: Box<K8sConfig>,
        kubeconfig: Option<Kubeconfig>,
        context: Option<String>,
    },
    /// The host runner (OS4d). The profile names only where it lives; whether it may run at
    /// all, and as whom, comes from the server configuration file, never from the profile.
    Host {
        root: Option<PathBuf>,
        toolchain_dir: Option<PathBuf>,
        /// The token of the `repo_token` reference: the fetch credential of private HTTPS
        /// repositories (OS4d follow-up). Never shown.
        repo_token: Option<SecretString>,
    },
}

impl fmt::Debug for ProviderSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Docker { config, .. } => f
                .debug_struct("ProviderSpec::Docker")
                .field("zone", &config.zone)
                .finish_non_exhaustive(),
            Self::K8s { config, .. } => f
                .debug_struct("ProviderSpec::K8s")
                .field("namespace", &config.namespace)
                .finish_non_exhaustive(),
            Self::Host { root, .. } => f
                .debug_struct("ProviderSpec::Host")
                .field("root", root)
                .finish_non_exhaustive(),
        }
    }
}

fn text<'a>(config: &'a Value, key: &str) -> Option<&'a str> {
    config
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
}

fn number<T: TryFrom<u64>>(
    profile: &str,
    config: &Value,
    key: &str,
) -> Result<Option<T>, RunnerError> {
    let Some(value) = config.get(key) else {
        return Ok(None);
    };
    value
        .as_u64()
        .and_then(|n| T::try_from(n).ok())
        .map(Some)
        .ok_or_else(|| RunnerError::Config {
            profile: profile.into(),
            detail: format!("`{key}` must be a positive whole number"),
        })
}

fn secret_of(
    view: &RunnerProfileView,
    key: &str,
    secrets: &SecretResolver,
) -> Result<Option<SecretString>, RunnerError> {
    let Some(reference) = view.secret_refs.get(key) else {
        return Ok(None);
    };
    let reference = reference.as_str().ok_or_else(|| RunnerError::Config {
        profile: view.name.clone(),
        detail: format!("secret reference `{key}` must be a string"),
    })?;
    secrets.resolve(reference).map(Some)
}

/// The `guest_core_url` setting: an `http(s)` URL with a host and no user info, query or fragment.
fn guest_core_url(value: &str) -> Result<String, String> {
    let invalid = || {
        "`guest_core_url` must be an http(s) URL without user info, query or fragment".to_owned()
    };
    let url = reqwest::Url::parse(value).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

/// Builds the provider configuration of a profile the core returned.
///
/// # Errors
/// An unknown kind, a missing or malformed setting, or a secret
/// reference that does not resolve.
pub fn provider_spec(
    view: &RunnerProfileView,
    defaults: &Defaults,
    secrets: &SecretResolver,
) -> Result<ProviderSpec, RunnerError> {
    check_kind(&view.kind)?;
    let bad = |detail: String| RunnerError::Config {
        profile: view.name.clone(),
        detail,
    };
    let c = &view.config;
    let max_running = number::<u32>(&view.name, c, "max_running")?;
    let memory = number::<u64>(&view.name, c, "thread_memory_cap_mib")?;
    match view.kind.as_str() {
        "docker" => {
            let host = match secret_of(view, "host", secrets)? {
                Some(host) => host,
                None => text(c, "host")
                    .or_else(|| text(c, "socket"))
                    .map(|h| SecretString::from(h.to_owned()))
                    .ok_or_else(|| {
                        bad("a docker profile needs `host` (or a `host` secret)".into())
                    })?,
            };
            let mut config = defaults.local.clone();
            if let Some(v) = text(c, "image_repository") {
                v.clone_into(&mut config.image_repository);
            }
            if let Some(v) = text(c, "zone") {
                v.clone_into(&mut config.zone);
            }
            if let Some(v) = text(c, "plane") {
                config.plane = plane_list(v).map_err(bad)?.0;
            }
            if let Some(v) = max_running {
                config.max_running = v;
            }
            if let Some(v) = memory {
                config.thread_memory_cap_mib = v;
            }
            if let Some(v) = number::<u32>(&view.name, c, "thread_cpu_cap")? {
                config.thread_cpu_cap = Some(v);
            }
            match text(c, "runtime") {
                None => {}
                Some("sysbox") => config.sysbox = true,
                Some(other) => {
                    return Err(bad(format!(
                        "a docker profile's `runtime` can only be `sysbox`, not `{other}`"
                    )));
                }
            }
            // Where guests dial: the profile's `guest_core_url`, else `--guest-core-url` (already in
            // `config.core_url`), else today's derivation, which `guest_core_host` may edit.
            if let Some(guest) = text(c, "guest_core_url") {
                config.core_url = guest_core_url(guest).map_err(bad)?;
            } else if !defaults.guest_core_url_set
                && let Some(host) = text(c, "guest_core_host")
                && let Ok(mut url) = reqwest::Url::parse(&config.core_url)
                && url.set_host(Some(host)).is_ok()
            {
                config.core_url = url.to_string();
            }
            Ok(ProviderSpec::Docker {
                host,
                config: Box::new(config),
            })
        }
        "host" => Ok(ProviderSpec::Host {
            root: text(c, "root").map(PathBuf::from),
            toolchain_dir: text(c, "toolchain_dir").map(PathBuf::from),
            repo_token: secret_of(view, "repo_token", secrets)?,
        }),
        _ => {
            let mut config = defaults.k8s.clone();
            let stable = text(c, "image_stable")
                .ok_or_else(|| bad("a k8s profile needs a pinned `image_stable`".into()))?;
            config
                .images
                .insert(crate::provider::ImageChannel::Stable, stable.into());
            if let Some(v) = text(c, "image_canary") {
                config
                    .images
                    .insert(crate::provider::ImageChannel::Canary, v.into());
            }
            if let Some(v) = text(c, "namespace") {
                v.clone_into(&mut config.namespace);
            }
            // Where the thread pods dial: a cluster agent's forward service (OV4d D6).
            if let Some(guest) = text(c, "guest_core_url") {
                config.core_url = guest_core_url(guest).map_err(bad)?;
            }
            match text(c, "runtime") {
                Some("sysbox") => config.runtime = RuntimeProfile::sysbox(),
                Some("kata") => config.runtime = RuntimeProfile::kata(),
                Some(other) => return Err(bad(format!("unknown runtime {other:?}"))),
                None => {}
            }
            for (key, slot) in [
                ("image_repository", &mut config.image_repository),
                ("storage_class", &mut config.storage_class),
                ("service_account", &mut config.service_account),
                ("zone", &mut config.zone),
            ] {
                if let Some(v) = text(c, key) {
                    v.clone_into(slot);
                }
            }
            if let Some(v) = text(c, "snapshot_class") {
                config.snapshot_class = Some(v.into());
            }
            if let Some(v) = text(c, "label_domain") {
                config.set_label_domain(v);
            }
            if let Some(v) = text(c, "node_selector") {
                config.node_selector = node_selector(v).map_err(bad)?.0.into_iter().collect();
            }
            if let Some(v) = text(c, "tolerations") {
                config.tolerations = tolerations(v).map_err(bad)?.0;
            }
            if let Some(v) = max_running {
                config.max_running = v;
            }
            if let Some(v) = memory {
                config.thread_memory_cap_mib = v;
            }
            if let Some(v) = number::<u32>(&view.name, c, "thread_cpu_cap")? {
                config.thread_cpu_cap = v;
            }
            config.validate().map_err(|e| bad(e.to_string()))?;
            let kubeconfig = match secret_of(view, "kubeconfig", secrets)? {
                Some(content) => Some(Kubeconfig::Secret(content)),
                None => text(c, "kubeconfig").map(|p| Kubeconfig::Path(PathBuf::from(p))),
            };
            Ok(ProviderSpec::K8s {
                config: Box::new(config),
                kubeconfig,
                context: text(c, "context").map(str::to_owned),
            })
        }
    }
}

impl Kubeconfig {
    /// The kubeconfig document. Never logged.
    ///
    /// # Errors
    /// `Config` when a path cannot be read.
    pub fn document(&self, profile: &str) -> Result<SecretString, RunnerError> {
        match self {
            Self::Secret(content) => Ok(SecretString::from(content.expose_secret().to_owned())),
            Self::Path(path) => std::fs::read_to_string(path)
                .map(SecretString::from)
                .map_err(|_| RunnerError::Config {
                    profile: profile.into(),
                    detail: "the kubeconfig file cannot be read".into(),
                }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view(kind: &str, config: Value, refs: Value) -> RunnerProfileView {
        RunnerProfileView {
            name: "lima".into(),
            kind: kind.into(),
            config,
            secret_refs: refs,
            capabilities: json!({}),
            backend_identity: None,
            enabled: true,
            implicit: false,
            cross_thread: "shared".into(),
            acknowledgement_missing: false,
            epoch: None,
            version: 1,
        }
    }
    fn defaults() -> Defaults {
        Defaults {
            local: LocalConfig::default(),
            k8s: K8sConfig::default(),
            guest_core_url_set: false,
        }
    }
    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wrapt-secrets-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_docker_provider_is_built_from_an_env_reference_and_the_value_never_shows() {
        let secret = "tcp://fictional-user:fictional-password@docker.example:2376";
        let resolver = SecretResolver::new(None)
            .with_env(move |name| (name == "LIMA_DOCKER_HOST").then(|| secret.to_owned()));
        let v = view(
            "docker",
            json!({"max_running": 2, "zone": "lima"}),
            json!({"host": "env:LIMA_DOCKER_HOST"}),
        );
        let spec = provider_spec(&v, &defaults(), &resolver).unwrap();
        let ProviderSpec::Docker { host, config } = &spec else {
            panic!("expected docker");
        };
        assert_eq!(host.expose_secret(), secret);
        assert_eq!((config.max_running, config.zone.as_str()), (2, "lima"));
        assert!(!format!("{spec:?}").contains("fictional-password"));
        assert!(!format!("{v:?}").contains("fictional-password"));
        let error = provider_spec(
            &view("docker", json!({}), json!({"host": "env:ABSENT_VAR"})),
            &defaults(),
            &resolver,
        )
        .unwrap_err();
        assert!(error.to_string().contains("ABSENT_VAR"));
        assert!(!error.to_string().contains("fictional-password"));
    }

    #[test]
    fn a_docker_runtime_setting_turns_sysbox_on_and_unknown_values_are_refused() {
        let resolver = SecretResolver::new(None);
        let build = |config: Value| {
            provider_spec(&view("docker", config, json!({})), &defaults(), &resolver)
        };
        let ProviderSpec::Docker { config, .. } =
            build(json!({"host": "unix:///fx.sock", "runtime": "sysbox"})).unwrap()
        else {
            panic!("expected docker");
        };
        assert!(config.sysbox);
        let ProviderSpec::Docker { config, .. } =
            build(json!({"host": "unix:///fx.sock"})).unwrap()
        else {
            panic!("expected docker");
        };
        assert!(!config.sysbox);
        let Err(error) = build(json!({"host": "unix:///fx.sock", "runtime": "kata"})) else {
            panic!("an unknown runtime is refused");
        };
        assert!(matches!(error, RunnerError::Config { .. }), "{error}");
    }

    #[test]
    fn a_k8s_provider_is_built_from_a_file_reference_under_the_secrets_dir() {
        let dir = tempdir("k8s");
        let secret = "apiVersion: v1\nclusters: []\n# fictional-kubeconfig-token\n";
        std::fs::write(dir.join("prod.kubeconfig"), format!("{secret}\n")).unwrap();
        let resolver = SecretResolver::new(Some(dir.clone()));
        let v = view(
            "k8s",
            json!({"image_stable": "registry.example/thread@sha256:aa", "namespace": "threads-prod", "max_running": 5}),
            json!({"kubeconfig": "file:prod.kubeconfig"}),
        );
        let spec = provider_spec(&v, &defaults(), &resolver).unwrap();
        let ProviderSpec::K8s {
            config, kubeconfig, ..
        } = &spec
        else {
            panic!("expected k8s");
        };
        assert_eq!(
            (config.namespace.as_str(), config.max_running),
            ("threads-prod", 5)
        );
        let document = kubeconfig.as_ref().unwrap().document("lima").unwrap();
        assert_eq!(document.expose_secret(), secret.trim());
        assert!(!format!("{spec:?}").contains("fictional-kubeconfig-token"));
        // A reference cannot leave the secrets directory, and a file needs a directory.
        for bad in ["file:../escape", "file:/etc/passwd", "file:"] {
            assert!(resolver.resolve(bad).is_err(), "{bad}");
        }
        assert!(
            SecretResolver::new(None)
                .resolve("file:prod.kubeconfig")
                .is_err()
        );
        let error = resolver.resolve("file:missing").unwrap_err().to_string();
        assert!(!error.contains("fictional-kubeconfig-token"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_host_profile_is_built_without_any_enable_switch() {
        // The profile carries no `enabled` key: the server configuration file decides at
        // claim, so building never depends on it (OS4d, prohibition 1).
        let resolver = SecretResolver::new(None);
        let spec = provider_spec(
            &view(
                "host",
                json!({"root": "/srv/wp-host", "toolchain_dir": "/opt/wp-tc"}),
                json!({}),
            ),
            &defaults(),
            &resolver,
        )
        .unwrap();
        let ProviderSpec::Host {
            root,
            toolchain_dir,
            ..
        } = spec
        else {
            panic!("expected host");
        };
        assert_eq!(root.as_deref(), Some(Path::new("/srv/wp-host")));
        assert_eq!(toolchain_dir.as_deref(), Some(Path::new("/opt/wp-tc")));
        let bare =
            provider_spec(&view("host", json!({}), json!({})), &defaults(), &resolver).unwrap();
        assert!(matches!(
            bare,
            ProviderSpec::Host {
                root: None,
                toolchain_dir: None,
                repo_token: None
            }
        ));
    }

    #[test]
    fn a_store_reference_resolves_from_the_prefetched_values_and_never_shows() {
        let marker = "fictional-store-marker-42";
        let resolver = SecretResolver::new(None)
            .with_env(|_| None)
            .with_store_value("repo-token", SecretString::from(marker.to_owned()));
        assert_eq!(
            resolver
                .resolve("store:repo-token")
                .unwrap()
                .expose_secret(),
            marker
        );
        assert!(!format!("{resolver:?}").contains(marker));
        assert!(!format!("{resolver:?}").contains("repo-token"));
        // Not prefetched: an error that names the reference only.
        let error = resolver.resolve("store:absent").unwrap_err();
        assert!(matches!(&error, RunnerError::Secret { reference } if reference == "store:absent"));
        assert!(!error.to_string().contains(marker));
        // An empty prefetched value is refused like an empty variable.
        let empty = SecretResolver::new(None)
            .with_store([("blank".to_owned(), SecretString::from("  ".to_owned()))].into());
        assert!(empty.resolve("store:blank").is_err());
        // The other forms behave as before, and `store:` never reads the environment.
        let env = SecretResolver::new(None).with_env(|n| (n == "NAME").then(|| " v \n".into()));
        assert_eq!(env.resolve("env:NAME").unwrap().expose_secret(), "v");
        assert_eq!(env.resolve("NAME").unwrap().expose_secret(), "v");
        assert!(env.resolve("store:NAME").is_err());
        assert!(env.resolve("file:NAME").is_err());
    }

    #[test]
    fn a_host_profile_resolves_its_repo_token_reference_and_it_never_shows() {
        let marker = "fictional-repo-token-77";
        let resolver = SecretResolver::new(None)
            .with_env(|n| (n == "GH_TOKEN").then(|| marker.to_owned()))
            .with_store_value("gh", SecretString::from(marker.to_owned()));
        for reference in ["env:GH_TOKEN", "store:gh"] {
            let v = view("host", json!({}), json!({"repo_token": reference}));
            let spec = provider_spec(&v, &defaults(), &resolver).unwrap();
            let ProviderSpec::Host { repo_token, .. } = &spec else {
                panic!("expected host");
            };
            assert_eq!(repo_token.as_ref().unwrap().expose_secret(), marker);
            assert!(!format!("{spec:?}").contains(marker));
        }
        // No reference, no token; an unresolvable one fails naming the reference only.
        let bare =
            provider_spec(&view("host", json!({}), json!({})), &defaults(), &resolver).unwrap();
        assert!(matches!(
            bare,
            ProviderSpec::Host {
                repo_token: None,
                ..
            }
        ));
        let error = provider_spec(
            &view("host", json!({}), json!({"repo_token": "store:absent"})),
            &defaults(),
            &resolver,
        )
        .unwrap_err();
        assert!(error.to_string().contains("store:absent"));
    }

    #[test]
    fn a_k8s_profile_sets_the_label_domain_and_explicit_scheduling_wins() {
        let resolver = SecretResolver::new(None);
        let build = |extra: Value| {
            let mut config = json!({"image_stable": "i:1", "label_domain": "threads.acme.example"});
            config
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            provider_spec(&view("k8s", config, json!({})), &defaults(), &resolver)
        };
        let ProviderSpec::K8s { config, .. } = build(json!({})).unwrap() else {
            panic!("expected k8s");
        };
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
        let ProviderSpec::K8s { config, .. } =
            build(json!({"node_selector": "pool=t", "tolerations": "dedicated=threads:NoExecute"}))
                .unwrap()
        else {
            panic!("expected k8s");
        };
        assert_eq!(
            config.node_selector,
            [("pool".to_string(), "t".to_string())].into()
        );
        assert_eq!(config.tolerations[0].key, "dedicated");
        assert!(build(json!({"label_domain": "Bad Domain"})).is_err());
    }

    #[test]
    fn unknown_kinds_are_refused() {
        let resolver = SecretResolver::new(None);
        let error =
            provider_spec(&view("vm", json!({}), json!({})), &defaults(), &resolver).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("is not served by this control plane")
        );
        // A docker profile with neither a host nor a secret, and a k8s one without an image.
        assert!(
            provider_spec(
                &view("docker", json!({}), json!({})),
                &defaults(),
                &resolver
            )
            .is_err()
        );
        assert!(provider_spec(&view("k8s", json!({}), json!({})), &defaults(), &resolver).is_err());
    }
}
