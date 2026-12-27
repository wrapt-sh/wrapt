#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Barrier;
use wrapt_sandbox::{
    local::{
        LocalConfig, LocalProvider,
        config::{PlaneContainer, PlaneRole},
        docker::*,
        guest::*,
    },
    provider::*,
    testing::fake_docker::{BootBehavior, DockerCall, ExtraLabelDocker, FakeDocker, HelperFailure},
};

fn claim(token: &str) -> ClaimRequest {
    ClaimRequest {
        token: token.parse().unwrap(),
        sandbox: "fictional-thread".parse().unwrap(),
        launch: LaunchSettings {
            size: Size::EightX32,
            channel: ImageChannel::Canary,
            thread: Some("TH-73".parse().unwrap()),
        },
        zone: None,
    }
}
fn workspace(token: &str) -> WorkspaceRequest {
    WorkspaceRequest {
        token: token.parse().unwrap(),
        sandbox: "fictional-thread".parse().unwrap(),
        size_gb: 60,
        zone: Zone::local(),
        launch: claim("unused").launch,
        from: None,
    }
}
async fn setup(config: LocalConfig) -> (LocalProvider<FakeDocker>, FakeDocker, Machine, Workspace) {
    let docker = FakeDocker::default();
    let p = LocalProvider::connect(config, docker.clone())
        .await
        .unwrap();
    let m = p.claim(&claim("machine")).await.unwrap();
    let ws = p.create_workspace(&workspace("workspace")).await.unwrap();
    (p, docker, m, ws)
}
fn blocked<T>(r: &Result<T, SandboxError>) -> bool {
    matches!(r, Err(SandboxError::Conflict(_) | SandboxError::Busy(_)))
}

#[tokio::test]
async fn delayed_restore_retry_preserves_work_done_after_the_first_restore() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    d.set_volume_file(ws.id.as_str(), "workspace/file", b"original")
        .await
        .unwrap();
    let snap = p
        .snapshot(&ws.id, &"snapshot".parse().unwrap())
        .await
        .unwrap();
    let q = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let mut req = workspace("restored");
    req.from = Some(snap.clone());
    let pause = d
        .pause_next_helper_create(&HelperOp::RestoreSnapshotToWorkspace {
            token: req.token.to_string(),
            from: snap.to_string(),
        })
        .await;
    let delayed = q.create_workspace(&req);
    let first = async {
        pause.wait_reached().await;
        let restored = p.create_workspace(&req).await.unwrap();
        p.attach(&m, &restored.id).await.unwrap();
        d.exec(
            m.id.as_str(),
            &GuestOp::WriteDataFile {
                rel: "workspace/file".into(),
            },
            Some(b"completed work"),
        )
        .await
        .unwrap();
        p.detach(&m, &restored.id).await.unwrap();
        pause.release();
        restored
    };
    let (delayed, first) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(delayed, first)
    })
    .await
    .unwrap();
    assert_eq!(delayed.unwrap(), first);
    assert_eq!(
        d.volume_files(first.id.as_str()).await.unwrap()["workspace/file"],
        b"completed work"
    );
    assert_eq!(d.max_running_mounts(first.id.as_str()).await, 1);
}

#[tokio::test]
async fn delayed_snapshot_retry_preserves_the_completed_snapshot() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    d.set_volume_file(ws.id.as_str(), "workspace/file", b"original")
        .await
        .unwrap();
    let token: ClientToken = "snapshot".parse().unwrap();
    let id = "harness-snap-snapshot";
    d.create_volume(
        id,
        &wrapt_sandbox::local::spec::snapshot_labels(&ws, &token),
    )
    .await
    .unwrap();
    let q = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let pause = d
        .pause_next_helper_create(&HelperOp::CopyWorkspaceToSnapshot {
            token: token.to_string(),
            source: ws.id.to_string(),
            created_at: d.info().await.unwrap().system_time,
        })
        .await;
    let delayed = q.snapshot(&ws.id, &token);
    let first = async {
        pause.wait_reached().await;
        let snap = p.snapshot(&ws.id, &token).await.unwrap();
        let completed = d.volume_files(id).await.unwrap();
        p.attach(&m, &ws.id).await.unwrap();
        d.exec(
            m.id.as_str(),
            &GuestOp::WriteDataFile {
                rel: "workspace/file".into(),
            },
            Some(b"later work"),
        )
        .await
        .unwrap();
        p.detach(&m, &ws.id).await.unwrap();
        pause.release();
        (snap, completed)
    };
    let (delayed, (first, completed)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(delayed, first)
        })
        .await
        .unwrap();
    assert_eq!(delayed.unwrap(), first);
    assert_eq!(d.volume_files(id).await.unwrap(), completed);
    assert_eq!(d.max_running_mounts(ws.id.as_str()).await, 1);
}

#[test]
fn copy_scripts_check_the_destination_token_before_destructive_steps() {
    for (op, marker, destructive) in [
        (
            HelperOp::RestoreSnapshotToWorkspace {
                token: "retry".into(),
                from: "harness-snap-source".into(),
            },
            "/ws/.harness-workspace.json",
            "find /ws",
        ),
        (
            HelperOp::CopyWorkspaceToSnapshot {
                token: "retry".into(),
                source: "harness-ws-source".into(),
                created_at: "2026-10-25T00:00:00Z".into(),
            },
            "/snap/snapshot.json",
            "find /snap",
        ),
    ] {
        let argv = op.argv();
        let script = &argv[2];
        let check = format!(
            "if [ -f {marker} ] && jq -e --arg token \"$2\" '.token == $token' {marker} >/dev/null 2>&1; then\n  exit 0\nfi"
        );
        let checked = script
            .find(&check)
            .expect("copy helper must skip a matching completion token");
        assert!(checked < script.find(destructive).unwrap());
        assert_eq!(argv[5], "retry");
    }
}

#[tokio::test]
async fn memory_cap_below_one_gib_is_rejected() {
    let result = LocalProvider::connect(
        LocalConfig {
            thread_memory_cap_mib: 512,
            ..LocalConfig::default()
        },
        FakeDocker::default(),
    )
    .await;
    assert!(
        matches!(result, Err(SandboxError::InvalidRequest(message)) if message.contains("1 GiB"))
    );
}

#[tokio::test]
async fn supported_memory_caps_are_honoured_and_limited_by_the_vm() {
    for (cap, expected) in [(1024, 1024), (8192, 3072)] {
        let d = FakeDocker::default();
        let mut info = d.info().await.unwrap();
        info.mem_total_bytes = 4 * 1024 * 1024 * 1024;
        d.set_info(info).await;
        let p = LocalProvider::connect(
            LocalConfig {
                thread_memory_cap_mib: cap,
                ..LocalConfig::default()
            },
            d,
        )
        .await
        .unwrap();
        assert_eq!(p.capabilities().max_limits.memory_mib, expected);
        assert_eq!(
            p.claim(&claim("memory-cap"))
                .await
                .unwrap()
                .limits
                .memory_mib,
            expected
        );
    }
}

async fn helper_reference_case(operation: &str, state: &str, daemon_time: &str, abandoned: bool) {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    let snap = p
        .snapshot(&ws.id, &"source-snapshot".parse().unwrap())
        .await
        .unwrap();
    let mut restore = workspace("restored");
    restore.from = Some(snap.clone());
    let referenced = if operation == "restore" {
        let id = "harness-ws-restored";
        d.create_volume(id, &wrapt_sandbox::local::spec::workspace_labels(&restore))
            .await
            .unwrap();
        id
    } else {
        ws.id.as_str()
    };
    // Deliberately far from the host clock: only the Docker daemon may decide age.
    let mut clock = d.info().await.unwrap();
    clock.system_time = "2099-01-01T00:00:00Z".into();
    d.set_info(clock.clone()).await;
    d.create_container(wrapt_sandbox::local::spec::helper_container(
        "leftover-helper".into(),
        "sha256:stable-v1".into(),
        &HelperOp::ReadSnapshotMarker,
        vec![
            VolumeMount {
                volume: referenced.into(),
                target: "/ws".into(),
                read_only: true,
            },
            VolumeMount {
                volume: snap.to_string(),
                target: "/snap".into(),
                read_only: true,
            },
        ],
    ))
    .await
    .unwrap();
    match state {
        "exited" => {
            d.start_container("leftover-helper").await.unwrap();
            assert_eq!(
                d.inspect_container("leftover-helper")
                    .await
                    .unwrap()
                    .unwrap()
                    .exit_code,
                Some(0)
            );
        }
        "running" => d.set_container_running("leftover-helper").await.unwrap(),
        "created" => assert_eq!(
            d.inspect_container("leftover-helper")
                .await
                .unwrap()
                .unwrap()
                .exit_code,
            None
        ),
        _ => panic!("unknown helper state"),
    }
    clock.system_time = daemon_time.into();
    d.set_info(clock).await;
    let q = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let result = match operation {
        "attach" => q.attach(&m, &ws.id).await.map(|_| ()),
        "snapshot" => q
            .snapshot(&ws.id, &"recovered-snapshot".parse().unwrap())
            .await
            .map(|_| ()),
        "restore" => q.create_workspace(&restore).await.map(|_| ()),
        "delete_workspace" => q.delete_workspace(&ws.id).await,
        "delete_snapshot" => q.delete_snapshot(&snap).await,
        _ => panic!("unknown reference operation"),
    };
    if abandoned {
        assert!(
            result.is_ok(),
            "{operation} with {state} helper: {result:?}"
        );
        assert!(
            d.inspect_container("leftover-helper")
                .await
                .unwrap()
                .is_none()
        );
        assert!(d.calls().await.iter().any(|call| matches!(call, DockerCall::RemoveContainer { name, force: true } if name == "leftover-helper")));
    } else {
        assert!(
            matches!(result, Err(SandboxError::Busy(_))),
            "{operation} with {state} helper: {result:?}"
        );
        assert!(
            d.inspect_container("leftover-helper")
                .await
                .unwrap()
                .is_some()
        );
        assert!(!d.calls().await.iter().any(|call| matches!(call, DockerCall::RemoveContainer { name, .. } if name == "leftover-helper")));
    }
}

macro_rules! abandoned_helper_test {
    ($name:ident, $operation:literal) => {
        #[tokio::test]
        async fn $name() {
            for state in ["created", "exited"] {
                helper_reference_case($operation, state, "2099-01-01T00:01:01Z", true).await;
            }
        }
    };
}
abandoned_helper_test!(abandoned_helpers_no_longer_block_attach, "attach");
abandoned_helper_test!(abandoned_helpers_no_longer_block_snapshot, "snapshot");
abandoned_helper_test!(abandoned_helpers_no_longer_block_restore, "restore");
abandoned_helper_test!(
    abandoned_helpers_no_longer_block_delete_workspace,
    "delete_workspace"
);
abandoned_helper_test!(
    abandoned_helpers_no_longer_block_delete_snapshot,
    "delete_snapshot"
);

#[tokio::test]
async fn running_and_young_helpers_still_block_reference_operations() {
    for operation in [
        "attach",
        "snapshot",
        "restore",
        "delete_workspace",
        "delete_snapshot",
    ] {
        for state in ["created", "exited"] {
            for daemon_time in ["2099-01-01T00:00:59Z", "2099-01-01T00:01:00Z"] {
                helper_reference_case(operation, state, daemon_time, false).await;
            }
        }
        helper_reference_case(operation, "running", "2099-01-01T00:01:01Z", false).await;
    }
}

#[tokio::test]
async fn exact_machine_network_and_helper_specs_and_plane_order() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    let m = p.attach(&m, &ws.id).await.unwrap();
    let spec = d.container_spec(m.id.as_str()).await.unwrap();
    assert_eq!(spec.name, m.id.as_str());
    assert_eq!(spec.image, m.image.id);
    assert_eq!(spec.hostname.as_deref(), Some("th-73"));
    assert!(spec.privileged && spec.cgroupns_private);
    assert_eq!(spec.runtime, None);
    assert_eq!(
        spec.tmpfs,
        BTreeMap::from([("/run".into(), "".into()), ("/run/lock".into(), "".into())])
    );
    assert_eq!(
        spec.mounts,
        vec![VolumeMount {
            volume: ws.id.to_string(),
            target: "/data".into(),
            read_only: false
        }]
    );
    assert_eq!(
        spec.network,
        NetworkAttachment::Named("harness-net-machine".into())
    );
    assert_eq!(spec.memory_bytes, Some(6144 * 1024 * 1024));
    assert_eq!(spec.memory_swap_bytes, spec.memory_bytes);
    assert_eq!(spec.nano_cpus, Some(4_000_000_000));
    assert_eq!(spec.stop_timeout_secs, Some(30));
    assert!(spec.env.is_empty() && spec.cap_add.is_empty());
    assert!(spec.entrypoint.is_none() && spec.cmd.is_none());
    for (key, value) in [
        ("managed", "true"),
        ("kind", "machine"),
        ("sandbox", "fictional-thread"),
        ("token", "machine"),
        ("size", "8x32"),
        ("channel", "canary"),
        ("thread", "TH-73"),
        ("zone", "local"),
        ("workspace", ws.id.as_str()),
        ("image-reference", "wrapt-thread:canary"),
        ("image-id", m.image.id.as_str()),
    ] {
        assert_eq!(
            spec.labels
                .get(&format!("harness.{key}"))
                .map(String::as_str),
            Some(value)
        );
    }
    let net = d
        .inspect_network("harness-net-machine")
        .await
        .unwrap()
        .unwrap();
    assert!(!net.internal);
    assert!(
        !net.options
            .contains_key("com.docker.network.bridge.gateway_mode_ipv4")
    );
    assert!(net.options["com.docker.network.bridge.name"].starts_with("hth-"));
    assert_eq!(net.containers.len(), 2); // The thread and its optional mirror.
    assert!(!net.containers.contains_key("wrapt-egress"));
    let calls = d.calls().await;
    let start = calls
        .iter()
        .position(|c| matches!(c, DockerCall::StartContainer(n) if n == m.id.as_str()))
        .unwrap();
    let connect = calls.iter().position(|c| matches!(c, DockerCall::ConnectNetwork { network, container, aliases, .. } if network == "harness-net-machine" && container == "workplace-mirror" && aliases == &["mirror.sb.wrapt.example"])).unwrap();
    assert!(connect < start);
    // F2-7: thread networks are NAT bridges, so a plane container must never
    // take its default route from one: lowest gateway priority.
    assert!(matches!(
        &calls[connect],
        DockerCall::ConnectNetwork {
            gw_priority: Some(-1),
            ..
        }
    ));
    p.terminate(&m).await.unwrap();
    let calls = d.calls().await;
    let remove = calls
        .iter()
        .position(|c| matches!(c, DockerCall::RemoveNetwork(n) if n == "harness-net-machine"))
        .unwrap();
    assert!(calls.iter().position(|c| matches!(c, DockerCall::DisconnectNetwork { container, .. } if container == "workplace-mirror")).unwrap() < remove);
    p.snapshot(&ws.id, &"snapshot".parse().unwrap())
        .await
        .unwrap();
    let calls = d.calls().await;
    let helpers: Vec<_> = calls
        .iter()
        .filter_map(|c| {
            if let DockerCall::CreateContainer(s) = c {
                (s.labels.get("harness.kind").map(String::as_str) == Some("helper")).then_some(s)
            } else {
                None
            }
        })
        .collect();
    assert!(!helpers.is_empty());
    for s in helpers {
        assert_eq!(s.network, NetworkAttachment::None);
        assert!(!s.privileged);
        assert_eq!(s.runtime, None);
        assert_eq!(s.image, "sha256:stable-v1");
        assert_eq!(s.entrypoint, Some(vec!["sh".into()]));
        assert_eq!(
            s.cap_add,
            ["SYS_ADMIN", "MKNOD", "CHOWN", "FOWNER", "DAC_OVERRIDE"]
        );
        assert!(s.env.is_empty());
        assert!(!d.inspect_container(&s.name).await.unwrap().is_some());
    }
}

#[test]
fn thread_networks_use_nat_and_stable_linux_bridge_names() {
    let network = |name: &str| wrapt_sandbox::local::spec::network(name.into(), BTreeMap::new());
    let first = network("harness-net-first");
    assert!(!first.internal);
    assert!(
        !first
            .options
            .contains_key("com.docker.network.bridge.gateway_mode_ipv4")
    );
    let bridge = &first.options["com.docker.network.bridge.name"];
    assert!(bridge.starts_with("hth-"));
    assert_eq!(bridge.len(), 14);
    assert!(bridge.len() <= 15);
    assert!(
        bridge[4..]
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    );
    assert_eq!(first.options, network("harness-net-first").options);
    assert_ne!(first.options, network("harness-net-second").options);
    assert_eq!(
        network(&"a".repeat(100)).options["com.docker.network.bridge.name"].len(),
        14
    );
}

#[tokio::test]
async fn claim_and_attach_need_only_the_configured_mirror_not_egress() {
    let config = LocalConfig::default();
    assert_eq!(config.plane.len(), 1);
    assert_eq!(config.plane[0].name, "workplace-mirror");
    assert_eq!(config.plane[0].role, PlaneRole::Mirror);
    assert_eq!(config.plane[0].aliases, ["mirror"]);
    let d = FakeDocker::default();
    d.remove_container("wrapt-egress", true).await.unwrap();
    let p = LocalProvider::connect(config, d.clone()).await.unwrap();
    let m = p.claim(&claim("no-egress")).await.unwrap();
    let network = d
        .inspect_network("harness-net-no-egress")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        network
            .containers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["workplace-mirror"]
    );
    let ws = p.create_workspace(&workspace("no-egress")).await.unwrap();
    p.attach(&m, &ws.id).await.unwrap();
}

#[test]
fn old_egress_role_is_rejected_but_obsolete_proxy_port_is_ignored() {
    let config: LocalConfig = serde_json::from_value(json!({"egress_proxy_port":3128})).unwrap();
    assert_eq!(
        serde_json::to_value(config).unwrap()["core_url"],
        "http://host.lima.internal:8081"
    );
    let Err(error) = serde_json::from_value::<LocalConfig>(json!({"plane":[{
        "name":"wrapt-egress","role":"egress","aliases":["proxy","mcp"]
    }]})) else {
        panic!("old egress role must be rejected")
    };
    let error = error.to_string();
    assert!(
        error.contains("egress") && error.contains("mirror"),
        "{error}"
    );
}

#[tokio::test]
async fn daemon_identity_image_plane_and_boot_failures() {
    for (os, labels) in [
        ("Docker Desktop", vec!["harness.threads-vm=true".into()]),
        ("Ubuntu", vec![]),
        ("Ubuntu", vec!["harness.threads-vm=true-ish".into()]),
    ] {
        let d = FakeDocker::default();
        let mut info = d.info().await.unwrap();
        info.operating_system = os.into();
        info.labels = labels;
        d.set_info(info).await;
        assert!(matches!(
            LocalProvider::connect(LocalConfig::default(), d).await,
            Err(SandboxError::NotThreadsVm(_))
        ));
    }
    let d = FakeDocker::default();
    d.remove_image("wrapt-thread:canary").await;
    let p = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let error = p
        .claim(&claim("missing-image"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("wrapt-thread:canary") && error.contains("dev/threads-vm.sh build-image")
    );
    for missing in [false, true] {
        let d = FakeDocker::default();
        if missing {
            d.remove_container("workplace-mirror", true).await.unwrap();
        } else {
            d.stop_container("workplace-mirror", 30).await.unwrap();
        }
        let p = LocalProvider::connect(LocalConfig::default(), d.clone())
            .await
            .unwrap();
        assert!(matches!(
            p.claim(&claim("bad-plane")).await,
            Err(SandboxError::PlaneUnavailable(_))
        ));
        assert!(
            d.inspect_network("harness-net-bad-plane")
                .await
                .unwrap()
                .is_none()
        );
    }
    for behavior in [
        BootBehavior::Degraded(vec!["docker.service loaded failed failed".into()]),
        BootBehavior::Timeout,
    ] {
        let (p, d, m, ws) = setup(LocalConfig::default()).await;
        d.set_boot(behavior.clone()).await;
        let result = p.attach(&m, &ws.id).await;
        match behavior {
            BootBehavior::Degraded(units) => assert!(
                matches!(result, Err(SandboxError::Boot { failed_units }) if failed_units == units)
            ),
            _ => assert!(matches!(result, Err(SandboxError::Timeout(_)))),
        }
    }
}

#[tokio::test]
async fn vm_caps_capacity_and_hostname_fallback() {
    for (total_gib, expected) in [(8, 6144), (4, 3072)] {
        let d = FakeDocker::default();
        let mut info = d.info().await.unwrap();
        info.mem_total_bytes = total_gib * 1024 * 1024 * 1024;
        d.set_info(info).await;
        let p = LocalProvider::connect(LocalConfig::default(), d.clone())
            .await
            .unwrap();
        let mut req = claim("first");
        req.launch.thread = None;
        let m = p.claim(&req).await.unwrap();
        assert_eq!(
            m.limits,
            Limits {
                cpus: 4,
                memory_mib: expected
            }
        );
        let ws = p.create_workspace(&workspace("ws")).await.unwrap();
        p.attach(&m, &ws.id).await.unwrap();
        assert_eq!(
            d.container_spec(m.id.as_str())
                .await
                .unwrap()
                .hostname
                .as_deref(),
            Some("fictional-thread")
        );
        for token in ["second", "third"] {
            p.claim(&claim(token)).await.unwrap();
        }
        assert!(matches!(
            p.claim(&claim("fourth")).await,
            Err(SandboxError::CapacityExhausted { running: 3, max: 3 })
        ));
        let caps = p.capabilities();
        assert_eq!(caps.provider, "local");
        assert_eq!(caps.zones, [Zone::local()]);
        assert_eq!(caps.sizes, Size::ALL);
        assert_eq!(caps.max_limits, m.limits);
        assert!(
            !caps.memory_suspend && !caps.workspace_quota && caps.snapshots && caps.runtime_files
        );
    }
}

#[tokio::test]
async fn environment_is_exact_stdin_and_attached_retry_does_not_restart_docker() {
    for mirror in [false, true] {
        let mut config: LocalConfig = serde_json::from_value(json!({
            "ssh_user_ca":"ssh-ed25519 fictional-ca",
            "core_url":"https://core.wrapt.example:8443/"
        }))
        .unwrap();
        if !mirror {
            config.plane.clear();
        }
        let (p, d, m, ws) = setup(config).await;
        p.attach(&m, &ws.id).await.unwrap();
        p.attach(&m, &ws.id).await.unwrap();
        let mut expected = json!({"version":1,"endpoints":{"wrapt_url":"https://core.wrapt.example:8443","wrapt_mcp_url":"https://core.wrapt.example:8443/mcp"},"ssh_user_ca":"ssh-ed25519 fictional-ca"});
        if mirror {
            expected["docker"] = json!({"registry_mirrors":["http://mirror.sb.wrapt.example:5000"],"insecure_registries":["mirror.sb.wrapt.example:5000"]});
        }
        let calls = d.calls().await;
        let env: Vec<_> = calls
            .iter()
            .filter_map(|c| {
                if let DockerCall::Exec {
                    op: GuestOp::ApplyEnvironment,
                    stdin,
                    ..
                } = c
                {
                    Some(stdin.as_ref().unwrap())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(env.len(), 1);
        let applied: serde_json::Value = serde_json::from_slice(env[0]).unwrap();
        assert!(applied.get("proxy").is_none());
        assert_eq!(applied, expected);
        assert_eq!(
            calls
                .iter()
                .filter(|c| matches!(
                    c,
                    DockerCall::Exec {
                        op: GuestOp::RestartDocker,
                        ..
                    }
                ))
                .count(),
            1
        );
        assert!(!format!("{calls:?}").contains("fictional-ca"));
    }
}

#[tokio::test]
async fn runtime_stdin_is_private_and_requires_tmpfs() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    let m = p.attach(&m, &ws.id).await.unwrap();
    let secret = "fictional-sensitive-bytes";
    let file = || {
        RuntimeFile::new(
            "/run/wrapt/codex-auth/auth.json".parse().unwrap(),
            RuntimeOwner::Dev,
            0o600,
            secret.as_bytes().to_vec().into(),
        )
        .unwrap()
    };
    p.put_runtime_file(&m, file()).await.unwrap();
    let calls = d.calls().await;
    let (op, stdin) = calls
        .iter()
        .find_map(|c| {
            if let DockerCall::Exec {
                op: op @ GuestOp::PutFile { .. },
                stdin,
                ..
            } = c
            {
                Some((op, stdin))
            } else {
                None
            }
        })
        .unwrap();
    assert!(!op.argv().join(" ").contains(secret));
    assert_eq!(stdin.as_deref(), Some(secret.as_bytes()));
    assert!(!format!("{calls:?}").contains(secret));
    assert!(!format!("{:?}", d.container_spec(m.id.as_str()).await.unwrap()).contains(secret));
    d.set_runtime_tmpfs(false).await;
    assert!(
        matches!(p.put_runtime_file(&m, file()).await, Err(SandboxError::InvalidRequest(message)) if message == "runtime path is not on tmpfs")
    );
    d.set_runtime_tmpfs(true).await;
    d.fail_next_exec(
        GuestOp::PutFile {
            path: file().path().to_string(),
            owner: RuntimeOwner::Dev,
            mode: 0o600,
        },
        secret.as_bytes().to_vec(),
    )
    .await;
    let error = p.put_runtime_file(&m, file()).await.unwrap_err();
    assert!(!format!("{error:?} {error}").contains(secret));
}

#[tokio::test]
async fn incomplete_snapshot_and_restore_markers_are_retried_and_never_copied() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    p.attach(&m, &ws.id).await.unwrap();
    d.exec(
        m.id.as_str(),
        &GuestOp::WriteDataFile {
            rel: "workspace/file".into(),
        },
        Some(b"original"),
    )
    .await
    .unwrap();
    d.exec(
        m.id.as_str(),
        &GuestOp::WriteDataFile {
            rel: ".harness-workspace.json".into(),
        },
        Some(br#"{"token":"older-restore"}"#),
    )
    .await
    .unwrap();
    p.detach(&m, &ws.id).await.unwrap();
    d.fail_next_helper(HelperFailure::CopyBeforeMarker).await;
    let token = "snapshot".parse().unwrap();
    assert!(p.snapshot(&ws.id, &token).await.is_err());
    let snap: SnapshotId = "harness-snap-snapshot".parse().unwrap();
    assert!(
        !d.volume_files(snap.as_str())
            .await
            .unwrap()
            .contains_key("snapshot.json")
    );
    assert!(!p.inventory().await.unwrap().snapshots[0].complete);
    d.set_volume_file(snap.as_str(), "data/workspace/file", b"partial snapshot")
        .await
        .unwrap();
    p.snapshot(&ws.id, &token).await.unwrap();
    assert_eq!(
        d.volume_files(snap.as_str()).await.unwrap()["data/workspace/file"],
        b"original"
    );
    assert!(
        !d.volume_files(snap.as_str())
            .await
            .unwrap()
            .contains_key("data/.harness-workspace.json")
    );
    let mut req = workspace("restored");
    req.from = Some(snap.clone());
    d.fail_next_helper(HelperFailure::RestoreBeforeMarker).await;
    assert!(p.create_workspace(&req).await.is_err());
    let restored: WorkspaceId = "harness-ws-restored".parse().unwrap();
    assert!(
        !d.volume_files(restored.as_str())
            .await
            .unwrap()
            .contains_key(".harness-workspace.json")
    );
    d.set_volume_file(restored.as_str(), "workspace/file", b"partial")
        .await
        .unwrap();
    let fresh = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    fresh.create_workspace(&req).await.unwrap();
    assert_eq!(
        d.volume_files(restored.as_str()).await.unwrap()["workspace/file"],
        b"original"
    );
    d.set_volume_file(
        restored.as_str(),
        ".harness-workspace.json",
        br#"{"token":"foreign"}"#,
    )
    .await
    .unwrap();
    d.set_volume_file(restored.as_str(), "workspace/file", b"changed")
        .await
        .unwrap();
    fresh.create_workspace(&req).await.unwrap();
    assert_eq!(
        d.volume_files(restored.as_str()).await.unwrap()["workspace/file"],
        b"original"
    );
    p.attach(&m, &restored).await.unwrap();
    let before = d.calls().await;
    assert!(blocked(&fresh.create_workspace(&req).await));
    assert_eq!(
        d.calls()
            .await
            .iter()
            .filter(
                |c| matches!(c, DockerCall::StartContainer(n) if n.starts_with("wrapt-helper-"))
            )
            .count(),
        before
            .iter()
            .filter(
                |c| matches!(c, DockerCall::StartContainer(n) if n.starts_with("wrapt-helper-"))
            )
            .count()
    );
}

#[tokio::test]
async fn cross_provider_attach_race_never_starts_two_mounts() {
    let (p, d, first, ws) = setup(LocalConfig::default()).await;
    let q = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let other = q.claim(&claim("other")).await.unwrap();
    d.barrier_next_workspace_creates(ws.id.as_str(), Arc::new(Barrier::new(2)), 2)
        .await;
    let (left, right) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(p.attach(&first, &ws.id), q.attach(&other, &ws.id))
    })
    .await
    .unwrap();
    assert!(blocked(&left) || blocked(&right));
    assert!(!(left.is_ok() && right.is_ok()));
    assert!(d.max_running_mounts(ws.id.as_str()).await <= 1);
    assert!(d.volume_files(ws.id.as_str()).await.unwrap().is_empty());
}

#[tokio::test]
async fn attach_snapshot_race_never_runs_both_and_helpers_are_removed() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    let q = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let pause = d.pause_next_workspace_create(ws.id.as_str()).await;
    let token = "racing-snapshot".parse().unwrap();
    let snapshot = p.snapshot(&ws.id, &token);
    let attach = async {
        pause.wait_created().await;
        let outcome = q.attach(&m, &ws.id).await;
        pause.release();
        outcome
    };
    let (snap, attach) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(snapshot, attach)
    })
    .await
    .unwrap();
    assert!(blocked(&attach));
    assert!(snap.is_ok());
    assert!(d.max_running_mounts(ws.id.as_str()).await <= 1);
    assert!(
        d.list_containers(&BTreeMap::from([("harness.kind".into(), "helper".into())]))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn attach_recovers_a_boot_and_stopped_container_and_repairs_plane_membership() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    d.disconnect_network("harness-net-machine", "workplace-mirror")
        .await
        .unwrap();
    d.stop_container("workplace-mirror", 30).await.unwrap();
    assert!(matches!(
        p.attach(&m, &ws.id).await,
        Err(SandboxError::PlaneUnavailable(_))
    ));
    assert!(d.inspect_container(m.id.as_str()).await.unwrap().is_none());
    d.start_container("workplace-mirror").await.unwrap();
    d.set_boot(BootBehavior::Timeout).await;
    assert!(matches!(
        p.attach(&m, &ws.id).await,
        Err(SandboxError::Timeout(_))
    ));
    d.set_boot(BootBehavior::Running).await;
    let attached = p.attach(&m, &ws.id).await.unwrap();
    assert!(attached.address.is_some());
    d.stop_container(m.id.as_str(), 30).await.unwrap();
    assert!(matches!(
        p.remove_runtime_files(&m, &[]).await,
        Err(SandboxError::Conflict(_))
    ));
    p.attach(&m, &ws.id).await.unwrap();
    assert_eq!(
        d.calls()
            .await
            .iter()
            .filter(|c| matches!(
                c,
                DockerCall::Exec {
                    op: GuestOp::RestartDocker,
                    ..
                }
            ))
            .count(),
        2
    );
    d.fail_next_stop().await;
    p.detach(&m, &ws.id).await.unwrap();
    assert!(d.inspect_container(m.id.as_str()).await.unwrap().is_none());
    assert!(d.calls().await.iter().any(
        |c| matches!(c, DockerCall::RemoveContainer { name, force: true } if name == m.id.as_str())
    ));
}

#[tokio::test]
async fn partial_plane_connection_is_rolled_back_and_helpers_fall_back_to_canary() {
    let d = FakeDocker::default();
    let mut config = LocalConfig::default();
    config.plane.push(PlaneContainer {
        name: "fictional-unavailable-plane".into(),
        role: PlaneRole::Other,
        aliases: vec![],
    });
    let p = LocalProvider::connect(config, d.clone()).await.unwrap();
    assert!(matches!(
        p.claim(&claim("partial")).await,
        Err(SandboxError::PlaneUnavailable(_))
    ));
    assert!(
        d.inspect_network("harness-net-partial")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !d.inspect_container("workplace-mirror")
            .await
            .unwrap()
            .unwrap()
            .networks
            .contains_key("harness-net-partial")
    );
    d.remove_image("wrapt-thread:stable").await;
    let ws = p.create_workspace(&workspace("ws")).await.unwrap();
    p.snapshot(&ws.id, &"snap".parse().unwrap()).await.unwrap();
    for call in d.calls().await {
        if let DockerCall::CreateContainer(spec) = call {
            assert_eq!(spec.image, "sha256:canary-v1");
        }
    }
}

#[tokio::test]
async fn delete_distinguishes_machine_and_helper_references_and_docker_in_use() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    let snap = p
        .snapshot(&ws.id, &"snapshot".parse().unwrap())
        .await
        .unwrap();
    let mounts = vec![
        VolumeMount {
            volume: ws.id.to_string(),
            target: "/ws".into(),
            read_only: true,
        },
        VolumeMount {
            volume: snap.to_string(),
            target: "/snap".into(),
            read_only: true,
        },
    ];
    let spec = wrapt_sandbox::local::spec::helper_container(
        "holding-helper".into(),
        "sha256:stable-v1".into(),
        &HelperOp::ReadSnapshotMarker,
        mounts,
    );
    d.create_container(spec.clone()).await.unwrap();
    assert!(matches!(
        p.delete_workspace(&ws.id).await,
        Err(SandboxError::Busy(_))
    ));
    assert!(matches!(
        p.delete_snapshot(&snap).await,
        Err(SandboxError::Busy(_))
    ));
    assert_eq!(
        d.remove_volume(ws.id.as_str()).await,
        Err(DockerError::InUse)
    );
    d.remove_container("holding-helper", true).await.unwrap();
    let mut unlabelled = spec;
    unlabelled.labels.clear();
    d.create_container(unlabelled).await.unwrap();
    assert!(matches!(
        p.delete_workspace(&ws.id).await,
        Err(SandboxError::Conflict(_))
    ));
    assert!(matches!(
        p.delete_snapshot(&snap).await,
        Err(SandboxError::Conflict(_))
    ));
    d.remove_container("holding-helper", true).await.unwrap();
    p.attach(&m, &ws.id).await.unwrap();
    d.stop_container(m.id.as_str(), 30).await.unwrap();
    assert!(matches!(
        p.delete_workspace(&ws.id).await,
        Err(SandboxError::Conflict(_))
    ));
    assert!(matches!(
        p.snapshot(&ws.id, &"stopped-ref".parse().unwrap()).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn claim_metadata_survives_tag_and_config_changes_and_name_collisions_conflict() {
    let (p, d, m, _) = setup(LocalConfig::default()).await;
    d.publish_image("wrapt-thread:canary", "sha256:canary-v2")
        .await;
    let fresh = LocalProvider::connect(
        LocalConfig {
            thread_cpu_cap: Some(1),
            thread_memory_cap_mib: 2048,
            ..LocalConfig::default()
        },
        d.clone(),
    )
    .await
    .unwrap();
    assert_eq!(fresh.claim(&claim("machine")).await.unwrap(), m);
    assert_eq!(
        fresh.inventory().await.unwrap().machines[0].limits,
        m.limits
    );
    let labels = BTreeMap::from([
        ("harness.managed".into(), "true".into()),
        ("harness.kind".into(), "machine".into()),
    ]);
    d.create_network(NetworkSpec {
        name: "harness-net-collision".into(),
        internal: true,
        options: BTreeMap::new(),
        labels,
    })
    .await
    .unwrap();
    assert!(matches!(
        p.claim(&claim("collision")).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn incomplete_or_foreign_snapshot_markers_cannot_restore_a_workspace() {
    let (p, d, _, ws) = setup(LocalConfig::default()).await;
    let snap = p
        .snapshot(&ws.id, &"snapshot".parse().unwrap())
        .await
        .unwrap();
    let mut req = workspace("restore");
    req.from = Some(snap.clone());
    for marker in [b"not json".as_slice(), br#"{"token":"foreign"}"#] {
        d.set_volume_file(snap.as_str(), "snapshot.json", marker)
            .await
            .unwrap();
        assert!(matches!(
            p.create_workspace(&req).await,
            Err(SandboxError::Conflict(_))
        ));
        assert!(
            d.inspect_volume("harness-ws-restore")
                .await
                .unwrap()
                .is_none()
        );
    }
    p.snapshot(&ws.id, &"snapshot".parse().unwrap())
        .await
        .unwrap();
    p.create_workspace(&req).await.unwrap();
}

fn ready_output(exit_code: i64, stdout: &str) -> ExecOutput {
    ExecOutput {
        exit_code,
        stdout: stdout.as_bytes().into(),
        stderr: b"Failed to connect to bus: No such file or directory\n".to_vec(),
    }
}

fn readiness_timeouts(calls: &[DockerCall]) -> Vec<u32> {
    calls
        .iter()
        .filter_map(|call| match call {
            DockerCall::Exec {
                op: GuestOp::WaitReady { timeout_secs },
                ..
            } => Some(*timeout_secs),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn readiness_retries_two_missing_bus_responses_then_attaches() {
    let (p, d, m, ws) = setup(LocalConfig {
        ready_timeout_secs: 2,
        ..LocalConfig::default()
    })
    .await;
    d.script_readiness(vec![ready_output(1, ""), ready_output(1, "")])
        .await;
    assert!(p.attach(&m, &ws.id).await.unwrap().address.is_some());
    let timeouts = readiness_timeouts(&d.calls().await);
    assert_eq!(timeouts.len(), 3);
    assert_eq!(timeouts[0], 2);
    assert!(timeouts.iter().all(|n| (1..=2).contains(n)));
}

#[tokio::test]
async fn readiness_missing_bus_retries_until_the_total_deadline() {
    use std::time::Duration;
    use tokio::time::{Instant, timeout};
    let (p, d, m, ws) = setup(LocalConfig {
        ready_timeout_secs: 1,
        ..LocalConfig::default()
    })
    .await;
    d.set_boot(BootBehavior::BusNotReady).await;
    let started = Instant::now();
    let result = timeout(Duration::from_secs(5), p.attach(&m, &ws.id))
        .await
        .unwrap();
    assert!(matches!(result, Err(SandboxError::Timeout(_))));
    assert!(started.elapsed() >= Duration::from_secs(1));
    let timeouts = readiness_timeouts(&d.calls().await);
    assert!(timeouts.len() > 1);
    assert!(timeouts.iter().all(|n| *n == 1));
    assert!(!d.calls().await.iter().any(|call| matches!(
        call,
        DockerCall::Exec {
            op: GuestOp::ApplyEnvironment,
            ..
        }
    )));
}

#[tokio::test]
async fn readiness_offline_retries_and_degraded_keeps_failed_units() {
    let (p, d, m, ws) = setup(LocalConfig::default()).await;
    d.script_readiness(vec![
        ready_output(0, "offline\n"),
        ready_output(124, "offline\n"),
    ])
    .await;
    let units = vec![
        "docker.service loaded failed failed".into(),
        "wrapt-data-init.service loaded failed failed".into(),
    ];
    d.set_boot(BootBehavior::Degraded(units.clone())).await;
    assert!(
        matches!(p.attach(&m, &ws.id).await, Err(SandboxError::Boot { failed_units }) if failed_units == units)
    );
    assert_eq!(readiness_timeouts(&d.calls().await).len(), 3);
}

#[tokio::test]
async fn readiness_other_states_and_nonzero_running_are_timeouts() {
    for (code, state) in [
        (0, "starting"),
        (1, "initializing"),
        (0, "stopping"),
        (1, "running"),
    ] {
        let (p, d, m, ws) = setup(LocalConfig::default()).await;
        d.script_readiness(vec![ready_output(code, state)]).await;
        assert!(matches!(
            p.attach(&m, &ws.id).await,
            Err(SandboxError::Timeout(_))
        ));
        assert_eq!(readiness_timeouts(&d.calls().await).len(), 1);
    }
}

async fn extra_label_provider() -> LocalProvider<ExtraLabelDocker> {
    LocalProvider::connect(LocalConfig::default(), ExtraLabelDocker::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn extra_labels_allow_idempotent_claim_but_not_different_arguments() {
    let p = extra_label_provider().await;
    let req = claim("labelled");
    let m = p.claim(&req).await.unwrap();
    assert_eq!(p.claim(&req).await.unwrap(), m);
    let mut changed = req.clone();
    changed.launch.size = Size::TwoX8;
    assert!(matches!(
        p.claim(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
    changed = req;
    changed.launch.thread = None;
    assert!(matches!(
        p.claim(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn extra_labels_allow_idempotent_workspace_but_not_different_arguments() {
    let p = extra_label_provider().await;
    let req = workspace("labelled");
    let ws = p.create_workspace(&req).await.unwrap();
    assert_eq!(p.create_workspace(&req).await.unwrap(), ws);
    let mut changed = req.clone();
    changed.size_gb += 1;
    assert!(matches!(
        p.create_workspace(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
    changed = req;
    changed.launch.thread = None;
    assert!(matches!(
        p.create_workspace(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn extra_labels_allow_idempotent_snapshot_but_not_a_different_source() {
    let p = extra_label_provider().await;
    let ws = p.create_workspace(&workspace("source")).await.unwrap();
    let token = "labelled".parse().unwrap();
    let snap = p.snapshot(&ws.id, &token).await.unwrap();
    assert_eq!(p.snapshot(&ws.id, &token).await.unwrap(), snap);
    let other = p.create_workspace(&workspace("other")).await.unwrap();
    assert!(matches!(
        p.snapshot(&other.id, &token).await,
        Err(SandboxError::Conflict(_))
    ));
}

#[tokio::test]
async fn missing_or_changed_expected_labels_still_conflict() {
    use wrapt_sandbox::local::spec;
    for value in [None, Some("different")] {
        let d = FakeDocker::default();
        let p = LocalProvider::connect(LocalConfig::default(), d.clone())
            .await
            .unwrap();
        let req = claim("collision");
        let mut labels = spec::machine_labels(
            &req,
            &Zone::local(),
            &ImageRef {
                reference: "wrapt-thread:canary".into(),
                id: "sha256:canary-v1".into(),
            },
            p.capabilities().max_limits,
        );
        labels.remove("harness.requested-zone");
        if let Some(value) = value {
            labels.insert("harness.requested-zone".into(), value.into());
        }
        d.create_network(spec::network("harness-net-collision".into(), labels))
            .await
            .unwrap();
        assert!(matches!(
            p.claim(&req).await,
            Err(SandboxError::Conflict(_))
        ));
        let req = workspace("collision");
        let mut labels = spec::workspace_labels(&req);
        labels.remove("harness.from");
        if let Some(value) = value {
            labels.insert("harness.from".into(), value.into());
        }
        d.create_volume("harness-ws-collision", &labels)
            .await
            .unwrap();
        assert!(matches!(
            p.create_workspace(&req).await,
            Err(SandboxError::Conflict(_))
        ));
    }
}

async fn helpers(d: &FakeDocker) -> usize {
    d.list_containers(&[("harness.kind".to_owned(), "helper".to_owned())].into())
        .await
        .unwrap()
        .len()
}

/// OS4b PR review B1: a snapshot helper still running when the operation deadline expires must be
/// removed by the provider itself, never left to modify volumes after a takeover.
#[tokio::test(start_paused = true)]
async fn an_operation_deadline_removes_the_helper_that_is_still_running() {
    use wrapt_sandbox::{
        control::ControlClock,
        runner::{GuardedProvider, Lease},
    };
    let (p, d, _m, ws) = setup(LocalConfig::default()).await;
    d.hang_helpers().await;
    let clock = ControlClock::default();
    let lease = Arc::new(Lease::default());
    lease.renewed(clock.now());
    let guarded = GuardedProvider::new(Arc::new(p), lease, clock);
    let error = guarded
        .snapshot(&ws.id, &"stuck-snapshot".parse().unwrap())
        .await
        .unwrap_err();
    assert!(matches!(error, SandboxError::Timeout(_)), "{error:?}");
    tokio::task::yield_now().await;
    assert_eq!(helpers(&d).await, 0, "a helper outlived its operation");
}

/// OS4b PR review B1: dropping the call (cancellation) must not leave the helper behind either.
#[tokio::test(start_paused = true)]
async fn cancelling_a_snapshot_removes_its_helper() {
    let (p, d, _m, ws) = setup(LocalConfig::default()).await;
    d.hang_helpers().await;
    let cancelled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        p.snapshot(&ws.id, &"cancelled-snapshot".parse().unwrap()),
    )
    .await;
    assert!(cancelled.is_err());
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(helpers(&d).await, 0, "a cancelled call left a helper");
}

async fn daemon_with_runtimes(runtimes: &[&str]) -> FakeDocker {
    let d = FakeDocker::default();
    let mut info = d.info().await.unwrap();
    info.runtimes = runtimes.iter().map(ToString::to_string).collect();
    d.set_info(info).await;
    d
}

fn sysbox_config() -> LocalConfig {
    LocalConfig {
        sysbox: true,
        ..LocalConfig::default()
    }
}

#[test]
fn sysbox_is_off_unless_the_profile_asks_for_it() {
    assert!(!LocalConfig::default().sysbox);
    let config: LocalConfig = serde_json::from_value(json!({})).unwrap();
    assert!(!config.sysbox);
    let config: LocalConfig = serde_json::from_value(json!({"sysbox": true})).unwrap();
    assert!(config.sysbox);
}

#[tokio::test]
async fn a_sysbox_machine_is_not_privileged_and_uses_the_sysbox_runtime() {
    let d = daemon_with_runtimes(&["runc", "sysbox-runc"]).await;
    let p = LocalProvider::connect(sysbox_config(), d.clone())
        .await
        .unwrap();
    let m = p.claim(&claim("machine")).await.unwrap();
    let ws = p.create_workspace(&workspace("workspace")).await.unwrap();
    let m = p.attach(&m, &ws.id).await.unwrap();
    let spec = d.container_spec(m.id.as_str()).await.unwrap();
    assert!(!spec.privileged);
    assert_eq!(spec.runtime.as_deref(), Some("sysbox-runc"));
    // Everything else is the privileged machine's contract.
    assert!(spec.cgroupns_private);
    assert_eq!(
        spec.tmpfs,
        BTreeMap::from([("/run".into(), "".into()), ("/run/lock".into(), "".into())])
    );
    assert_eq!(
        spec.mounts,
        vec![VolumeMount {
            volume: ws.id.to_string(),
            target: "/data".into(),
            read_only: false
        }]
    );
    assert_eq!(spec.memory_bytes, Some(6144 * 1024 * 1024));
    assert_eq!(spec.memory_swap_bytes, spec.memory_bytes);
    assert_eq!(spec.nano_cpus, Some(4_000_000_000));
    assert!(spec.cap_add.is_empty() && spec.env.is_empty());
}

#[tokio::test]
async fn the_capability_report_follows_the_runtime() {
    let d = daemon_with_runtimes(&["runc", "sysbox-runc"]).await;
    let caps = LocalProvider::connect(sysbox_config(), d)
        .await
        .unwrap()
        .capabilities();
    assert_eq!(caps.isolation, Isolation::Userns);
    assert_eq!(caps.docker_in_thread, DockerInThread::Unprivileged);
    let plain = LocalProvider::connect(LocalConfig::default(), FakeDocker::default())
        .await
        .unwrap()
        .capabilities();
    assert_eq!(plain.isolation, Isolation::Vm);
    assert_eq!(plain.docker_in_thread, DockerInThread::PrivilegedVm);
}

#[tokio::test]
async fn connect_refuses_a_sysbox_profile_on_a_daemon_without_the_runtime() {
    for runtimes in [vec![], vec!["runc"], vec!["runc", "sysbox"]] {
        let d = daemon_with_runtimes(&runtimes).await;
        let Err(SandboxError::NotThreadsVm(message)) =
            LocalProvider::connect(sysbox_config(), d).await
        else {
            panic!("expected a refusal for {runtimes:?}");
        };
        assert!(message.contains("sysbox-runc"), "{message}");
        assert!(message.contains("installed"), "{message}");
    }
    // A daemon with the runtime accepts it; a profile without sysbox never needs it.
    let d = daemon_with_runtimes(&["runc", "sysbox-runc"]).await;
    assert!(LocalProvider::connect(sysbox_config(), d).await.is_ok());
    let d = daemon_with_runtimes(&[]).await;
    assert!(
        LocalProvider::connect(LocalConfig::default(), d)
            .await
            .is_ok()
    );
}
