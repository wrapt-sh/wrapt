//! `wrapt-sandbox runner test` and `runner doctor` (OS4b-3 T1): the controller-side checks
//! of a runner profile, driven with the fake provider, a failing wrapper and a fake machine.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use clap::{CommandFactory, FromArgMatches};
use secrecy::SecretString;
use serde_json::{Value, json};
use wrapt_sandbox::{
    cli::{Command, Scope, build_profile},
    provider::*,
    runner::{
        Profile, SecretResolver,
        check::{
            DoctorInput, HostCheck, PrereqProbe, ProfileSetup, Setup, StepStatus, TestOptions,
            TestReport, doctor_prerequisites, test_profile,
        },
    },
    testing::{FakeProvider, fake_docker::FakeDocker},
};
use wrapt_threads_api::internal::RunnerProfileView;

/// A provider that wraps the fake one and breaks one thing.
#[derive(Clone, Default)]
struct Flaky {
    inner: FakeProvider,
    fail_inventory: bool,
    fail_attach: bool,
    /// `delete_workspace` answers Ok but leaves the workspace behind.
    keep_workspace: bool,
}

#[async_trait::async_trait]
impl SandboxProvider for Flaky {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.inner.claim(req).await
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.inner.create_workspace(req).await
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        if self.fail_attach {
            return Err(SandboxError::Backend("attach broke".into()));
        }
        self.inner.attach(m, ws).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.inner.snapshot(ws, token).await
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        if self.keep_workspace {
            return Ok(());
        }
        self.inner.delete_workspace(ws).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        if self.fail_inventory {
            return Err(SandboxError::Backend("backend unreachable".into()));
        }
        self.inner.inventory().await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.inner.remove_runtime_files(m, paths).await
    }
}

fn profile_over(provider: Flaky, identity: &str) -> Profile {
    Profile::new(
        "team-docker",
        "docker",
        Arc::new(provider),
        Arc::new(FakeProvider::default()),
        identity,
    )
}

fn view(caps: &Capabilities, identity: Option<&str>, refs: &Value) -> RunnerProfileView {
    serde_json::from_value(json!({
        "name": "team-docker", "kind": "docker", "config": {}, "secret_refs": refs,
        "capabilities": serde_json::to_value(caps).unwrap(),
        "backend_identity": identity, "enabled": true, "implicit": false,
        "cross_thread": "isolated", "version": 1
    }))
    .unwrap()
}

fn resolver(vars: &[(&str, &str)]) -> SecretResolver {
    let vars: BTreeMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    SecretResolver::new(None).with_env(move |name| vars.get(name).cloned())
}

fn step<'a>(report: &'a TestReport, id: &str) -> &'a wrapt_sandbox::runner::check::Step {
    report
        .steps
        .iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("no step {id}"))
}

async fn run(provider: Flaky, view: &RunnerProfileView, lifecycle: bool) -> TestReport {
    let profile = profile_over(provider, "docker:fake-daemon");
    test_profile(
        &profile,
        Some(view),
        &resolver(&[]),
        &TestOptions {
            lifecycle,
            ..TestOptions::default()
        },
    )
    .await
}

#[tokio::test]
async fn a_healthy_profile_passes_every_step_and_summarises_the_capabilities() {
    let provider = Flaky::default();
    let caps = provider.capabilities();
    let view = view(&caps, Some("docker:fake-daemon"), &json!({}));
    let report = run(provider, &view, false).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    for id in ["resolve", "reach", "identity", "capabilities"] {
        assert_eq!(step(&report, id).status, StepStatus::Ok, "{id}");
    }
    // Without the flag nothing is created.
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Skipped);
    let text = report.to_text();
    assert!(text.contains("isolation"), "{text}");
    assert!(text.contains("persistence"), "{text}");
}

#[tokio::test]
async fn an_unreachable_backend_fails_reach_and_exits_one_with_a_hint() {
    let provider = Flaky {
        fail_inventory: true,
        ..Flaky::default()
    };
    let view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({}),
    );
    let report = run(provider, &view, false).await;
    assert_eq!(report.exit_code(), 1);
    let reach = step(&report, "reach");
    assert_eq!(reach.status, StepStatus::Fail);
    assert!(reach.hint.as_deref().is_some_and(|h| !h.is_empty()));
    assert_eq!(
        reach.detail.matches(". ").count(),
        0,
        "one sentence: {}",
        reach.detail
    );
}

#[tokio::test]
async fn another_backend_identity_fails_the_identity_step() {
    let provider = Flaky::default();
    let view = view(
        &provider.capabilities(),
        Some("docker:some-other-daemon"),
        &json!({}),
    );
    let report = run(provider, &view, false).await;
    let identity = step(&report, "identity");
    assert_eq!(identity.status, StepStatus::Fail);
    assert!(identity.detail.contains("docker:some-other-daemon"));
    assert!(identity.detail.contains("docker:fake-daemon"));
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn an_unrecorded_identity_is_not_a_failure() {
    let provider = Flaky::default();
    let view = view(&provider.capabilities(), None, &json!({}));
    let report = run(provider, &view, false).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    assert_eq!(step(&report, "identity").status, StepStatus::Skipped);
}

#[tokio::test]
async fn capability_drift_names_the_differing_field() {
    let provider = Flaky::default();
    let mut announced = serde_json::to_value(provider.capabilities()).unwrap();
    announced["snapshots"] = json!(!announced["snapshots"].as_bool().unwrap());
    let mut view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({}),
    );
    view.capabilities = announced;
    let report = run(provider, &view, false).await;
    let caps = step(&report, "capabilities");
    assert_eq!(caps.status, StepStatus::Fail);
    assert!(caps.detail.contains("snapshots"), "{}", caps.detail);
    assert!(!caps.detail.contains("isolation"), "{}", caps.detail);
}

#[tokio::test]
async fn an_unresolvable_reference_fails_resolve_naming_only_the_reference() {
    let provider = Flaky::default();
    let view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({"host": "env:TEAM_DOCKER_HOST_MISSING", "token": "env:TEAM_TOKEN"}),
    );
    let profile = profile_over(provider, "docker:fake-daemon");
    let report = test_profile(
        &profile,
        Some(&view),
        &resolver(&[("TEAM_TOKEN", "super-secret-value-123")]),
        &TestOptions::default(),
    )
    .await;
    let resolve = step(&report, "resolve");
    assert_eq!(resolve.status, StepStatus::Fail);
    assert!(resolve.detail.contains("env:TEAM_DOCKER_HOST_MISSING"));
    assert!(resolve.hint.is_some());
    assert_eq!(report.exit_code(), 1);
    // Secrets are never printed, in any rendering.
    let all = format!("{}{}", report.to_text(), report.to_json());
    assert!(!all.contains("super-secret-value-123"), "{all}");
}

#[tokio::test]
async fn the_lifecycle_probe_passes_on_the_fake_and_leaves_nothing_behind() {
    let provider = Flaky::default();
    let view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({}),
    );
    let report = run(provider.clone(), &view, true).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Ok);
    assert_eq!(step(&report, "cleanup").status, StepStatus::Ok);
    let inventory = provider.inner.inventory().await.unwrap();
    assert!(inventory.machines.is_empty() && inventory.workspaces.is_empty());
}

#[tokio::test]
async fn a_failure_in_attach_still_terminates_and_deletes() {
    let provider = Flaky {
        fail_attach: true,
        ..Flaky::default()
    };
    let view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({}),
    );
    let report = run(provider.clone(), &view, true).await;
    let lifecycle = step(&report, "lifecycle");
    assert_eq!(lifecycle.status, StepStatus::Fail);
    assert!(lifecycle.detail.contains("attach"), "{}", lifecycle.detail);
    assert_eq!(report.exit_code(), 1);
    let inventory = provider.inner.inventory().await.unwrap();
    assert!(
        inventory.machines.is_empty() && inventory.workspaces.is_empty(),
        "the probe cleaned up after itself"
    );
    assert_eq!(step(&report, "cleanup").status, StepStatus::Ok);
}

#[tokio::test]
async fn a_leftover_resource_fails_the_cleanup_step() {
    let provider = Flaky {
        keep_workspace: true,
        ..Flaky::default()
    };
    let view = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({}),
    );
    let report = run(provider, &view, true).await;
    let cleanup = step(&report, "cleanup");
    assert_eq!(cleanup.status, StepStatus::Fail);
    assert!(cleanup.hint.is_some());
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn the_json_report_has_a_stable_shape() {
    let report = TestReport::new("team-docker", "docker");
    let v = report.to_json();
    assert_eq!(v["profile"], "team-docker");
    assert_eq!(v["kind"], "docker");
    assert_eq!(v["ok"], true);
    assert!(v["steps"].is_array());
    assert!(v["summary"].is_object());
}

fn parse(args: &[&str]) -> Command {
    let mut parser = Command::command();
    for name in [
        "docker_host",
        "image_repository",
        "domain",
        "core_url",
        "plane",
    ] {
        parser = parser.mut_arg(name, |arg| arg.env(None::<&str>));
    }
    let mut argv = vec!["wrapt-sandbox"];
    argv.extend_from_slice(args);
    Command::from_arg_matches(&parser.try_get_matches_from(argv).unwrap()).unwrap()
}

#[test]
fn the_runner_subcommands_parse_and_host_doctor_still_does() {
    let test = parse(&[
        "--docker-host",
        "unix:///tmp/x.sock",
        "runner",
        "test",
        "team-docker",
        "--json",
        "--lifecycle",
    ]);
    assert!(matches!(test.command, Scope::Runner { .. }));
    test.validate().unwrap();
    let doctor = parse(&[
        "runner",
        "doctor",
        "--json",
        "--config",
        "/tmp/selfhost.example.toml",
        "--runner",
        "a",
    ]);
    assert!(matches!(doctor.command, Scope::Runner { .. }));
    doctor.validate().unwrap();
    let host = parse(&["host", "doctor", "--json"]);
    assert!(matches!(host.command, Scope::Host { .. }));
}

#[tokio::test]
async fn the_implicit_default_docker_profile_is_built_from_the_flags() {
    let cmd = parse(&[
        "--docker-host",
        "unix:///tmp/x.sock",
        "runner",
        "test",
        "default",
    ]);
    let docker = FakeDocker::default();
    let (profile, _time) = build_profile(&cmd, "default", None, &resolver(&[]), None, |_host| {
        let docker = docker.clone();
        async move { Ok(docker) }
    })
    .await
    .unwrap();
    assert_eq!(profile.name, "default");
    assert_eq!(profile.kind, "docker");
    assert!(profile.backend_identity.starts_with("docker:"));
}

#[test]
fn the_implicit_default_k8s_profile_reads_the_k8s_flags_in_the_runner_scope() {
    let cmd = parse(&[
        "runner",
        "test",
        "default",
        "--provider",
        "k8s",
        "--k8s-image-stable",
        "registry.example/thread@sha256:abc",
        "--k8s-namespace",
        "threads-example",
    ]);
    cmd.validate().unwrap();
    let config = cmd.k8s_config().unwrap();
    assert_eq!(config.namespace, "threads-example");
}

// --- doctor ---

#[derive(Default)]
struct FakeEnv {
    vars: BTreeMap<String, String>,
    readable: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
    modes: BTreeMap<PathBuf, u32>,
    docker_up: bool,
}

#[async_trait::async_trait]
impl PrereqProbe for FakeEnv {
    fn env_var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }
    fn file_readable(&self, path: &Path) -> bool {
        self.readable.iter().any(|p| p == path)
    }
    fn is_dir(&self, path: &Path) -> bool {
        self.dirs.iter().any(|p| p == path)
    }
    fn mode(&self, path: &Path) -> Option<u32> {
        self.modes.get(path).copied()
    }
    async fn docker_answers(&self, _host: &SecretString) -> bool {
        self.docker_up
    }
}

fn docker_setup(name: &str) -> ProfileSetup {
    ProfileSetup {
        name: name.into(),
        kind: "docker".into(),
        refs: vec![],
        resolver: None,
        setup: Ok(Setup::Docker {
            host: SecretString::from("unix:///var/run/docker.sock".to_owned()),
        }),
    }
}

fn input(profiles: Vec<ProfileSetup>) -> DoctorInput {
    DoctorInput {
        token_file: Some(PathBuf::from("/etc/wrapt/core.token")),
        secrets_dir: None,
        profiles,
        host: HostCheck::Skipped("no host runner is configured".into()),
    }
}

fn good_env() -> FakeEnv {
    FakeEnv {
        readable: vec![PathBuf::from("/etc/wrapt/core.token")],
        docker_up: true,
        ..FakeEnv::default()
    }
}

fn failing(report: &wrapt_sandbox::runner::check::DoctorReport) -> Vec<(String, String)> {
    report
        .sections
        .iter()
        .flat_map(|s| {
            s.checks
                .iter()
                .filter(|c| c.status == StepStatus::Fail)
                .map(|c| (c.id.to_owned(), c.hint.clone().unwrap_or_default()))
        })
        .collect()
}

#[tokio::test]
async fn a_healthy_setup_passes_and_skips_what_does_not_apply() {
    let report =
        doctor_prerequisites(&good_env(), &resolver(&[]), &input(vec![docker_setup("a")])).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    let host = report.sections.iter().find(|s| s.id == "host").unwrap();
    assert_eq!(host.status, StepStatus::Skipped);
    // No file reference, so the secrets directory is not checked at all.
    assert!(
        !report.to_text().contains("secrets directory"),
        "{}",
        report.to_text()
    );
}

#[tokio::test]
async fn a_missing_core_token_file_is_one_failing_line_with_a_hint() {
    let env = FakeEnv {
        docker_up: true,
        ..FakeEnv::default()
    };
    let report = doctor_prerequisites(&env, &resolver(&[]), &input(vec![docker_setup("a")])).await;
    let failed = failing(&report);
    assert_eq!(failed.len(), 1, "{}", report.to_text());
    assert_eq!(failed[0].0, "core_token");
    assert!(!failed[0].1.is_empty());
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn the_core_token_may_come_from_the_environment() {
    let mut env = FakeEnv {
        docker_up: true,
        ..FakeEnv::default()
    };
    env.vars
        .insert("WRAPT_SANDBOX_CORE_TOKEN".into(), "x".into());
    let mut i = input(vec![docker_setup("a")]);
    i.token_file = None;
    let report = doctor_prerequisites(&env, &resolver(&[]), &i).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
}

#[tokio::test]
async fn a_loose_secrets_directory_fails_but_only_when_a_file_reference_exists() {
    let dir = PathBuf::from("/etc/wrapt/secrets");
    let mut env = good_env();
    env.dirs.push(dir.clone());
    env.modes.insert(dir.clone(), 0o777);
    let mut with_ref = docker_setup("a");
    with_ref.refs = vec!["file:docker-host".into()];
    let mut i = input(vec![with_ref]);
    i.secrets_dir = Some(dir.clone());
    let report = doctor_prerequisites(&env, &resolver(&[]), &i).await;
    let failed = failing(&report);
    assert!(
        failed.iter().any(|(id, _)| id == "secrets_dir"),
        "{}",
        report.to_text()
    );
    // Without a file reference the directory is not looked at.
    let mut j = input(vec![docker_setup("a")]);
    j.secrets_dir = Some(dir);
    let report = doctor_prerequisites(&env, &resolver(&[]), &j).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
}

#[tokio::test]
async fn an_unreachable_docker_daemon_is_one_failing_line() {
    let mut env = good_env();
    env.docker_up = false;
    let report = doctor_prerequisites(&env, &resolver(&[]), &input(vec![docker_setup("a")])).await;
    let failed = failing(&report);
    assert_eq!(failed.len(), 1, "{}", report.to_text());
    assert_eq!(failed[0].0, "docker");
    // The host string may be a secret and is never printed.
    assert!(!report.to_text().contains("docker.sock"));
}

fn k8s_setup(kubeconfig: Option<PathBuf>) -> ProfileSetup {
    k8s_setup_in(kubeconfig, None)
}

fn k8s_setup_in(kubeconfig: Option<PathBuf>, context: Option<&str>) -> ProfileSetup {
    ProfileSetup {
        name: "prod".into(),
        kind: "k8s".into(),
        refs: vec![],
        resolver: None,
        setup: Ok(Setup::K8s {
            namespace: "threads-example".into(),
            kubeconfig,
            kubeconfig_from_secret: false,
            context: context.map(str::to_owned),
        }),
    }
}

#[tokio::test]
async fn an_unreadable_kubeconfig_is_one_failing_line() {
    let report = doctor_prerequisites(
        &good_env(),
        &resolver(&[]),
        &input(vec![k8s_setup(Some(PathBuf::from(
            "/home/ci/kube.example",
        )))]),
    )
    .await;
    let failed = failing(&report);
    assert_eq!(failed.len(), 1, "{}", report.to_text());
    assert_eq!(failed[0].0, "kubeconfig");
}

#[tokio::test]
async fn a_k8s_profile_without_a_kubeconfig_needs_in_cluster_credentials() {
    let mut env = good_env();
    let report = doctor_prerequisites(&env, &resolver(&[]), &input(vec![k8s_setup(None)])).await;
    assert!(failing(&report).iter().any(|(id, _)| id == "kubeconfig"));
    env.vars
        .insert("KUBERNETES_SERVICE_HOST".into(), "10.0.0.1".into());
    env.readable.push(PathBuf::from(
        "/var/run/secrets/kubernetes.io/serviceaccount/token",
    ));
    let report = doctor_prerequisites(&env, &resolver(&[]), &input(vec![k8s_setup(None)])).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
}

#[tokio::test]
async fn an_unresolvable_reference_in_a_profile_fails_naming_the_reference() {
    let broken = ProfileSetup {
        name: "a".into(),
        kind: "docker".into(),
        refs: vec!["env:NOPE".into()],
        resolver: None,
        setup: Err("secret reference \"env:NOPE\" could not be resolved".into()),
    };
    let report = doctor_prerequisites(&good_env(), &resolver(&[]), &input(vec![broken])).await;
    assert!(report.to_text().contains("env:NOPE"));
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
async fn store_references_are_resolved_when_prefetched_and_failed_by_name_when_not() {
    let marker = "fictional-store-marker-0d4e";
    let provider = Flaky::default();
    let v = view(
        &provider.capabilities(),
        Some("docker:fake-daemon"),
        &json!({"repo_token": "store:gh"}),
    );
    // Prefetched: resolved, and the value is in no rendering.
    let fetched =
        SecretResolver::new(None).with_store_value("gh", SecretString::from(marker.to_owned()));
    let profile = profile_over(Flaky::default(), "docker:fake-daemon");
    let report = test_profile(&profile, Some(&v), &fetched, &TestOptions::default()).await;
    assert_eq!(step(&report, "resolve").status, StepStatus::Ok);
    let all = format!("{}{}", report.to_text(), report.to_json());
    assert!(!all.contains(marker), "{all}");
    // Not fetched: a failed step naming the reference only.
    let report = test_profile(&profile, Some(&v), &resolver(&[]), &TestOptions::default()).await;
    let resolve = step(&report, "resolve");
    assert_eq!(resolve.status, StepStatus::Fail);
    assert!(resolve.detail.contains("store:gh"));
    assert!(resolve.hint.as_deref().unwrap().contains("store:"));

    // The doctor: a profile's own prefetched resolver wins over the shared one.
    let mut with_value = docker_setup("a");
    with_value.refs = vec!["store:gh".into()];
    with_value.resolver = Some(fetched);
    let mut without = docker_setup("b");
    without.refs = vec!["store:gh".into()];
    let report = doctor_prerequisites(
        &good_env(),
        &resolver(&[]),
        &input(vec![with_value, without]),
    )
    .await;
    let text = report.to_text();
    assert!(!text.contains(marker) && !report.to_json().to_string().contains(marker));
    let failed = failing(&report);
    assert_eq!(failed.len(), 1, "{text}");
    assert_eq!(failed[0].0, "references");
    assert!(text.contains("store:gh"), "{text}");
}

#[tokio::test]
async fn the_json_shape_is_stable_and_a_skipped_host_does_not_fail_it() {
    let report =
        doctor_prerequisites(&good_env(), &resolver(&[]), &input(vec![docker_setup("a")])).await;
    let v = report.to_json();
    assert_eq!(v["ok"], true);
    let ids: Vec<&str> = v["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["control_plane", "profile:a", "host"]);
    assert_eq!(v["sections"][2]["status"], "skipped");
    assert!(v["sections"][0]["checks"][0]["id"].is_string());
}

// --- follow-ups: host lifecycle, probe recovery, shared kube credential source ---

/// A host-shaped profile: it carries a policy `context`, as the host runner's does.
struct NoopContext;

impl wrapt_sandbox::runner::CommandContext for NoopContext {
    fn prepare(&self, _command: &wrapt_threads_api::internal::SandboxCommand) {}
}

fn host_profile() -> Profile {
    Profile::new(
        "team-host",
        "host",
        Arc::new(FakeProvider::default()),
        Arc::new(FakeProvider::default()),
        "host:example",
    )
    .with_context(Arc::new(NoopContext))
}

#[tokio::test]
async fn a_host_profile_lifecycle_is_incomplete_not_a_pass() {
    let profile = host_profile();
    let view = view(&profile.capabilities(), None, &json!({}));
    let report = test_profile(
        &profile,
        Some(&view),
        &resolver(&[]),
        &TestOptions {
            lifecycle: true,
            ..TestOptions::default()
        },
    )
    .await;
    let lifecycle = step(&report, "lifecycle");
    assert_eq!(
        lifecycle.status,
        StepStatus::Incomplete,
        "{}",
        report.to_text()
    );
    assert_eq!(lifecycle.status.as_str(), "incomplete");
    assert!(
        lifecycle.detail.contains(
            "A host runner needs a bound thread and its policy context, so the lifecycle check was not run."
        ),
        "{}",
        lifecycle.detail
    );
    assert!(lifecycle.hint.as_deref().unwrap().contains("real thread"));
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    let text = report.to_text();
    assert!(!text.contains("the runner works"), "{text}");
    assert!(text.contains("incomplete"), "{text}");
    assert_eq!(report.to_json()["complete"], false);
}

#[tokio::test]
async fn a_host_profile_without_lifecycle_is_plainly_skipped() {
    let profile = host_profile();
    let view = view(&profile.capabilities(), None, &json!({}));
    let report = test_profile(
        &profile,
        Some(&view),
        &resolver(&[]),
        &TestOptions::default(),
    )
    .await;
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Skipped);
    assert!(report.to_text().contains("the runner works"));
}

#[derive(Clone, Copy)]
enum After {
    Error,
    Hang,
}

/// Creates the resource at the inner provider, then errors or never answers: what a real
/// backend does when the create worked and the following read broke or timed out.
#[derive(Clone)]
struct CreatesThenBreaks {
    inner: FakeProvider,
    claim: Option<After>,
    workspace: Option<After>,
}

async fn break_after(how: After) -> SandboxError {
    match how {
        After::Error => SandboxError::Backend("read after create broke".into()),
        After::Hang => {
            std::future::pending::<()>().await;
            unreachable!()
        }
    }
}

#[async_trait::async_trait]
impl SandboxProvider for CreatesThenBreaks {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let machine = self.inner.claim(req).await?;
        match self.claim {
            Some(how) => Err(break_after(how).await),
            None => Ok(machine),
        }
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let ws = self.inner.create_workspace(req).await?;
        match self.workspace {
            Some(how) => Err(break_after(how).await),
            None => Ok(ws),
        }
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.inner.attach(m, ws).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.inner.snapshot(ws, token).await
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.delete_workspace(ws).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.inner.inventory().await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.inner.remove_runtime_files(m, paths).await
    }
}

async fn probe_with(provider: CreatesThenBreaks) -> (TestReport, Inventory) {
    let profile = Profile::new(
        "team-docker",
        "docker",
        Arc::new(provider.clone()),
        Arc::new(FakeProvider::default()),
        "docker:fake-daemon",
    );
    let view = view(&profile.capabilities(), None, &json!({}));
    let report = test_profile(
        &profile,
        Some(&view),
        &resolver(&[]),
        &TestOptions {
            lifecycle: true,
            timeout: std::time::Duration::from_millis(300),
        },
    )
    .await;
    let inventory = provider.inner.inventory().await.unwrap();
    (report, inventory)
}

#[tokio::test]
async fn a_claim_that_succeeded_then_errored_is_recovered_from_the_inventory() {
    let (report, inventory) = probe_with(CreatesThenBreaks {
        inner: FakeProvider::default(),
        claim: Some(After::Error),
        workspace: None,
    })
    .await;
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Fail);
    assert!(inventory.machines.is_empty(), "the machine leaked");
    assert_eq!(
        step(&report, "cleanup").status,
        StepStatus::Ok,
        "{}",
        report.to_text()
    );
}

#[tokio::test]
async fn a_workspace_that_succeeded_then_errored_is_recovered_from_the_inventory() {
    let (report, inventory) = probe_with(CreatesThenBreaks {
        inner: FakeProvider::default(),
        claim: None,
        workspace: Some(After::Error),
    })
    .await;
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Fail);
    assert!(inventory.machines.is_empty() && inventory.workspaces.is_empty());
    assert_eq!(step(&report, "cleanup").status, StepStatus::Ok);
}

#[tokio::test]
async fn a_claim_that_timed_out_after_creating_is_recovered_from_the_inventory() {
    let (report, inventory) = probe_with(CreatesThenBreaks {
        inner: FakeProvider::default(),
        claim: Some(After::Hang),
        workspace: None,
    })
    .await;
    let lifecycle = step(&report, "lifecycle");
    assert_eq!(lifecycle.status, StepStatus::Fail);
    assert!(lifecycle.detail.contains("in time"), "{}", lifecycle.detail);
    assert!(inventory.machines.is_empty(), "the machine leaked");
    assert_eq!(step(&report, "cleanup").status, StepStatus::Ok);
}

#[tokio::test]
async fn a_workspace_that_timed_out_after_creating_is_recovered_from_the_inventory() {
    let (report, inventory) = probe_with(CreatesThenBreaks {
        inner: FakeProvider::default(),
        claim: None,
        workspace: Some(After::Hang),
    })
    .await;
    assert_eq!(step(&report, "lifecycle").status, StepStatus::Fail);
    assert!(inventory.machines.is_empty() && inventory.workspaces.is_empty());
    assert_eq!(step(&report, "cleanup").status, StepStatus::Ok);
}

fn kube_env(vars: &[(&str, &str)], readable: &[&str]) -> FakeEnv {
    FakeEnv {
        vars: vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        readable: [PathBuf::from("/etc/wrapt/core.token")]
            .into_iter()
            .chain(readable.iter().map(PathBuf::from))
            .collect(),
        docker_up: true,
        ..FakeEnv::default()
    }
}

async fn kube_doctor(
    env: &FakeEnv,
    context: Option<&str>,
) -> wrapt_sandbox::runner::check::DoctorReport {
    doctor_prerequisites(
        env,
        &resolver(&[]),
        &input(vec![k8s_setup_in(None, context)]),
    )
    .await
}

#[tokio::test]
async fn the_kubeconfig_environment_variable_satisfies_the_doctor() {
    let env = kube_env(
        &[("KUBECONFIG", "/home/ci/a.yaml:/home/ci/b.yaml")],
        &["/home/ci/b.yaml"],
    );
    let report = kube_doctor(&env, None).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    assert!(
        report.to_text().contains("KUBECONFIG"),
        "{}",
        report.to_text()
    );
}

#[tokio::test]
async fn the_default_local_kubeconfig_satisfies_the_doctor() {
    let env = kube_env(&[("HOME", "/home/ci")], &["/home/ci/.kube/config"]);
    let report = kube_doctor(&env, None).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
}

#[tokio::test]
async fn a_named_context_is_checked_against_a_kubeconfig_and_named_in_the_message() {
    let env = kube_env(&[("HOME", "/home/ci")], &["/home/ci/.kube/config"]);
    let report = kube_doctor(&env, Some("prod-east")).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
    assert!(
        report.to_text().contains("prod-east"),
        "{}",
        report.to_text()
    );
    // A context needs a kubeconfig; in-cluster credentials do not provide one.
    let in_cluster = kube_env(
        &[("KUBERNETES_SERVICE_HOST", "10.0.0.1")],
        &["/var/run/secrets/kubernetes.io/serviceaccount/token"],
    );
    let report = kube_doctor(&in_cluster, Some("prod-east")).await;
    assert_eq!(failing(&report).len(), 1, "{}", report.to_text());
}

#[tokio::test]
async fn in_cluster_credentials_still_satisfy_the_doctor() {
    let env = kube_env(
        &[("KUBERNETES_SERVICE_HOST", "10.0.0.1")],
        &["/var/run/secrets/kubernetes.io/serviceaccount/token"],
    );
    let report = kube_doctor(&env, None).await;
    assert_eq!(report.exit_code(), 0, "{}", report.to_text());
}

#[tokio::test]
async fn no_credential_source_at_all_is_one_failing_line() {
    let env = kube_env(
        &[("HOME", "/home/ci"), ("KUBECONFIG", "/home/ci/gone.yaml")],
        &[],
    );
    let report = kube_doctor(&env, None).await;
    let failed = failing(&report);
    assert_eq!(failed.len(), 1, "{}", report.to_text());
    assert_eq!(failed[0].0, "kubeconfig");
}

#[test]
fn the_controller_and_the_doctor_share_one_credential_source_rule() {
    use wrapt_sandbox::k8s::{KubeSource, kube_credential_source};
    let env = |name: &str| (name == "KUBECONFIG").then(|| "/k/one.yaml".to_owned());
    let exists = |p: &Path| p == Path::new("/k/one.yaml");
    assert_eq!(
        kube_credential_source(true, None, &env, None, &exists),
        KubeSource::Document
    );
    assert_eq!(
        kube_credential_source(false, None, &env, None, &exists),
        KubeSource::KubeconfigEnv(PathBuf::from("/k/one.yaml"))
    );
    assert_eq!(
        kube_credential_source(false, None, &|_| None, None, &|_| false),
        KubeSource::Missing
    );
}
