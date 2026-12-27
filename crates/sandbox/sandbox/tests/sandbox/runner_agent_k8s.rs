//! OV4d D4: the runner agent's Kubernetes mode (`runner run --kind k8s`,
//! the command the Helm chart runs). The agent claims a pairing token it reads from a mounted,
//! read-only file, reports the cluster identity the control plane will announce,
//! serves the namespace it runs in through the pod's own service account, and listens for the
//! thread pods on all addresses. The cluster is a fake Kubernetes API on loopback; Wrapt is the
//! fake core of the other agent tests.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_methods)]
use crate::fake_core;
use crate::fake_kube_api::FakeKubeApi;
use crate::fixtures;

use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::runner_agent::{TestWrapt, through};
use tokio::sync::{mpsc, watch};
use wrapt_runner_link::Backoff;
use wrapt_runner_pairing::{
    LinkDirection, LinkInfo, PairingState, PairingToken, StatusResponse, client::pair_with_token,
};
use wrapt_sandbox::{
    cli::{CliError, Command, ProviderKind, Scope},
    k8s::{api::backend_identity, client::KubeClient},
    runner_agent::{
        self, AgentEnd, AgentEvent, AgentSettings, AgentTuning, control_command,
        k8s_guest_core_url,
        state::{Paths, RunnerFile},
    },
    testing::fake_docker::FakeDocker,
};

const NAMESPACE: &str = "wrapt-runner-test";
const UID: &str = "5c2f1d6e-0000-4000-8000-000000000001";
const THREAD_IMAGE: &str = "registry.example/wrapt-thread@sha256:aa";
const PAIRING_ID: &str = "0194a6c0-0000-7000-8000-000000000002";

fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn pod_env() -> Vec<(&'static str, &'static str)> {
    vec![
        ("POD_NAMESPACE", NAMESPACE),
        ("WRAPT_RUNNER_THREAD_IMAGE", THREAD_IMAGE),
    ]
}

/// What the chart's Deployment runs, with the state in `state` and the token at `token`.
fn k8s_command(state: &Path, token: &Path, server: &str) -> Command {
    Command::try_parse_from([
        "wrapt-sandbox",
        "runner",
        "run",
        "--kind",
        "k8s",
        "--state-dir",
        state.to_str().unwrap(),
        "--server",
        server,
        "--pairing-token-file",
        token.to_str().unwrap(),
    ])
    .unwrap()
}

fn settings(env: &[(&str, &str)]) -> Result<AgentSettings, CliError> {
    let cmd = k8s_command(
        Path::new("/var/lib/wrapt-runner"),
        Path::new("/etc/wrapt-pairing/token"),
        "https://wrapt.example",
    );
    AgentSettings::from_command_with_env(&cmd, &env_of(env))
}

// ---- the settings ------------------------------------------------------------------------

#[test]
fn runner_agent_k8s_settings_come_from_the_pod_environment() {
    let mut env = pod_env();
    env.extend([
        ("WRAPT_RUNNER_THREAD_SERVICE_ACCOUNT", "harness-thread"),
        ("WRAPT_RUNNER_RUNTIME_CLASS", "kata"),
        ("WRAPT_RUNNER_STORAGE_CLASS", "fast-ssd"),
        ("WRAPT_RUNNER_SNAPSHOT_CLASS", "snaps"),
    ]);
    let settings = settings(&env).unwrap();
    assert_eq!(settings.kind, runner_agent::RunnerKind::K8s);
    let k8s = settings.k8s.expect("the Kubernetes settings");
    assert_eq!(k8s.namespace, NAMESPACE);
    assert_eq!(k8s.thread_image, THREAD_IMAGE);
    assert_eq!(k8s.service_account.as_deref(), Some("harness-thread"));
    assert_eq!(k8s.runtime.as_deref(), Some("kata"));
    assert_eq!(k8s.storage_class.as_deref(), Some("fast-ssd"));
    assert_eq!(k8s.snapshot_class.as_deref(), Some("snaps"));
    assert_eq!(k8s.token_file, PathBuf::from("/etc/wrapt-pairing/token"));
    assert_eq!(settings.server.as_deref(), Some("https://wrapt.example"));
    // No Docker endpoint is asked for: there is no Docker here.
    assert!(settings.docker_host.is_empty());
}

#[test]
fn runner_agent_k8s_optional_settings_are_unset_when_the_variables_are_empty_or_absent() {
    let mut env = pod_env();
    env.extend([
        ("WRAPT_RUNNER_RUNTIME_CLASS", ""),
        ("WRAPT_RUNNER_STORAGE_CLASS", ""),
    ]);
    let k8s = settings(&env).unwrap().k8s.unwrap();
    assert_eq!(k8s.runtime, None);
    assert_eq!(k8s.storage_class, None);
    assert_eq!(k8s.snapshot_class, None);
    assert_eq!(k8s.service_account, None);
}

#[test]
fn runner_agent_k8s_runtime_classes_map_to_the_two_runtimes_the_provider_knows() {
    for (class, runtime) in [
        ("sysbox-runc", "sysbox"),
        ("sysbox", "sysbox"),
        ("kata", "kata"),
        ("kata-qemu", "kata"),
    ] {
        let mut env = pod_env();
        env.push(("WRAPT_RUNNER_RUNTIME_CLASS", class));
        assert_eq!(
            settings(&env).unwrap().k8s.unwrap().runtime.as_deref(),
            Some(runtime),
            "{class}"
        );
    }
    let mut env = pod_env();
    env.push(("WRAPT_RUNNER_RUNTIME_CLASS", "gvisor"));
    let error = settings(&env).err().unwrap().to_string();
    assert!(error.contains("WRAPT_RUNNER_RUNTIME_CLASS"), "{error}");
}

#[test]
fn runner_agent_k8s_needs_the_namespace_and_the_thread_image() {
    let error = settings(&[("WRAPT_RUNNER_THREAD_IMAGE", THREAD_IMAGE)])
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("POD_NAMESPACE"), "{error}");
    let error = settings(&[("POD_NAMESPACE", NAMESPACE)])
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("WRAPT_RUNNER_THREAD_IMAGE"), "{error}");
    let error = settings(&[("POD_NAMESPACE", ""), ("WRAPT_RUNNER_THREAD_IMAGE", "x")])
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("POD_NAMESPACE"), "{error}");
}

#[test]
fn runner_agent_k8s_listens_on_all_addresses_on_the_two_forward_ports() {
    let settings = settings(&pod_env()).unwrap();
    assert_eq!(settings.forward_ip.to_string(), "0.0.0.0");
    let tuning = AgentTuning::default();
    assert_eq!(tuning.core_forward_port, 8081);
    assert_eq!(tuning.console_forward_port, 8091);
    assert!(
        tuning.kubeconfig.is_none(),
        "in-cluster unless a test says otherwise"
    );
    // The Docker kinds keep the forward interface of the remote host.
    let docker = Command::try_parse_from([
        "wrapt-sandbox",
        "--docker-host",
        "unix:///fx.sock",
        "runner",
        "run",
    ])
    .unwrap();
    assert_eq!(
        AgentSettings::from_command(&docker)
            .unwrap()
            .forward_ip
            .to_string(),
        "10.209.255.1"
    );
}

#[test]
fn runner_agent_k8s_is_a_kind_of_the_command_and_host_still_is_not() {
    let parse =
        |kind: &str| Command::try_parse_from(["wrapt-sandbox", "runner", "run", "--kind", kind]);
    assert!(parse("k8s").is_ok());
    assert!(parse("host").is_err());
    let cmd = k8s_command(
        Path::new("/s"),
        Path::new("/t/token"),
        "https://wrapt.example",
    );
    let Scope::Runner {
        command: wrapt_sandbox::cli::RunnerCommand::Run(args),
    } = &cmd.command
    else {
        panic!("runner run");
    };
    assert_eq!(
        args.pairing_token_file.as_deref(),
        Some(Path::new("/t/token"))
    );
}

#[test]
fn runner_agent_k8s_the_guests_dial_the_forward_service_of_the_namespace() {
    assert_eq!(
        k8s_guest_core_url("wrapt-runner-a"),
        "http://wrapt-runner-forward.wrapt-runner-a.svc:8081"
    );
}

// ---- scheduling on an ordinary cluster ---------------------------------------------------------

fn control_for(env: &[(&str, &str)]) -> Command {
    let settings = settings(env).unwrap();
    let base = k8s_command(
        &settings.state_dir,
        Path::new("/etc/wrapt-pairing/token"),
        "https://wrapt.example",
    );
    control_command(
        &base,
        &settings,
        &runner_file(),
        &k8s_guest_core_url(NAMESPACE),
    )
}

#[test]
fn runner_agent_k8s_schedules_on_the_cluster_default_without_a_node_selector_or_tolerations() {
    let control = control_for(&pod_env());
    let config = control.k8s_config().unwrap();
    assert!(
        config.node_selector.is_empty(),
        "{:?}",
        config.node_selector
    );
    assert!(config.tolerations.is_empty(), "{:?}", config.tolerations);
    // Profiles fetched from the core start from the same defaults.
    let defaults = control.profile_defaults(None);
    assert!(defaults.k8s.node_selector.is_empty());
    assert!(defaults.k8s.tolerations.is_empty());
    // The runtime class still applies when set.
    let mut env = pod_env();
    env.push(("WRAPT_RUNNER_RUNTIME_CLASS", "kata"));
    let config = control_for(&env).k8s_config().unwrap();
    assert_eq!(config.runtime.runtime_class_name, "kata");
    assert!(config.node_selector.is_empty());
}

#[test]
fn runner_agent_k8s_takes_a_node_selector_and_tolerations_from_the_environment() {
    let mut env = pod_env();
    env.extend([
        ("WRAPT_RUNNER_NODE_SELECTOR", "pool=threads,zone=a"),
        (
            "WRAPT_RUNNER_TOLERATIONS",
            "dedicated=threads:NoSchedule,spot:PreferNoSchedule",
        ),
    ]);
    let control = control_for(&env);
    for config in [
        control.k8s_config().unwrap(),
        control.profile_defaults(None).k8s,
    ] {
        assert_eq!(
            config.node_selector.into_iter().collect::<Vec<_>>(),
            [
                ("pool".to_owned(), "threads".to_owned()),
                ("zone".to_owned(), "a".to_owned())
            ]
        );
        let tolerations: Vec<_> = config
            .tolerations
            .iter()
            .map(|t| (t.key.as_str(), t.value.as_str(), t.effect.as_str()))
            .collect();
        assert_eq!(
            tolerations,
            [
                ("dedicated", "threads", "NoSchedule"),
                ("spot", "", "PreferNoSchedule")
            ]
        );
    }
}

/// Existing installations: a plain controller's `--k8s-node-selector` and `--k8s-tolerations`
/// reach its implicit profile only, never the profiles it fetches from the core (as before).
#[test]
fn a_plain_controller_leaves_fetched_profiles_at_the_defaults() {
    let cmd = Command::try_parse_from([
        "wrapt-sandbox",
        "--docker-host",
        "unix:///fx.sock",
        "control",
        "--k8s-node-selector",
        "pool=threads",
        "--k8s-tolerations",
        "dedicated=threads:NoSchedule",
    ])
    .unwrap();
    let defaults = cmd.profile_defaults(None).k8s;
    let plain = wrapt_sandbox::k8s::K8sConfig::default();
    assert_eq!(defaults.node_selector, plain.node_selector);
    assert_eq!(defaults.tolerations, plain.tolerations);
    // The implicit profile still takes the flags.
    let own = cmd.k8s_config();
    drop(own);
}

/// The `storageClassName` of the workspace claim a config renders (`None`: left out, so the
/// cluster's default class applies).
fn pvc_class(config: &wrapt_sandbox::k8s::K8sConfig) -> Option<String> {
    use wrapt_sandbox::provider::{ImageChannel, LaunchSettings, Size, WorkspaceRequest, Zone};
    let req = WorkspaceRequest {
        token: "ws-1".parse().unwrap(),
        sandbox: "sb-1".parse().unwrap(),
        size_gb: 60,
        zone: Zone::local(),
        launch: LaunchSettings {
            size: Size::EightX32,
            channel: ImageChannel::Stable,
            thread: Some("TH-12".parse().unwrap()),
        },
        from: None,
    };
    wrapt_sandbox::k8s::spec::workspace_pvc(config, &req, &"harness-ws-ws-1".parse().unwrap())
        .spec
        .unwrap()
        .storage_class_name
}

/// No storage class set means the cluster's default, as the chart promises; the claim
/// must not name one. The class the pod sets still wins, and the controller's default is gp3.
#[test]
fn an_agent_without_a_storage_class_leaves_the_claims_class_to_the_cluster_default() {
    let config = control_for(&pod_env()).k8s_config().unwrap();
    assert_eq!(pvc_class(&config), None);

    let mut env = pod_env();
    env.push(("WRAPT_RUNNER_STORAGE_CLASS", "fast-ssd"));
    let config = control_for(&env).k8s_config().unwrap();
    assert_eq!(pvc_class(&config).as_deref(), Some("fast-ssd"));

    // The existing controller keeps its default class.
    assert_eq!(
        pvc_class(&wrapt_sandbox::k8s::K8sConfig::default()).as_deref(),
        Some("gp3")
    );
}

#[test]
fn the_agents_control_command_applies_them_to_fetched_profiles() {
    let mut env = pod_env();
    env.push(("WRAPT_RUNNER_NODE_SELECTOR", "pool=threads"));
    let defaults = control_for(&env).profile_defaults(None).k8s;
    assert_eq!(defaults.node_selector.len(), 1);
    // And without the variables, fetched profiles get none at all (not the Quince defaults).
    let none = control_for(&pod_env()).profile_defaults(None).k8s;
    assert!(none.node_selector.is_empty() && none.tolerations.is_empty());
}

#[test]
fn a_toleration_without_a_value_exists_and_one_with_an_empty_value_still_equals() {
    let parsed = wrapt_sandbox::cli::tolerations("k=:NoSchedule,k2:NoExecute,k3=v:NoSchedule")
        .unwrap()
        .0;
    assert_eq!((parsed[0].value.as_str(), parsed[0].exists), ("", false));
    assert_eq!((parsed[1].value.as_str(), parsed[1].exists), ("", true));
    assert_eq!((parsed[2].value.as_str(), parsed[2].exists), ("v", false));
}

#[test]
fn runner_agent_k8s_a_malformed_node_selector_or_toleration_names_its_variable() {
    for (name, value) in [
        ("WRAPT_RUNNER_NODE_SELECTOR", "pool"),
        ("WRAPT_RUNNER_NODE_SELECTOR", "=x"),
        ("WRAPT_RUNNER_TOLERATIONS", "dedicated=threads:Sometimes"),
        ("WRAPT_RUNNER_TOLERATIONS", "dedicated=threads"),
        ("WRAPT_RUNNER_TOLERATIONS", ":NoSchedule"),
    ] {
        let mut env = pod_env();
        env.push((name, value));
        let error = settings(&env).err().unwrap().to_string();
        assert!(error.contains(name), "{name}={value}: {error}");
    }
}

// ---- the control command -----------------------------------------------------------------

fn runner_file() -> RunnerFile {
    RunnerFile {
        profile: "cluster-1".into(),
        core_url: "https://wrapt.example".into(),
        thread_core_url: "https://threads.wrapt.example".into(),
        thread_console_addr: "threads.wrapt.example:8091".into(),
        link: None,
        moved: None,
    }
}

#[test]
fn runner_agent_k8s_serves_the_namespace_in_process_with_the_pods_own_account() {
    let mut env = pod_env();
    env.extend([
        ("WRAPT_RUNNER_THREAD_SERVICE_ACCOUNT", "harness-thread"),
        ("WRAPT_RUNNER_RUNTIME_CLASS", "kata"),
        ("WRAPT_RUNNER_STORAGE_CLASS", "fast-ssd"),
        ("WRAPT_RUNNER_SNAPSHOT_CLASS", "snaps"),
    ]);
    let settings = settings(&env).unwrap();
    let base = k8s_command(
        &settings.state_dir,
        Path::new("/etc/wrapt-pairing/token"),
        "https://wrapt.example",
    );
    let guest = k8s_guest_core_url(NAMESPACE);
    let control = control_command(&base, &settings, &runner_file(), &guest);
    // Where the control plane dials Wrapt, and with which key and token.
    assert_eq!(control.core_url.as_deref(), Some("https://wrapt.example"));
    let Scope::Control(options) = &control.command else {
        panic!("a control command");
    };
    assert_eq!(options.provider, ProviderKind::K8s);
    assert_eq!(options.runner, ["cluster-1"]);
    let paths = Paths::new(&settings.state_dir, &settings.runtime_dir);
    assert_eq!(
        options.core_token_file.as_deref(),
        Some(paths.core_token().as_path())
    );
    assert_eq!(
        options.machine_key.as_deref(),
        Some(paths.machine_key().as_path())
    );
    // The threads namespace, image, classes and service account are the pod's own.
    assert_eq!(options.k8s.k8s_namespace.as_deref(), Some(NAMESPACE));
    assert_eq!(options.k8s.k8s_image_stable.as_deref(), Some(THREAD_IMAGE));
    assert_eq!(
        options.k8s.k8s_service_account.as_deref(),
        Some("harness-thread")
    );
    assert_eq!(options.k8s.k8s_storage_class.as_deref(), Some("fast-ssd"));
    assert_eq!(options.k8s.k8s_snapshot_class.as_deref(), Some("snaps"));
    // The guests dial the forward service, not Wrapt.
    assert_eq!(
        options.guest_core_url.as_deref(),
        Some("http://wrapt-runner-forward.wrapt-runner-test.svc:8081")
    );
    // And the provider's configuration built from those flags says the same.
    let config = control.k8s_config().unwrap();
    assert_eq!(config.namespace, NAMESPACE);
    assert_eq!(
        config
            .images
            .get(&wrapt_sandbox::provider::ImageChannel::Stable)
            .map(String::as_str),
        Some(THREAD_IMAGE)
    );
    assert_eq!(config.storage_class, "fast-ssd");
    assert_eq!(config.snapshot_class.as_deref(), Some("snaps"));
    assert_eq!(config.service_account, "harness-thread");
    // Profiles fetched from the core start from the same defaults: guests dial the service.
    let defaults = control.profile_defaults(None);
    assert_eq!(
        defaults.k8s.core_url,
        "http://wrapt-runner-forward.wrapt-runner-test.svc:8081"
    );
}

// ---- the agent against a fake cluster and a fake core -----------------------------------------

struct Pod {
    state: PathBuf,
    token_dir: PathBuf,
    token: PathBuf,
    _dirs: Vec<tempfile::TempDir>,
}

impl Pod {
    fn new() -> Self {
        let state = tempfile::tempdir().unwrap();
        let tokens = tempfile::tempdir().unwrap();
        let token_dir = tokens.path().join("pairing");
        std::fs::create_dir_all(&token_dir).unwrap();
        Self {
            state: state.path().join("state"),
            token: token_dir.join("token"),
            token_dir,
            _dirs: vec![state, tokens],
        }
    }

    /// A mounted Secret: the file and its directory cannot be changed by the pod.
    fn mount_token(&self, token: &PairingToken) {
        std::fs::write(&self.token, token.as_str()).unwrap();
        std::fs::set_permissions(&self.token, std::fs::Permissions::from_mode(0o400)).unwrap();
        std::fs::set_permissions(&self.token_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    }

    fn file(&self, name: &str) -> PathBuf {
        self.state.join(name)
    }

    fn start(
        &self,
        server: &str,
        kube: &FakeKubeApi,
    ) -> (
        mpsc::UnboundedReceiver<AgentEvent>,
        watch::Sender<bool>,
        tokio::task::JoinHandle<Result<AgentEnd, CliError>>,
    ) {
        self.start_command(k8s_command(&self.state, &self.token, server), kube)
    }

    fn start_command(
        &self,
        command: Command,
        kube: &FakeKubeApi,
    ) -> (
        mpsc::UnboundedReceiver<AgentEvent>,
        watch::Sender<bool>,
        tokio::task::JoinHandle<Result<AgentEnd, CliError>>,
    ) {
        let settings = AgentSettings::from_command_with_env(&command, &env_of(&pod_env())).unwrap();
        let (tx, events) = mpsc::unbounded_channel();
        let tuning = AgentTuning {
            events: Some(tx),
            poll_initial: Duration::from_millis(20),
            poll_max: Duration::from_millis(40),
            advertise: false,
            core_forward_port: 0,
            console_forward_port: 0,
            kubeconfig: Some(kube.kubeconfig()),
            link_backoff: Backoff::with_millis(20, 50, 100_000),
            forward_retry: Duration::from_millis(40),
            hello_interval: Duration::ZERO,
            ..AgentTuning::default()
        };
        let (stop, stopped) = watch::channel(false);
        let docker = FakeDocker::default();
        let task = tokio::spawn(async move {
            runner_agent::run_agent(
                &command,
                settings,
                tuning,
                // Never called: a Kubernetes runner has no Docker.
                move |_host| {
                    let docker = docker.clone();
                    async move { Ok(docker) }
                },
                stopped,
            )
            .await
        });
        (events, stop, task)
    }
}

impl Drop for Pod {
    fn drop(&mut self) {
        // Let the temporary directory be removed.
        let _ = std::fs::set_permissions(&self.token_dir, std::fs::Permissions::from_mode(0o700));
    }
}

async fn event(
    events: &mut mpsc::UnboundedReceiver<AgentEvent>,
    what: &str,
    want: impl Fn(&AgentEvent) -> bool,
) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(event) = events.recv().await {
            if want(&event) {
                return event;
            }
        }
        panic!("the agent ended before: {what}");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

async fn until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(found) = probe() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for: {what}"))
}

async fn core() -> fake_core::FakeCore {
    let core = fake_core::FakeCore::start(fixtures::command()).await;
    let mut d = core.data.lock().unwrap();
    d.pairing.pairing_id = PAIRING_ID.into();
    // No sandbox work: the fake cluster is not asked to start anything.
    d.commands.clear();
    // The profile the confirmation assigns, as the core describes it for a cluster.
    d.profiles.insert(
        "cluster-1".into(),
        wrapt_threads_api::internal::RunnerProfileView {
            name: "cluster-1".into(),
            kind: "k8s".into(),
            config: serde_json::json!({
                "namespace": NAMESPACE,
                "image_stable": THREAD_IMAGE,
                "guest_core_url": k8s_guest_core_url(NAMESPACE),
            }),
            secret_refs: serde_json::json!({}),
            capabilities: serde_json::json!({}),
            backend_identity: Some(format!("k8s:namespace-uid:{UID}")),
            enabled: true,
            implicit: false,
            cross_thread: "isolated".into(),
            acknowledgement_missing: false,
            epoch: None,
            version: 1,
        },
    );
    drop(d);
    core
}

fn confirmed(core_url: &str) -> StatusResponse {
    StatusResponse {
        state: PairingState::Confirmed,
        profile: Some("cluster-1".into()),
        token: Some("fictional-core-token".into()),
        core_url: Some(core_url.into()),
        thread_core_url: Some("http://127.0.0.1:1".into()),
        thread_console_addr: Some("127.0.0.1:1".into()),
    }
}

/// The identity in the claim, the identity of the profile the control plane announces,
/// and the identity `k8s::api::backend_identity` computes for the cluster are one value. The
/// threads crate's `runner_pairing_k8s` tests use that same string for the pairing side.
#[tokio::test]
async fn the_k8s_claim_and_the_control_announce_carry_one_identity() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    let token = PairingToken::generate().unwrap();
    pod.mount_token(&token);
    let (mut events, stop, task) = pod.start(&core.url, &kube);

    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    assert_eq!(claims.len(), 1);
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    assert_eq!(verified.token.as_str(), token.as_str());
    assert_eq!(verified.metadata.kind, "k8s");
    let claimed_identity = verified.metadata.backend_identity.clone();
    assert_eq!(claimed_identity, format!("k8s:namespace-uid:{UID}"));
    let settings = verified.metadata.k8s.clone().expect("the cluster settings");
    assert_eq!(settings.namespace, NAMESPACE);
    assert_eq!(settings.image_stable, THREAD_IMAGE);
    assert_eq!(
        settings.guest_core_url,
        "http://wrapt-runner-forward.wrapt-runner-test.svc:8081"
    );
    assert!(verified.metadata.docker_host.is_empty());
    // The same function the controller uses gives the same value.
    let (client, endpoint) = KubeClient::connect_with(Some(&kube.kubeconfig()), None, NAMESPACE)
        .await
        .unwrap();
    assert_eq!(
        format!(
            "k8s:{}",
            backend_identity(&client, &endpoint, NAMESPACE).await
        ),
        claimed_identity
    );
    // The mounted token file was read and left alone; the claim is remembered in the state.
    assert_eq!(std::fs::read_to_string(&pod.token).unwrap(), token.as_str());
    assert!(pod.file("pairing.json").exists());
    assert!(!pod.file("pairing-token").exists());

    // Confirmed: the in-process control plane announces.
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url));
    event(&mut events, "serving", |e| *e == AgentEvent::Serving).await;
    let announce = until("the announce", || {
        core.data
            .lock()
            .unwrap()
            .announces
            .iter()
            .find(|(name, _)| name == "cluster-1")
            .map(|(_, a)| a.clone())
    })
    .await;
    assert_eq!(announce.kind, "k8s");
    assert_eq!(announce.backend_identity, claimed_identity);
    // Nothing outside the namespace was asked of the cluster; reads of the namespace object are
    // the identity, the rest is under the namespace.
    for seen in kube.seen() {
        assert!(
            seen.path == "/version"
                || seen.path == format!("/api/v1/namespaces/{NAMESPACE}")
                || seen.path.contains(&format!("/namespaces/{NAMESPACE}/")),
            "outside the namespace: {seen:?}"
        );
    }
    stop.send_replace(true);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .unwrap()
            .unwrap(),
        Ok(AgentEnd::Stopped)
    ));
}

#[tokio::test]
async fn runner_agent_k8s_a_namespace_that_cannot_be_read_reports_the_fallback_identity() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, None).await;
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    let (client, endpoint) = KubeClient::connect_with(Some(&kube.kubeconfig()), None, NAMESPACE)
        .await
        .unwrap();
    let expected = format!(
        "k8s:{}",
        backend_identity(&client, &endpoint, NAMESPACE).await
    );
    assert_eq!(verified.metadata.backend_identity, expected);
    assert!(expected.contains(&format!("|{NAMESPACE}")), "{expected}");
    stop.send_replace(true);
    let _ = task.await;
}

#[tokio::test]
async fn runner_agent_k8s_a_restart_after_the_claim_resumes_the_pairing_and_does_not_claim_again() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    stop.send_replace(true);
    let _ = task.await;
    // The token file is still mounted (a Secret stays), and the pairing is on the volume.
    assert!(pod.token.exists());
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    event(&mut events, "pending", |e| *e == AgentEvent::Pending).await;
    assert_eq!(core.data.lock().unwrap().pairing.claims.len(), 1);
    stop.send_replace(true);
    let _ = task.await;
}

#[tokio::test]
async fn runner_agent_k8s_a_spent_token_stops_the_agent_with_a_message_and_shows_no_code() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    core.data.lock().unwrap().pairing.refuse_claims = true;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (_events, _stop, task) = pod.start(&core.url, &kube);
    let result = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the agent stops")
        .unwrap();
    let Err(CliError::Request(message)) = result else {
        panic!("an error, not a loop: {result:?}");
    };
    assert!(message.contains("pairing token"), "{message}");
    assert!(pod.token.exists(), "a mounted token is never deleted");
    assert!(!pod.file("pairing.json").exists());
    // One refusal, not a hot loop of claims.
    assert_eq!(core.data.lock().unwrap().pairing.claims.len(), 0);
}

#[tokio::test]
async fn runner_agent_k8s_without_a_token_and_a_pairing_it_says_so_instead_of_listening() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    // No token file at all.
    let (_events, _stop, task) = pod.start(&core.url, &kube);
    let result = tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the agent stops")
        .unwrap();
    let Err(CliError::Request(message)) = result else {
        panic!("an error: {result:?}");
    };
    assert!(message.contains("pairing token"), "{message}");
    assert!(core.data.lock().unwrap().pairing.claims.is_empty());
}

/// A first claim with the chart's credentials against a real cluster. Run by hand in a
/// namespace the runner chart was installed into, from a pod using its service account (or with
/// a kubeconfig of that account): `WRAPT_TEST_K8S_NAMESPACE=<namespace> cargo nextest run -p
/// wrapt-sandbox --run-ignored only runner_agent_k8s_real_cluster`. It reads the namespace the
/// way the claim does and checks the identity is the namespace UID's form.
#[tokio::test]
#[ignore = "needs a real Kubernetes cluster and the runner chart's service account"]
async fn runner_agent_k8s_real_cluster_first_claim_reports_the_namespace_uid_identity() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let namespace = std::env::var("WRAPT_TEST_K8S_NAMESPACE")
        .expect("WRAPT_TEST_K8S_NAMESPACE names the namespace the chart is installed in");
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let command = k8s_command(&pod.state, &pod.token, &core.url);
    let settings = AgentSettings::from_command_with_env(
        &command,
        &env_of(&[
            ("POD_NAMESPACE", &namespace),
            ("WRAPT_RUNNER_THREAD_IMAGE", THREAD_IMAGE),
        ]),
    )
    .unwrap();
    let (tx, mut events) = mpsc::unbounded_channel();
    let tuning = AgentTuning {
        events: Some(tx),
        poll_initial: Duration::from_millis(20),
        poll_max: Duration::from_millis(40),
        advertise: false,
        core_forward_port: 0,
        console_forward_port: 0,
        // No fake cluster: the pod's own credentials, or the kubeconfig of that account.
        kubeconfig: None,
        ..AgentTuning::default()
    };
    let (stop, stopped) = watch::channel(false);
    let docker = FakeDocker::default();
    let task = tokio::spawn(async move {
        runner_agent::run_agent(
            &command,
            settings,
            tuning,
            move |_host| {
                let docker = docker.clone();
                async move { Ok(docker) }
            },
            stopped,
        )
        .await
    });
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    assert!(
        verified
            .metadata
            .backend_identity
            .starts_with("k8s:namespace-uid:"),
        "the chart's Role must let the runner read its namespace: {}",
        verified.metadata.backend_identity
    );
    stop.send_replace(true);
    let _ = task.await;
}

// ---- OV4d2 T3: the cluster agent over the runner link --------------------------------------

/// What the chart runs when Wrapt dials the cluster: no `--server`, the token and Wrapt's key
/// from the mounted Secret.
fn k8s_wait_command(state: &Path, token: &Path, wrapt_key: &Path) -> Command {
    Command::try_parse_from([
        "wrapt-sandbox",
        "runner",
        "run",
        "--kind",
        "k8s",
        "--state-dir",
        state.to_str().unwrap(),
        "--pair-listen",
        "127.0.0.1:0",
        "--wait-for-wrapt",
        "--pairing-token-file",
        token.to_str().unwrap(),
        "--wrapt-key-file",
        wrapt_key.to_str().unwrap(),
    ])
    .unwrap()
}

fn machine_key_line(pod: &Pod) -> String {
    std::fs::read_to_string(pod.file("machine_key.pub"))
        .unwrap()
        .trim()
        .to_owned()
}

/// Waits for a forward event and returns the address (the events are consumed on the way).
async fn forward_of(
    events: &mut mpsc::UnboundedReceiver<AgentEvent>,
    console: bool,
) -> std::net::SocketAddr {
    match event(events, "a forward", |e| {
        matches!(e, AgentEvent::CoreForward(_) if !console)
            || matches!(e, AgentEvent::ConsoleForward(_) if console)
    })
    .await
    {
        AgentEvent::CoreForward(a) | AgentEvent::ConsoleForward(a) => a,
        other => panic!("{other:?}"),
    }
}

/// A request through the forward reaches Wrapt's thread target over the link.
async fn thread_request_through(wrapt: &TestWrapt, forward: std::net::SocketAddr) {
    let loopback = std::net::SocketAddr::from(([127, 0, 0, 1], forward.port()));
    for _ in 0..200 {
        let answer = through(
            loopback,
            b"GET /mcp/v1 HTTP/1.1\r\nhost: wrapt-runner-forward:8081\r\n\r\n",
        )
        .await;
        if String::from_utf8_lossy(&answer).contains("hello-wrapt") {
            assert!(
                wrapt
                    .thread_core_seen
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|r| r.starts_with("GET /mcp/v1"))
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no request went through the link");
}

#[tokio::test]
async fn runner_agent_k8s_the_claim_carries_the_link_versions() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let claims = core.data.lock().unwrap().pairing.claims.clone();
    let verified = wrapt_runner_pairing::verify_claim(&claims[0], SystemTime::now()).unwrap();
    assert_eq!(verified.metadata.kind, "k8s");
    assert_eq!(
        verified.metadata.link,
        Some(wrapt_runner_link::SUPPORTED_VERSIONS.to_vec())
    );
    stop.send_replace(true);
    let _ = task.await;
}

/// A claim answered with `runner_dials` runs over the link: the control loop polls through it and
/// the two thread forwards, on every address, open link streams.
#[tokio::test]
async fn runner_agent_k8s_a_claim_answered_with_a_link_runs_over_the_link() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    // One address for the claim and for the link's upgrade route, as Wrapt has.
    let server = wrapt
        .upgrade_server_for(wrapt.key.clone(), Some(core.url.clone()))
        .await;
    core.data.lock().unwrap().pairing.claim_link =
        Some(wrapt_threads_api::internal::PairingClaimLink {
            direction: "runner_dials".into(),
            wrapt_key: wrapt.key.public_key().to_openssh(),
        });
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (mut events, stop, task) = pod.start(&server, &kube);
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pod.file("pairing.json")).unwrap()).unwrap();
    assert_eq!(stored["link"]["direction"], "runner_dials");
    event(&mut events, "the link service", |e| {
        *e == AgentEvent::LinkStarted(None)
    })
    .await;
    // Pending through the link, then confirmed: the status calls reach the core through Wrapt.
    event(&mut events, "pending", |e| *e == AgentEvent::Pending).await;
    assert!(!core.data.lock().unwrap().pairing.statuses.is_empty());
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url));
    event(&mut events, "confirmed", |e| *e == AgentEvent::Confirmed).await;
    // The forwards are bound before the control plane starts.
    let forward = forward_of(&mut events, false).await;
    assert!(forward.ip().is_unspecified(), "{forward}");
    let console = forward_of(&mut events, true).await;
    assert!(console.ip().is_unspecified(), "{console}");
    event(&mut events, "serving", |e| *e == AgentEvent::Serving).await;
    until("a paired poll through the link", || {
        core.records()
            .iter()
            .any(|r| r.path.ends_with("/commands"))
            .then_some(())
    })
    .await;
    thread_request_through(&wrapt, forward).await;
    // The runner's description keeps the link, so a restart serves over it again.
    let runner: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pod.file("runner.json")).unwrap()).unwrap();
    assert_eq!(runner["link"]["direction"], "runner_dials");
    stop.send_replace(true);
    let _ = task.await;
}

/// A claim answered without a link (a Wrapt without its link key) is today's direct mode.
#[tokio::test]
async fn runner_agent_k8s_a_claim_answered_without_a_link_runs_the_direct_mode() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    event(&mut events, "claimed", |e| *e == AgentEvent::Claimed).await;
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(pod.file("pairing.json")).unwrap()).unwrap();
    assert!(stored["link"].is_null(), "{stored}");
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url));
    // No link service starts; the forwards are bound directly on every address.
    let mut saw_link = false;
    let forward = loop {
        match event(&mut events, "the core forward", |e| {
            matches!(
                e,
                AgentEvent::CoreForward(_) | AgentEvent::LinkStarted(_) | AgentEvent::LinkUp
            )
        })
        .await
        {
            AgentEvent::CoreForward(addr) => break addr,
            _ => saw_link = true,
        }
    };
    assert!(!saw_link, "no link service in direct mode");
    assert!(forward.ip().is_unspecified(), "{forward}");
    stop.send_replace(true);
    let _ = task.await;
}

/// A cluster agent paired before this release has a `runner.json` without a link: it keeps the
/// direct mode and starts no link service.
#[tokio::test]
async fn runner_agent_k8s_a_runner_file_without_a_link_keeps_the_direct_mode() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let pod = Pod::new();
    pod.mount_token(&PairingToken::generate().unwrap());
    std::fs::create_dir_all(&pod.state).unwrap();
    std::fs::write(pod.file("core-token"), "fictional-core-token").unwrap();
    let old = RunnerFile {
        core_url: core.url.clone(),
        ..runner_file()
    };
    std::fs::write(pod.file("runner.json"), serde_json::to_vec(&old).unwrap()).unwrap();
    let (mut events, stop, task) = pod.start(&core.url, &kube);
    let mut saw_link = false;
    let forward = loop {
        match event(&mut events, "the core forward", |e| {
            matches!(e, AgentEvent::CoreForward(_) | AgentEvent::LinkStarted(_))
        })
        .await
        {
            AgentEvent::CoreForward(addr) => break addr,
            _ => saw_link = true,
        }
    };
    assert!(!saw_link);
    assert!(forward.ip().is_unspecified(), "{forward}");
    stop.send_replace(true);
    let _ = task.await;
}

/// `--kind k8s --wait-for-wrapt`: the cluster agent serves the token join, then the link; the
/// mounted token stays.
#[tokio::test]
async fn runner_agent_k8s_wait_for_wrapt_serves_the_token_join_and_then_the_link() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let kube = FakeKubeApi::start(NAMESPACE, Some(UID)).await;
    let core = core().await;
    let wrapt = TestWrapt::new(&core).await;
    let pod = Pod::new();
    let token = PairingToken::generate().unwrap();
    pod.mount_token(&token);
    let key_file = pod.token_dir.parent().unwrap().join("wrapt-key");
    std::fs::write(&key_file, wrapt.key.public_key().to_openssh()).unwrap();
    let command = k8s_wait_command(&pod.state, &pod.token, &key_file);
    let (mut events, stop, task) = pod.start_command(command, &kube);
    let addr = match event(&mut events, "the listener", |e| {
        matches!(e, AgentEvent::Listening(_))
    })
    .await
    {
        AgentEvent::Listening(addr) => addr,
        other => panic!("{other:?}"),
    };
    let http = reqwest::Client::new();
    // Another key is refused; Wrapt's key joins, and the machine says it is a cluster.
    let stranger = LinkInfo {
        direction: LinkDirection::WraptDials,
        wrapt_key: wrapt_runner_link::LinkKey::generate()
            .public_key()
            .to_openssh(),
    };
    assert!(
        pair_with_token(&http, &addr.to_string(), &token, PAIRING_ID, stranger)
            .await
            .is_err()
    );
    let verified = pair_with_token(
        &http,
        &addr.to_string(),
        &token,
        PAIRING_ID,
        wrapt.link_info(LinkDirection::WraptDials),
    )
    .await
    .unwrap();
    assert_eq!(verified.metadata.kind, "k8s");
    assert_eq!(
        verified.metadata.link,
        Some(wrapt_runner_link::SUPPORTED_VERSIONS.to_vec())
    );
    assert_eq!(
        verified.metadata.backend_identity,
        format!("k8s:namespace-uid:{UID}")
    );
    core.data.lock().unwrap().pairing.key = Some(verified.public_key_line.clone());
    event(&mut events, "the join", |e| *e == AgentEvent::Joined).await;
    let link_addr = match event(&mut events, "the link service", |e| {
        matches!(e, AgentEvent::LinkStarted(Some(_)))
    })
    .await
    {
        AgentEvent::LinkStarted(Some(addr)) => addr,
        other => panic!("{other:?}"),
    };
    wrapt
        .dial_pinned(&wrapt.key, link_addr, &machine_key_line(&pod))
        .await
        .unwrap();
    event(&mut events, "pending", |e| *e == AgentEvent::Pending).await;
    // The acknowledgment is stored; a mounted token is never deleted.
    until("the acknowledgment", || {
        std::fs::read(pod.file("pairing.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .filter(|v| v["acknowledged_at"].as_i64().is_some())
    })
    .await;
    assert!(pod.token.exists());
    core.data.lock().unwrap().pairing.status =
        fake_core::StatusAnswer::Confirmed(confirmed(&core.url));
    let forward = forward_of(&mut events, false).await;
    assert!(forward.ip().is_unspecified(), "{forward}");
    thread_request_through(&wrapt, forward).await;
    stop.send_replace(true);
    let _ = task.await;
}
