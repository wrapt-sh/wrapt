#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_runner_api::provider::*;

/// A Capabilities document as a contract-version-1 runner wrote it: no v2 field.
fn v1_json() -> Value {
    json!({
        "provider": "fictional-runner",
        "zones": ["local"],
        "sizes": ["2x8"],
        "max_limits": {"cpus": 4, "memory_mib": 8192},
        "max_running": 2,
        "memory_suspend": false,
        "workspace_quota": false,
        "snapshots": false,
        "runtime_files": true
    })
}

#[test]
fn old_json_decodes_with_todays_local_defaults() {
    let caps: Capabilities = serde_json::from_value(v1_json()).unwrap();
    assert_eq!(caps.provider, "fictional-runner");
    assert!(!caps.snapshots);
    assert_eq!(caps.isolation, Isolation::Vm);
    assert_eq!(caps.persistence, Persistence::Volume);
    assert_eq!(caps.snapshot_kind, SnapshotKind::Copy);
    assert_eq!(caps.docker_in_thread, DockerInThread::PrivilegedVm);
    assert_eq!(caps.console, ConsoleKind::Tunnel);
    assert_eq!(caps.egress, EgressKind::HostGuard);
    assert_eq!(caps.reachability, Reachability::Lan);
    assert_eq!(caps.guest_transport, GuestTransport::Exec);
    assert_eq!(caps.secrets, SecretsKind::Tmpfs);
    assert_eq!(caps.image, ImageKind::Oci);
    assert_eq!(caps.max_session_hours, None);
}

#[test]
fn default_capabilities_mean_the_local_provider() {
    let caps = Capabilities::default();
    assert_eq!(caps.provider, "local");
    assert!(caps.snapshots && caps.runtime_files);
    assert_eq!(caps.isolation, Isolation::Vm);
    assert_eq!(caps.max_session_hours, None);
}

#[test]
fn round_trip_keeps_every_field_and_uses_kebab_case_names() {
    let caps = Capabilities {
        isolation: Isolation::SandboxedRuntime,
        persistence: Persistence::Directory,
        snapshot_kind: SnapshotKind::Native,
        docker_in_thread: DockerInThread::HostDaemon,
        console: ConsoleKind::VendorTerminal,
        egress: EgressKind::ProviderAllowlist,
        reachability: Reachability::Forwarded,
        guest_transport: GuestTransport::DialOut,
        secrets: SecretsKind::VendorVisible,
        image: ImageKind::HostToolchain,
        max_session_hours: Some(24),
        ..Capabilities::default()
    };
    let value = serde_json::to_value(&caps).unwrap();
    assert_eq!(value["isolation"], "sandboxed-runtime");
    assert_eq!(value["docker_in_thread"], "host-daemon");
    assert_eq!(value["console"], "vendor-terminal");
    assert_eq!(value["egress"], "provider-allowlist");
    assert_eq!(value["guest_transport"], "dial-out");
    assert_eq!(value["secrets"], "vendor-visible");
    assert_eq!(value["image"], "host-toolchain");
    assert_eq!(value["max_session_hours"], 24);
    assert_eq!(serde_json::from_value::<Capabilities>(value).unwrap(), caps);
}

#[test]
fn default_values_round_trip_with_the_adr_names() {
    let value = serde_json::to_value(Capabilities::default()).unwrap();
    for (field, name) in [
        ("isolation", "vm"),
        ("persistence", "volume"),
        ("snapshot_kind", "copy"),
        ("docker_in_thread", "privileged-vm"),
        ("console", "tunnel"),
        ("egress", "host-guard"),
        ("reachability", "lan"),
        ("guest_transport", "exec"),
        ("secrets", "tmpfs"),
        ("image", "oci"),
    ] {
        assert_eq!(value[field], name, "{field}");
    }
    assert_eq!(value["max_session_hours"], Value::Null);
}

#[test]
fn unknown_names_are_rejected() {
    let mut value = v1_json();
    value["isolation"] = json!("quantum");
    assert!(serde_json::from_value::<Capabilities>(value).is_err());
}

#[test]
fn runner_v1_method_names_are_the_trait_methods() {
    use wrapt_runner_api::protocol::*;
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(METHOD_CREATE_WORKSPACE, "create_workspace");
    assert_eq!(METHOD_GUEST_OPEN, "guest.open");
    let mut names = METHODS.to_vec();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), METHODS.len());
    assert_eq!(METHODS.len(), 25);
    assert!(METHODS.contains(&METHOD_GUEST_CLOSE) && METHODS.contains(&METHOD_GUEST_EOF));
    assert!(METHODS.contains(&METHOD_CONFORMANCE_NEW_INSTANCE));
}
