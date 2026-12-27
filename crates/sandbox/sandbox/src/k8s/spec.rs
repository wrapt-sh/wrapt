//! Object specifications. Annotations are the durable state; no object carries credentials.

use super::{
    K8sConfig,
    api::{Annotations, VolumeSnapshotSpec},
    config::VolumeMode,
};
use crate::{local::spec as labels, provider::*};
use k8s_openapi::{
    api::core::v1::{
        ConfigMap, Container, EmptyDirVolumeSource, PersistentVolumeClaim,
        PersistentVolumeClaimSpec, PersistentVolumeClaimVolumeSource, Pod, PodSpec,
        SecurityContext, Toleration, TypedLocalObjectReference, Volume, VolumeDevice, VolumeMount,
        VolumeResourceRequirements,
    },
    apimachinery::pkg::{api::resource::Quantity, apis::meta::v1::ObjectMeta},
};
use std::collections::BTreeMap;

pub const CONTAINER: &str = "thread";
pub const DO_NOT_DISRUPT: &str = "karpenter.sh/do-not-disrupt";
pub const ATTACHED_TO: &str = "harness.attached-to";
pub const WORKSPACE: &str = "harness.workspace";
const APP_NAME: &str = "app.kubernetes.io/name";
const WORKSPACE_VOLUME: &str = "workspace";

pub fn selector(kind: &str) -> String {
    format!("harness.managed=true,harness.kind={kind}")
}

fn object_labels(kind: &str, sandbox: &SandboxId) -> BTreeMap<String, String> {
    let mut result = labels::managed(kind);
    result.insert("harness.sandbox".into(), sandbox.to_string());
    result.insert(APP_NAME.into(), format!("wrapt-{kind}"));
    result
}

fn meta(
    config: &K8sConfig,
    name: &str,
    kind: &str,
    sandbox: &SandboxId,
    annotations: Annotations,
) -> ObjectMeta {
    ObjectMeta {
        name: Some(name.into()),
        namespace: Some(config.namespace.clone()),
        labels: Some(object_labels(kind, sandbox)),
        annotations: Some(annotations),
        ..ObjectMeta::default()
    }
}

pub fn claim_record(
    config: &K8sConfig,
    id: &MachineId,
    sandbox: &SandboxId,
    annotations: Annotations,
) -> ConfigMap {
    ConfigMap {
        metadata: meta(config, id.as_str(), "machine", sandbox, annotations),
        ..ConfigMap::default()
    }
}

pub fn annotations(meta: &ObjectMeta) -> Annotations {
    meta.annotations.clone().unwrap_or_default()
}

fn parse<T: std::str::FromStr>(value: &str, what: &str) -> Result<T, SandboxError> {
    value
        .parse()
        .map_err(|_| SandboxError::Backend(format!("invalid {what} annotation")))
}

pub fn machine(a: &Annotations) -> Result<Machine, SandboxError> {
    Ok(Machine {
        id: format!("harness-m-{}", labels::label(a, "token")?).parse()?,
        sandbox: labels::label(a, "sandbox")?.parse()?,
        zone: labels::label(a, "zone")?.parse()?,
        launch: labels::launch(a)?,
        limits: Limits {
            cpus: parse(labels::label(a, "cpus")?, "CPU")?,
            memory_mib: parse(labels::label(a, "memory-mib")?, "memory")?,
        },
        image: ImageRef {
            reference: labels::label(a, "image-reference")?.into(),
            id: labels::label(a, "image-id")?.into(),
        },
        address: None,
    })
}

pub fn workspace(name: &str, a: &Annotations) -> Result<Workspace, SandboxError> {
    Ok(Workspace {
        id: name.parse()?,
        sandbox: labels::label(a, "sandbox")?.parse()?,
        zone: labels::label(a, "zone")?.parse()?,
        launch: labels::launch(a)?,
        size_gb: parse(labels::label(a, "size_gb")?, "workspace size")?,
        from: match labels::label(a, "from")? {
            "" => None,
            from => Some(from.parse()?),
        },
    })
}

pub fn workspace_pvc(
    config: &K8sConfig,
    req: &WorkspaceRequest,
    id: &WorkspaceId,
) -> PersistentVolumeClaim {
    PersistentVolumeClaim {
        metadata: meta(
            config,
            id.as_str(),
            "workspace",
            &req.sandbox,
            labels::workspace_labels(req),
        ),
        spec: Some(PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".into()]),
            storage_class_name: Some(config.storage_class.clone())
                .filter(|class| !class.is_empty()),
            volume_mode: Some(config.runtime.volume_mode.as_str().into()),
            resources: Some(VolumeResourceRequirements {
                requests: Some([("storage".into(), Quantity(format!("{}Gi", req.size_gb)))].into()),
                ..VolumeResourceRequirements::default()
            }),
            data_source: req.from.as_ref().map(|from| TypedLocalObjectReference {
                api_group: Some("snapshot.storage.k8s.io".into()),
                kind: "VolumeSnapshot".into(),
                name: from.to_string(),
            }),
            ..PersistentVolumeClaimSpec::default()
        }),
        ..PersistentVolumeClaim::default()
    }
}

pub fn volume_snapshot(
    config: &K8sConfig,
    ws: &Workspace,
    id: &SnapshotId,
    token: &ClientToken,
) -> VolumeSnapshotSpec {
    VolumeSnapshotSpec {
        name: id.to_string(),
        labels: object_labels("snapshot", &ws.sandbox),
        annotations: labels::snapshot_labels(ws, token),
        source_pvc: ws.id.to_string(),
        class: config.snapshot_class.clone(),
    }
}

fn memory_tmpfs(name: &str) -> Volume {
    Volume {
        name: name.into(),
        empty_dir: Some(EmptyDirVolumeSource {
            medium: Some("Memory".into()),
            ..EmptyDirVolumeSource::default()
        }),
        ..Volume::default()
    }
}

/// The thread pod (ADR-0050 amendment). `claim` holds the machine's annotations.
pub fn thread_pod(config: &K8sConfig, m: &Machine, claim: &Annotations, ws: &WorkspaceId) -> Pod {
    let profile = &config.runtime;
    let mut annotations = claim.clone();
    annotations.insert(WORKSPACE.into(), ws.to_string());
    // Deleted on suspend, so it blocks node rotation exactly while the thread is active.
    annotations.insert(DO_NOT_DISRUPT.into(), "true".into());
    let resources = BTreeMap::from([
        ("cpu".to_string(), Quantity(m.limits.cpus.to_string())),
        (
            "memory".to_string(),
            Quantity(format!("{}Mi", m.limits.memory_mib)),
        ),
    ]);
    let (volume_mounts, volume_devices) = match profile.volume_mode {
        VolumeMode::Filesystem => (
            vec![VolumeMount {
                name: WORKSPACE_VOLUME.into(),
                mount_path: "/data".into(),
                ..VolumeMount::default()
            }],
            None,
        ),
        VolumeMode::Block => (
            vec![],
            Some(vec![VolumeDevice {
                name: WORKSPACE_VOLUME.into(),
                device_path: profile.block_device_path.clone(),
            }]),
        ),
    };
    let mut mounts = volume_mounts;
    for (name, path) in [("run", "/run"), ("run-lock", "/run/lock")] {
        mounts.push(VolumeMount {
            name: name.into(),
            mount_path: path.into(),
            ..VolumeMount::default()
        });
    }
    Pod {
        metadata: meta(config, m.id.as_str(), "machine", &m.sandbox, annotations),
        spec: Some(PodSpec {
            runtime_class_name: Some(profile.runtime_class_name.clone()),
            host_users: Some(profile.host_users),
            service_account_name: Some(config.service_account.clone()),
            automount_service_account_token: Some(false),
            enable_service_links: Some(false),
            hostname: Some(
                m.launch
                    .thread
                    .as_ref()
                    .map(|t| t.to_string().to_ascii_lowercase())
                    .unwrap_or_else(|| m.sandbox.to_string()),
            ),
            node_selector: Some(config.node_selector.clone()),
            tolerations: Some(
                config
                    .tolerations
                    .iter()
                    .map(|t| Toleration {
                        key: Some(t.key.clone()),
                        // `key:Effect` matches the key whatever its value.
                        operator: Some(if t.exists { "Exists" } else { "Equal" }.into()),
                        value: (!t.exists).then(|| t.value.clone()),
                        effect: Some(t.effect.clone()),
                        ..Toleration::default()
                    })
                    .collect(),
            ),
            // A crashed or evicted thread is resumed by a new pod on the same PVC.
            restart_policy: Some("Never".into()),
            termination_grace_period_seconds: Some(i64::from(config.stop_timeout_secs)),
            containers: vec![Container {
                name: CONTAINER.into(),
                image: Some(m.image.id.clone()),
                image_pull_policy: Some("IfNotPresent".into()),
                security_context: Some(SecurityContext {
                    privileged: Some(profile.privileged),
                    ..SecurityContext::default()
                }),
                resources: Some(k8s_openapi::api::core::v1::ResourceRequirements {
                    requests: Some(resources.clone()),
                    limits: Some(resources),
                    ..Default::default()
                }),
                volume_mounts: Some(mounts),
                volume_devices,
                ..Container::default()
            }],
            volumes: Some(vec![
                Volume {
                    name: WORKSPACE_VOLUME.into(),
                    persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                        claim_name: ws.to_string(),
                        read_only: Some(false),
                    }),
                    ..Volume::default()
                },
                memory_tmpfs("run"),
                memory_tmpfs("run-lock"),
            ]),
            ..PodSpec::default()
        }),
        ..Pod::default()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PodState {
    /// Scheduled or starting; not yet able to run commands.
    Starting,
    Running,
    /// Evicted, crashed or deleting. Resumed by a new pod on the same PVC.
    Gone,
}

pub fn pod_state(pod: &Pod) -> PodState {
    if pod.metadata.deletion_timestamp.is_some() {
        return PodState::Gone;
    }
    match pod.status.as_ref().and_then(|s| s.phase.as_deref()) {
        Some("Running") => PodState::Running,
        Some("Failed" | "Succeeded" | "Unknown") => PodState::Gone,
        _ => PodState::Starting,
    }
}

pub fn pod_address(pod: &Pod) -> Option<std::net::IpAddr> {
    pod.status
        .as_ref()
        .and_then(|s| s.pod_ip.as_deref())
        .and_then(|ip| ip.parse().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::k8s::config::RuntimeProfile;

    fn machine() -> Machine {
        Machine {
            id: "harness-m-claim-1".parse().unwrap(),
            sandbox: "sb-1".parse().unwrap(),
            zone: "eu-west-1".parse().unwrap(),
            launch: LaunchSettings {
                size: "4x16".parse().unwrap(),
                channel: ImageChannel::Stable,
                thread: Some("TH-42".parse().unwrap()),
            },
            limits: Limits {
                cpus: 4,
                memory_mib: 16384,
            },
            image: ImageRef {
                reference: "wrapt-thread:stable".into(),
                id: "registry.example/wrapt-thread@sha256:0123".into(),
            },
            address: None,
        }
    }

    fn pod(config: &K8sConfig) -> Pod {
        thread_pod(
            config,
            &machine(),
            &Annotations::new(),
            &"harness-ws-ws-1".parse().unwrap(),
        )
    }

    #[test]
    fn an_explicit_domain_reaches_the_pod() {
        let mut config = K8sConfig::default();
        config.set_label_domain("sandbox.example");
        let pod = pod(&config);
        let spec = pod.spec.as_ref().unwrap();
        assert_eq!(
            spec.tolerations.as_ref().unwrap()[0].key.as_deref(),
            Some("sandbox.example/harness-thread")
        );
        assert_eq!(
            spec.node_selector.as_ref().unwrap(),
            &BTreeMap::from([("sandbox.example/runtime".into(), "sysbox".into())])
        );
    }

    /// The operator follows the parser's `exists` flag, not the value's emptiness, so
    /// `key=:Effect` stays an `Equal` on the empty string (as before) and only `key:Effect`
    /// tolerates every value.
    #[test]
    fn a_toleration_operator_follows_the_exists_flag() {
        use crate::k8s::config::TolerationConfig;
        let render = |value: &str, exists: bool| {
            let config = K8sConfig {
                tolerations: vec![TolerationConfig {
                    key: "dedicated".into(),
                    value: value.into(),
                    effect: "NoSchedule".into(),
                    exists,
                }],
                ..K8sConfig::default()
            };
            let pod = pod(&config);
            let t = pod.spec.unwrap().tolerations.unwrap().remove(0);
            (t.operator, t.value)
        };
        assert_eq!(render("", true), (Some("Exists".into()), None));
        assert_eq!(
            render("", false),
            (Some("Equal".into()), Some(String::new()))
        );
        assert_eq!(
            render("true", false),
            (Some("Equal".into()), Some("true".into()))
        );
    }

    #[test]
    fn sysbox_pod_meets_the_amendment() {
        let mut config = K8sConfig::default();
        config.set_label_domain("threads.acme.example");
        let pod = pod(&config);
        let spec = pod.spec.as_ref().unwrap();
        assert_eq!(pod.metadata.namespace.as_deref(), Some("harness-threads"));
        assert_eq!(spec.runtime_class_name.as_deref(), Some("sysbox-runc"));
        assert_eq!(spec.host_users, Some(false));
        assert_eq!(
            spec.tolerations.as_ref().unwrap(),
            &[Toleration {
                key: Some("threads.acme.example/harness-thread".into()),
                operator: Some("Equal".into()),
                value: Some("true".into()),
                effect: Some("NoSchedule".into()),
                ..Toleration::default()
            }]
        );
        assert_eq!(
            spec.node_selector.as_ref().unwrap(),
            &BTreeMap::from([("threads.acme.example/runtime".into(), "sysbox".into())])
        );
        let container = &spec.containers[0];
        assert_eq!(
            container.security_context.as_ref().unwrap().privileged,
            Some(false)
        );
        assert_eq!(
            container.image.as_deref(),
            Some("registry.example/wrapt-thread@sha256:0123")
        );
    }

    #[test]
    fn active_pod_blocks_node_disruption() {
        let pod = pod(&K8sConfig::default());
        let annotations = pod.metadata.annotations.unwrap();
        assert_eq!(
            annotations.get(DO_NOT_DISRUPT).map(String::as_str),
            Some("true")
        );
        assert_eq!(
            annotations.get(WORKSPACE).map(String::as_str),
            Some("harness-ws-ws-1")
        );
    }

    #[test]
    fn pod_has_no_api_credentials_or_cluster_configuration() {
        let config = K8sConfig::default();
        let pod = pod(&config);
        let spec = pod.spec.unwrap();
        assert_eq!(spec.automount_service_account_token, Some(false));
        assert_eq!(spec.enable_service_links, Some(false));
        assert_eq!(spec.service_account_name.as_deref(), Some("harness-thread"));
        for volume in spec.volumes.as_ref().unwrap() {
            assert!(
                volume.config_map.is_none(),
                "{} mounts a ConfigMap",
                volume.name
            );
            assert!(volume.projected.is_none(), "{} is projected", volume.name);
            assert!(volume.secret.is_none(), "{} mounts a Secret", volume.name);
            assert!(
                volume.host_path.is_none(),
                "{} mounts a host path",
                volume.name
            );
        }
        let container = &spec.containers[0];
        assert!(container.env.is_none() && container.env_from.is_none());
        assert_ne!(spec.host_network, Some(true));
        assert_ne!(spec.host_pid, Some(true));
        assert_ne!(spec.host_ipc, Some(true));
    }

    #[test]
    fn workspace_is_a_filesystem_pvc_on_data_and_run_is_tmpfs() {
        let pod = pod(&K8sConfig::default());
        let spec = pod.spec.unwrap();
        let volumes = spec.volumes.unwrap();
        let workspace = volumes.iter().find(|v| v.name == "workspace").unwrap();
        assert_eq!(
            workspace
                .persistent_volume_claim
                .as_ref()
                .unwrap()
                .claim_name,
            "harness-ws-ws-1"
        );
        let container = &spec.containers[0];
        assert!(container.volume_devices.is_none());
        let mounts = container.volume_mounts.as_ref().unwrap();
        for (name, path) in [
            ("workspace", "/data"),
            ("run", "/run"),
            ("run-lock", "/run/lock"),
        ] {
            assert!(
                mounts
                    .iter()
                    .any(|m| m.name == name && m.mount_path == path),
                "missing {path}"
            );
        }
        for name in ["run", "run-lock"] {
            let volume = volumes.iter().find(|v| v.name == name).unwrap();
            assert_eq!(
                volume.empty_dir.as_ref().unwrap().medium.as_deref(),
                Some("Memory")
            );
        }
    }

    #[test]
    fn pod_requests_its_limits_and_never_restarts_in_place() {
        let spec = pod(&K8sConfig::default()).spec.unwrap();
        let resources = spec.containers[0].resources.as_ref().unwrap();
        let expected = BTreeMap::from([
            ("cpu".to_string(), Quantity("4".into())),
            ("memory".to_string(), Quantity("16384Mi".into())),
        ]);
        assert_eq!(resources.limits.as_ref(), Some(&expected));
        assert_eq!(resources.requests.as_ref(), Some(&expected));
        assert_eq!(spec.restart_policy.as_deref(), Some("Never"));
        assert_eq!(spec.termination_grace_period_seconds, Some(30));
        assert_eq!(spec.hostname.as_deref(), Some("th-42"));
    }

    #[test]
    fn pvc_is_gp3_filesystem_and_restores_from_a_volume_snapshot() {
        let config = K8sConfig::default();
        let req = WorkspaceRequest {
            token: "ws-1".parse().unwrap(),
            sandbox: "sb-1".parse().unwrap(),
            size_gb: 60,
            zone: "eu-west-1".parse().unwrap(),
            launch: machine().launch,
            from: Some("harness-snap-s-1".parse().unwrap()),
        };
        let pvc = workspace_pvc(&config, &req, &"harness-ws-ws-1".parse().unwrap());
        let spec = pvc.spec.unwrap();
        assert_eq!(spec.storage_class_name.as_deref(), Some("gp3"));
        assert_eq!(spec.volume_mode.as_deref(), Some("Filesystem"));
        assert_eq!(spec.access_modes, Some(vec!["ReadWriteOnce".into()]));
        assert_eq!(
            spec.resources.unwrap().requests.unwrap()["storage"],
            Quantity("60Gi".into())
        );
        let source = spec.data_source.unwrap();
        assert_eq!(
            (
                source.api_group.as_deref(),
                source.kind.as_str(),
                source.name.as_str()
            ),
            (
                Some("snapshot.storage.k8s.io"),
                "VolumeSnapshot",
                "harness-snap-s-1"
            )
        );
        let restored = workspace("harness-ws-ws-1", &pvc.metadata.annotations.unwrap()).unwrap();
        assert_eq!(restored.launch, req.launch);
        assert_eq!(restored.from, req.from);
    }

    #[test]
    fn runtime_profile_and_namespace_are_configuration() {
        let config = K8sConfig {
            namespace: "threads-b".into(),
            runtime: RuntimeProfile::kata(),
            node_selector: [("sandbox.example/runtime".into(), "kata".into())].into(),
            ..K8sConfig::default()
        };
        let pod = pod(&config);
        assert_eq!(pod.metadata.namespace.as_deref(), Some("threads-b"));
        let spec = pod.spec.unwrap();
        assert_eq!(spec.runtime_class_name.as_deref(), Some("kata"));
        assert_eq!(spec.host_users, Some(true));
        let container = &spec.containers[0];
        assert_eq!(
            container.security_context.as_ref().unwrap().privileged,
            Some(true)
        );
        assert_eq!(
            container.volume_devices.as_ref().unwrap()[0].device_path,
            "/dev/wrapt-data"
        );
        assert!(
            !container
                .volume_mounts
                .as_ref()
                .unwrap()
                .iter()
                .any(|m| m.mount_path == "/data")
        );
        let req = WorkspaceRequest {
            token: "ws-1".parse().unwrap(),
            sandbox: "sb-1".parse().unwrap(),
            size_gb: 60,
            zone: "eu-west-1".parse().unwrap(),
            launch: machine().launch,
            from: None,
        };
        let pvc = workspace_pvc(&config, &req, &"harness-ws-ws-1".parse().unwrap());
        assert_eq!(pvc.metadata.namespace.as_deref(), Some("threads-b"));
        assert_eq!(pvc.spec.unwrap().volume_mode.as_deref(), Some("Block"));
    }

    #[test]
    fn evicted_failed_and_deleting_pods_are_gone() {
        use k8s_openapi::{api::core::v1::PodStatus, apimachinery::pkg::apis::meta::v1::Time};
        let with_phase = |phase: &str| Pod {
            status: Some(PodStatus {
                phase: Some(phase.into()),
                reason: (phase == "Failed").then(|| "Evicted".into()),
                ..PodStatus::default()
            }),
            ..Pod::default()
        };
        assert_eq!(pod_state(&with_phase("Pending")), PodState::Starting);
        assert_eq!(pod_state(&with_phase("Running")), PodState::Running);
        assert_eq!(pod_state(&with_phase("Failed")), PodState::Gone);
        assert_eq!(pod_state(&with_phase("Succeeded")), PodState::Gone);
        let mut deleting = with_phase("Running");
        deleting.metadata.deletion_timestamp = Some(Time(jiff::Timestamp::UNIX_EPOCH));
        assert_eq!(pod_state(&deleting), PodState::Gone);
    }
}
