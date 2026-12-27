//! The conformance suite through the protocol: the fake as a real child process, and in-process
//! variants that break one thing at a time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use common::*;
use wrapt_runner_api::{
    ConformanceProbes, FileTree, GuestLink, GuestSession, Runner, protocol::InitializeParams,
    provider::*,
};
use wrapt_runner_sdk::{
    FakeProvider, FakeState,
    contract::{self, CaseOutcome, run_suite},
    host::{HostConfig, ProcessRunner},
    process_wrapt::ProcessWrapt,
    provider_contract_tests,
    serve::{ServeOptions, serve_io},
};

fn fake_config() -> HostConfig {
    HostConfig::new(env!("CARGO_BIN_EXE_wrapt-fake-runner"))
        .request_timeout(Duration::from_secs(30))
}

provider_contract_tests!(ProcessWrapt::spawn(fake_config()).await?);

#[tokio::test]
async fn the_fake_as_a_child_process_passes_the_whole_suite() {
    let wrapt = ProcessWrapt::spawn(fake_config()).await.unwrap();
    let report = run_suite(&wrapt).await;
    assert!(report.cases().len() >= 19);
    assert_eq!(report.failed(), 0, "{}", report.to_text());
    assert_eq!(report.not_run(), 0, "{}", report.to_text());
    assert!(report.is_success());
    assert_eq!(report.exit_code(), 0);
    assert!(report.to_text().contains("PASS"));
    let json = report.to_json();
    assert_eq!(json["result"], "pass");
    assert_eq!(
        json["cases"].as_array().unwrap().len(),
        report.cases().len()
    );
}

#[tokio::test]
async fn the_child_environment_is_cleared() {
    let out = std::env::temp_dir().join(format!("wp-env-{}.txt", std::process::id()));
    let config = HostConfig::new("/bin/sh")
        .args(["-c", "/usr/bin/env > \"$0\"", out.to_str().unwrap()])
        .env("WP_TEST_VISIBLE", "1")
        .request_timeout(Duration::from_secs(5));
    // The script never speaks the protocol, so starting fails; the dump is what matters.
    let started = ProcessRunner::spawn(config).await;
    assert!(started.is_err());
    let dump = std::fs::read_to_string(&out).unwrap();
    let _ = std::fs::remove_file(&out);
    assert!(
        dump.lines().any(|line| line == "WP_TEST_VISIBLE=1"),
        "{dump}"
    );
    for forbidden in ["CARGO", "NEXTEST", "HOME=", "USER=", "RUST"] {
        assert!(
            !dump.lines().any(|line| line.starts_with(forbidden)),
            "{forbidden} leaked into the child environment:\n{dump}"
        );
    }
}

#[tokio::test]
async fn a_missing_binary_is_plane_unavailable() {
    let result = ProcessRunner::spawn(HostConfig::new("/nonexistent/wrapt-runner")).await;
    assert!(matches!(result, Err(SandboxError::PlaneUnavailable(_))));
}

#[tokio::test]
async fn a_child_that_exits_early_reports_its_stderr_tail() {
    let config = HostConfig::new("/bin/sh")
        .args(["-c", "echo 'fictional diagnostic' >&2; exit 3"])
        .request_timeout(Duration::from_secs(5));
    match ProcessRunner::spawn(config).await {
        Err(SandboxError::PlaneUnavailable(text)) => {
            assert!(text.contains("fictional diagnostic"), "{text}");
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
}

/// The fake behind a wrapper that can hide its probes, count restore calls and fail a probe.
struct Wrap {
    inner: FakeProvider,
    probes: bool,
    restores: Arc<AtomicU32>,
    fail_writes: bool,
}

#[async_trait::async_trait]
impl SandboxProvider for Wrap {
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

#[async_trait::async_trait]
impl GuestLink for Wrap {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        self.inner.open(machine).await
    }
}

#[async_trait::async_trait]
impl ConformanceProbes for Wrap {
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        if self.fail_writes {
            return Err(SandboxError::Backend("injected probe failure".into()));
        }
        ConformanceProbes::write_data_file(&self.inner, machine, rel_path, bytes).await
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        ConformanceProbes::read_data_file(&self.inner, machine, rel_path).await
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        ConformanceProbes::read_runtime_file(&self.inner, machine, path).await
    }
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        ConformanceProbes::workspace_files(&self.inner, ws).await
    }
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        ConformanceProbes::snapshot_files(&self.inner, snap).await
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        ConformanceProbes::publish_channel_image(&self.inner, channel).await
    }
    async fn restore_channel_images(&self) -> Result<(), SandboxError> {
        self.restores.fetch_add(1, Ordering::SeqCst);
        ConformanceProbes::restore_channel_images(&self.inner).await
    }
}

impl Runner for Wrap {
    fn probes(&self) -> Option<&dyn ConformanceProbes> {
        self.probes.then_some(self as &dyn ConformanceProbes)
    }
}

struct Variant {
    probes: bool,
    instance_local: bool,
    fail_writes: bool,
}

/// Serves a `Wrap` in-process and returns its wrapt plus the restore counter.
async fn wrapt(variant: Variant) -> (ProcessWrapt, Arc<AtomicU32>) {
    let restores = Arc::new(AtomicU32::new(0));
    let counter = Arc::clone(&restores);
    let shared = FakeProvider::default();
    let factory = move |_: &InitializeParams| {
        Ok(Wrap {
            inner: if variant.instance_local {
                FakeProvider::default()
            } else {
                shared.clone()
            },
            probes: variant.probes,
            restores: Arc::clone(&counter),
            fail_writes: variant.fail_writes,
        })
    };
    let (raw, (reader, writer)) = pair();
    tokio::spawn(serve_io(factory, reader, writer, ServeOptions::default()));
    let Raw {
        reader: host_reader,
        writer: host_writer,
        ..
    } = raw;
    let runner = ProcessRunner::connect_io(
        host_reader,
        host_writer,
        HostConfig::new("in-process")
            .conformance(true)
            .request_timeout(Duration::from_secs(10)),
    )
    .await
    .unwrap();
    (ProcessWrapt::new(runner), restores)
}

fn outcomes(report: &contract::Report) -> HashMap<&'static str, &CaseOutcome> {
    report
        .cases()
        .iter()
        .map(|c| (c.name, &c.outcome))
        .collect()
}

#[tokio::test]
async fn a_runner_without_probes_is_incomplete_not_passing() {
    let (wrapt, _) = wrapt(Variant {
        probes: false,
        instance_local: false,
        fail_writes: false,
    })
    .await;
    let report = run_suite(&wrapt).await;
    assert_eq!(report.failed(), 0, "{}", report.to_text());
    assert!(report.not_run() > 0, "{}", report.to_text());
    assert!(report.is_incomplete());
    assert!(!report.is_success());
    assert_eq!(report.exit_code(), 2);
    assert_eq!(report.to_json()["result"], "incomplete");
    let outcomes = outcomes(&report);
    assert!(matches!(
        outcomes["data_survives_suspend"],
        CaseOutcome::NotRun(_)
    ));
    // Cases that need no probe still run and pass.
    assert!(matches!(
        outcomes["capabilities_are_coherent"],
        CaseOutcome::Pass
    ));
}

#[tokio::test]
async fn instance_local_state_fails_the_fresh_instance_cases() {
    let (wrapt, _) = wrapt(Variant {
        probes: true,
        instance_local: true,
        fail_writes: false,
    })
    .await;
    let report = run_suite(&wrapt).await;
    let outcomes = outcomes(&report);
    // Resources that must outlive an instance are gone in the fresh one.
    for case in [
        "resume_retains_launch_settings",
        "inventory_retains_ownership",
    ] {
        assert!(
            matches!(outcomes[case], CaseOutcome::Fail(_)),
            "{case}: {}",
            report.to_text()
        );
    }
    assert_eq!(report.exit_code(), 1);
    assert_eq!(report.to_json()["result"], "failed");
}

#[tokio::test]
async fn channel_images_are_restored_after_a_passing_and_a_failing_case() {
    let (wrapt, restores) = wrapt(Variant {
        probes: true,
        instance_local: false,
        fail_writes: true,
    })
    .await;
    contract::capabilities_are_coherent(&wrapt).await.unwrap();
    assert_eq!(restores.load(Ordering::SeqCst), 1);
    let failed = contract::data_survives_suspend(&wrapt).await;
    assert!(failed.is_err());
    assert_eq!(restores.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_declared_absent_feature_is_skipped_with_its_reason() {
    // The fake declares snapshots and runtime files; a skip needs a runner that does not.
    let report = contract::Report::from_cases(vec![
        contract::CaseResult::new("a", CaseOutcome::Pass),
        contract::CaseResult::new("b", CaseOutcome::Skipped("snapshots: false".into())),
    ]);
    assert!(report.is_success());
    assert_eq!(report.skipped(), 1);
    assert!(report.to_text().contains("SKIP"));
    assert_eq!(report.to_json()["cases"][1]["outcome"], "skipped");
    assert_eq!(report.to_json()["cases"][1]["detail"], "snapshots: false");
}

#[tokio::test]
async fn cleanup_deletes_only_what_this_wrapt_created() {
    let state = Arc::new(FakeState::default());
    let seeded = FakeProvider::with_state(Arc::clone(&state));
    let other = seeded.claim(&claim_req("unrelated")).await.unwrap();
    let other_ws = seeded
        .create_workspace(&workspace_req("unrelated", &other))
        .await
        .unwrap();
    let other_snap = seeded
        .snapshot(&other_ws.id, &"unrelated-snap".parse().unwrap())
        .await
        .unwrap();

    let factory_state = Arc::clone(&state);
    let factory =
        move |_: &InitializeParams| Ok(FakeProvider::with_state(Arc::clone(&factory_state)));
    let (raw, (reader, writer)) = pair();
    tokio::spawn(serve_io(factory, reader, writer, ServeOptions::default()));
    let Raw {
        reader: host_reader,
        writer: host_writer,
        ..
    } = raw;
    let runner = ProcessRunner::connect_io(
        host_reader,
        host_writer,
        HostConfig::new("in-process")
            .conformance(true)
            .request_timeout(Duration::from_secs(10)),
    )
    .await
    .unwrap();
    let wrapt = ProcessWrapt::new(runner);

    contract::data_survives_suspend(&wrapt).await.unwrap();

    let inventory = seeded.inventory().await.unwrap();
    assert!(
        inventory.machines.iter().any(|m| m.id == other.id),
        "the unrelated machine was terminated"
    );
    assert!(
        inventory.workspaces.iter().any(|w| w.id == other_ws.id),
        "the unrelated workspace was deleted"
    );
    assert!(
        inventory.snapshots.iter().any(|s| s.id == other_snap),
        "the unrelated snapshot was deleted"
    );
    assert_eq!(inventory.machines.len(), 1);
    assert_eq!(inventory.workspaces.len(), 1);
    assert_eq!(inventory.snapshots.len(), 1);
}
