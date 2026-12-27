//! The image mirror the Docker provider needs (the part of `dev/threads-vm.sh plane-up`).

use crate::error::LimaError;
use crate::tools::Tools;

/// The plane network.
pub const PLANE_NETWORK: &str = "harness-plane-out";
/// The bridge the plane network must use.
pub const PLANE_BRIDGE: &str = "harness-plane0";
/// The mirror container.
pub const MIRROR_CONTAINER: &str = "workplace-mirror";
/// The mirror's data volume.
pub const MIRROR_VOLUME: &str = "workplace-mirror-data";
/// The pinned mirror image (equals `MIRROR_IMAGE` in `dev/threads-vm.sh`; a test compares them).
pub const MIRROR_IMAGE: &str =
    "registry:3@sha256:01cd312e67026f06f5d89c3e133a4a9adc7cb9eeb9b1194e0b2954dfd770efd2";

/// What [`ensure_plane`] did to the mirror.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaneOutcome {
    /// The mirror container did not exist and is created (with its network and volume as needed).
    Created,
    /// The mirror container was stopped and is started.
    Started,
    /// It was running.
    Reused,
}

/// Creates the plane network, the mirror volume and the mirror container when absent, or starts a
/// stopped mirror. Everything runs through `limactl shell <vm> -- docker ...`.
///
/// # Errors
/// [`LimaError::PlaneBridge`] or a failed tool.
pub async fn ensure_plane(tools: &Tools, vm: &str) -> Result<PlaneOutcome, LimaError> {
    if !crate::valid_vm_name(vm) {
        return Err(LimaError::BadArgument(
            "not a Lima instance name".to_owned(),
        ));
    }
    let bridge_format = "{{index .Options \"com.docker.network.bridge.name\"}}";
    let network = tools
        .vm_docker(
            vm,
            &[
                "network",
                "inspect",
                PLANE_NETWORK,
                "--format",
                bridge_format,
            ],
        )
        .await?;
    if network.ok {
        if network.stdout.trim() != PLANE_BRIDGE {
            return Err(LimaError::PlaneBridge);
        }
    } else {
        let bridge = format!("com.docker.network.bridge.name={PLANE_BRIDGE}");
        tools
            .vm_docker_ok(
                vm,
                &[
                    "network",
                    "create",
                    "--driver",
                    "bridge",
                    "--opt",
                    &bridge,
                    "--label",
                    "harness.managed=true",
                    "--label",
                    "harness.kind=plane",
                    PLANE_NETWORK,
                ],
                "docker network create in the VM",
            )
            .await?;
    }
    let container = tools
        .vm_docker(
            vm,
            &[
                "container",
                "inspect",
                MIRROR_CONTAINER,
                "--format",
                "{{.State.Running}}",
            ],
        )
        .await?;
    if container.ok {
        if container.stdout.trim() == "true" {
            return Ok(PlaneOutcome::Reused);
        }
        tools
            .vm_docker_ok(vm, &["start", MIRROR_CONTAINER], "docker start in the VM")
            .await?;
        return Ok(PlaneOutcome::Started);
    }
    let volume = tools
        .vm_docker(vm, &["volume", "inspect", MIRROR_VOLUME])
        .await?;
    if !volume.ok {
        tools
            .vm_docker_ok(
                vm,
                &[
                    "volume",
                    "create",
                    "--label",
                    "harness.managed=true",
                    "--label",
                    "harness.kind=plane",
                    MIRROR_VOLUME,
                ],
                "docker volume create in the VM",
            )
            .await?;
    }
    let mount = format!("{MIRROR_VOLUME}:/var/lib/registry");
    let attach = format!("name={PLANE_NETWORK},gw-priority=10");
    tools
        .vm_docker_ok(
            vm,
            &[
                "run",
                "--detach",
                "--name",
                MIRROR_CONTAINER,
                "--restart",
                "unless-stopped",
                "--label",
                "harness.managed=true",
                "--label",
                "harness.kind=plane",
                "--env",
                "REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io",
                "--volume",
                &mount,
                "--network",
                &attach,
                MIRROR_IMAGE,
            ],
            "docker run of the mirror in the VM",
        )
        .await?;
    Ok(PlaneOutcome::Created)
}
