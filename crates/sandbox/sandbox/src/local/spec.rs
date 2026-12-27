//! Labels are the durable state; specifications contain no credentials.
use super::{LocalConfig, docker::*, guest::HelperOp};
use crate::provider::*;
use std::collections::BTreeMap;

/// The Docker runtime a Sysbox profile creates thread containers with.
pub const SYSBOX_RUNTIME: &str = "sysbox-runc";

pub fn managed(kind: &str) -> Labels {
    [
        ("harness.managed".into(), "true".into()),
        ("harness.kind".into(), kind.into()),
    ]
    .into()
}

fn base(
    kind: &str,
    token: &ClientToken,
    sandbox: &SandboxId,
    zone: &Zone,
    launch: &LaunchSettings,
) -> Labels {
    let mut labels = managed(kind);
    for (key, value) in [
        ("token", token.to_string()),
        ("sandbox", sandbox.to_string()),
        ("zone", zone.to_string()),
        ("size", launch.size.to_string()),
        ("channel", launch.channel.to_string()),
    ] {
        labels.insert(format!("harness.{key}"), value);
    }
    if let Some(thread) = &launch.thread {
        labels.insert("harness.thread".into(), thread.to_string());
    }
    labels
}

pub fn machine_labels(req: &ClaimRequest, zone: &Zone, image: &ImageRef, limits: Limits) -> Labels {
    let mut labels = base("machine", &req.token, &req.sandbox, zone, &req.launch);
    labels.insert("harness.image-reference".into(), image.reference.clone());
    labels.insert("harness.image-id".into(), image.id.clone());
    labels.insert("harness.cpus".into(), limits.cpus.to_string());
    labels.insert("harness.memory-mib".into(), limits.memory_mib.to_string());
    // None and Some(local) are distinct requests in the provider contract.
    labels.insert(
        "harness.requested-zone".into(),
        req.zone
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
    );
    labels
}

pub fn workspace_labels(req: &WorkspaceRequest) -> Labels {
    let mut labels = base(
        "workspace",
        &req.token,
        &req.sandbox,
        &req.zone,
        &req.launch,
    );
    labels.insert("harness.size_gb".into(), req.size_gb.to_string());
    labels.insert(
        "harness.from".into(),
        req.from
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
    );
    labels
}

pub fn snapshot_labels(ws: &Workspace, token: &ClientToken) -> Labels {
    let mut labels = base("snapshot", token, &ws.sandbox, &ws.zone, &ws.launch);
    labels.insert("harness.source".into(), ws.id.to_string());
    labels
}

pub fn label<'a>(labels: &'a Labels, key: &str) -> Result<&'a str, SandboxError> {
    labels
        .get(&format!("harness.{key}"))
        .map(String::as_str)
        .ok_or_else(|| {
            SandboxError::Backend(format!("managed sandbox resource lacks harness.{key}"))
        })
}

pub fn launch(labels: &Labels) -> Result<LaunchSettings, SandboxError> {
    let channel = match label(labels, "channel")? {
        "stable" => ImageChannel::Stable,
        "canary" => ImageChannel::Canary,
        _ => return Err(SandboxError::Backend("invalid image channel label".into())),
    };
    Ok(LaunchSettings {
        size: label(labels, "size")?.parse()?,
        channel,
        thread: labels
            .get("harness.thread")
            .map(|s| s.parse())
            .transpose()?,
    })
}

pub fn machine(net: &NetworkInfo) -> Result<Machine, SandboxError> {
    let l = &net.labels;
    let id: MachineId = format!("harness-m-{}", label(l, "token")?).parse()?;
    Ok(Machine {
        address: net.containers.get(id.as_str()).copied(),
        id,
        sandbox: label(l, "sandbox")?.parse()?,
        zone: label(l, "zone")?.parse()?,
        launch: launch(l)?,
        limits: Limits {
            cpus: label(l, "cpus")?
                .parse()
                .map_err(|_| SandboxError::Backend("invalid CPU label".into()))?,
            memory_mib: label(l, "memory-mib")?
                .parse()
                .map_err(|_| SandboxError::Backend("invalid memory label".into()))?,
        },
        image: ImageRef {
            reference: label(l, "image-reference")?.into(),
            id: label(l, "image-id")?.into(),
        },
    })
}

pub fn workspace(volume: &VolumeInfo) -> Result<Workspace, SandboxError> {
    let l = &volume.labels;
    Ok(Workspace {
        id: volume.name.parse()?,
        sandbox: label(l, "sandbox")?.parse()?,
        zone: label(l, "zone")?.parse()?,
        launch: launch(l)?,
        size_gb: label(l, "size_gb")?
            .parse()
            .map_err(|_| SandboxError::Backend("invalid workspace size label".into()))?,
        from: match label(l, "from")? {
            "" => None,
            from => Some(from.parse()?),
        },
    })
}

pub fn network(name: String, labels: Labels) -> NetworkSpec {
    // FNV-1a is stable across processes and Rust releases. Keep 40 bits so the
    // bridge fits Linux's 15-character limit and the host guard's hth-* rule.
    let hash = name.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    NetworkSpec {
        name,
        labels,
        internal: false,
        options: [(
            "com.docker.network.bridge.name".into(),
            format!("hth-{:010x}", hash & 0xff_ffff_ffff),
        )]
        .into(),
    }
}

pub fn machine_container(
    config: &LocalConfig,
    m: &Machine,
    ws: &WorkspaceId,
    network: &NetworkInfo,
) -> Result<ContainerSpec, SandboxError> {
    let mut labels = network.labels.clone();
    labels.insert("harness.workspace".into(), ws.to_string());
    let memory = i64::try_from(
        m.limits
            .memory_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| SandboxError::InvalidRequest("memory limit overflow".into()))?,
    )
    .map_err(|_| SandboxError::InvalidRequest("memory limit overflow".into()))?;
    Ok(ContainerSpec {
        name: m.id.to_string(),
        image: m.image.id.clone(),
        hostname: Some(
            m.launch
                .thread
                .as_ref()
                .map(|t| t.to_string().to_ascii_lowercase())
                .unwrap_or_else(|| m.sandbox.to_string()),
        ),
        labels,
        privileged: !config.sysbox,
        runtime: config.sysbox.then(|| SYSBOX_RUNTIME.to_owned()),
        cgroupns_private: true,
        tmpfs: BTreeMap::from([("/run".into(), "".into()), ("/run/lock".into(), "".into())]),
        mounts: vec![VolumeMount {
            volume: ws.to_string(),
            target: "/data".into(),
            read_only: false,
        }],
        network: NetworkAttachment::Named(network.name.clone()),
        memory_bytes: Some(memory),
        memory_swap_bytes: Some(memory),
        nano_cpus: Some(i64::from(m.limits.cpus) * 1_000_000_000),
        cap_add: vec![],
        entrypoint: None,
        cmd: None,
        stop_timeout_secs: Some(config.stop_timeout_secs),
        env: vec![],
    })
}

pub fn helper_container(
    name: String,
    image: String,
    op: &HelperOp,
    mounts: Vec<VolumeMount>,
) -> ContainerSpec {
    let mut labels = managed("helper");
    for mount in &mounts {
        match mount.target.as_str() {
            "/ws" => {
                labels.insert("harness.workspace".into(), mount.volume.clone());
            }
            "/snap" => {
                labels.insert("harness.snapshot".into(), mount.volume.clone());
            }
            _ => {}
        }
    }
    ContainerSpec {
        name,
        image,
        hostname: None,
        labels,
        privileged: false,
        runtime: None,
        cgroupns_private: false,
        tmpfs: BTreeMap::new(),
        mounts,
        network: NetworkAttachment::None,
        memory_bytes: None,
        memory_swap_bytes: None,
        nano_cpus: None,
        cap_add: ["SYS_ADMIN", "MKNOD", "CHOWN", "FOWNER", "DAC_OVERRIDE"]
            .map(String::from)
            .into(),
        entrypoint: Some(vec!["sh".into()]),
        cmd: Some(op.argv().into_iter().skip(1).collect()),
        stop_timeout_secs: None,
        env: vec![],
    }
}
