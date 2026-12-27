//! The same lifecycle contract runs against the fake, fake Docker and the real VM.
//!
//! Construct a separate wrapt for every case. Names must be unique across processes
//! and runs, and cleanup must delete only resources owned by that wrapt. Cases
//! attempt cleanup even when a probe or contract check fails.

use std::sync::Arc;

use wrapt_runner_api::provider::*;

pub use crate::suite::{CaseOutcome, CaseResult, Report};
pub use wrapt_runner_api::FileTree;

/// The `SandboxError::Unsupported` feature a `ContractWrapt` returns when a probe the case
/// needs is not offered. `run_suite` reports such a case as not run, never as a pass.
pub const PROBES_UNAVAILABLE: &str = "conformance probes";

/// Backend-specific probes; all file names in a `FileTree` are relative to `/data`.
#[async_trait::async_trait]
pub trait ContractWrapt: Send + Sync {
    fn provider(&self) -> &dyn SandboxProvider;
    /// Open another provider instance without resetting backend resources or tokens.
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError>;
    /// Publish a different, still bootable test image behind this channel and
    /// return its resolved identity. This probe makes current-image-on-resume
    /// observable through the same contract on every backend. Cleanup restores
    /// any shared channel tag that this test changed.
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError>;
    fn unique_token(&self, label: &str) -> ClientToken;
    fn unique_sandbox(&self, label: &str) -> SandboxId;
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError>;
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError>;
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError>;
    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError>;
    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError>;
    async fn cleanup(&self) -> Result<(), SandboxError>;
}

fn check(condition: bool, description: &str) -> Result<(), SandboxError> {
    if condition {
        Ok(())
    } else {
        Err(SandboxError::Backend(format!(
            "provider contract: {description}"
        )))
    }
}

fn launch() -> Result<LaunchSettings, SandboxError> {
    Ok(LaunchSettings {
        size: "4x16".parse()?,
        channel: ImageChannel::Stable,
        thread: Some("TH-42".parse()?),
    })
}

fn request<H: ContractWrapt>(h: &H, label: &str, launch: LaunchSettings) -> ClaimRequest {
    ClaimRequest {
        token: h.unique_token(label),
        sandbox: h.unique_sandbox(label),
        launch,
        zone: None,
    }
}

async fn machine_and_workspace<H: ContractWrapt>(
    h: &H,
    label: &str,
) -> Result<(Machine, Workspace), SandboxError> {
    let machine = h.provider().claim(&request(h, label, launch()?)).await?;
    let workspace = h
        .provider()
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token(label),
            sandbox: machine.sandbox.clone(),
            size_gb: 60,
            zone: machine.zone.clone(),
            launch: machine.launch.clone(),
            from: None,
        })
        .await?;
    Ok((machine, workspace))
}

/// The runner declares snapshots; cases about them are skipped otherwise.
fn declares_snapshots(caps: &Capabilities) -> bool {
    caps.snapshots
}

/// The runner declares runtime files; cases about them are skipped otherwise.
fn declares_runtime_files(caps: &Capabilities) -> bool {
    caps.runtime_files
}

fn is_conflict<T>(result: &Result<T, SandboxError>) -> bool {
    matches!(result, Err(SandboxError::Conflict(_)))
}

fn is_not_found<T>(result: &Result<T, SandboxError>, kind: &str) -> bool {
    matches!(result, Err(SandboxError::NotFound { kind: actual, .. }) if *actual == kind)
}

fn has_content(files: &FileTree, needle: &[u8]) -> bool {
    files
        .values()
        .any(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
}

/// A case may be skipped only when the runner's `Capabilities` declare the feature absent
/// (ADR-0117 section 1). `requires: <predicate>` names that declaration; a runner which
/// declares the feature and fails the case fails the suite.
macro_rules! contract_case {
    ($name:ident, requires: $declared:path, |$h:ident| $body:block) => {
        pub async fn $name<H: ContractWrapt>($h: &H) -> Result<(), SandboxError> {
            if !$declared(&$h.provider().capabilities()) {
                return Ok(());
            }
            let outcome: Result<(), SandboxError> = async $body.await;
            let cleanup = $h.cleanup().await;
            outcome.and(cleanup)
        }
    };
    ($name:ident, |$h:ident| $body:block) => {
        pub async fn $name<H: ContractWrapt>($h: &H) -> Result<(), SandboxError> {
            let outcome: Result<(), SandboxError> = async $body.await;
            let cleanup = $h.cleanup().await;
            outcome.and(cleanup)
        }
    };
}

contract_case!(capabilities_are_coherent, |h| {
    let caps = h.provider().capabilities();
    check(!caps.provider.is_empty(), "provider name is empty")?;
    check(!caps.zones.is_empty(), "zones are empty")?;
    check(!caps.sizes.is_empty(), "accepted sizes are empty")?;
    check(
        caps.max_limits.cpus > 0 && caps.max_limits.memory_mib > 0,
        "effective limits must be positive",
    )?;
    let machine = h.provider().claim(&request(h, "caps", launch()?)).await?;
    check(
        caps.zones.contains(&machine.zone),
        "claimed an unadvertised zone",
    )?;
    check(
        caps.sizes.contains(&machine.launch.size),
        "claimed an unadvertised size",
    )?;
    check(
        machine.limits.cpus > 0
            && machine.limits.cpus <= caps.max_limits.cpus
            && machine.limits.cpus <= machine.launch.size.vcpu(),
        "CPU limit exceeds requested or effective maximum",
    )?;
    check(
        machine.limits.memory_mib > 0
            && machine.limits.memory_mib <= caps.max_limits.memory_mib
            && machine.limits.memory_mib <= u64::from(machine.launch.size.memory_gib()) * 1024,
        "memory limit exceeds requested or effective maximum",
    )?;
    Ok(())
});

contract_case!(claim_is_idempotent, |h| {
    let req = request(h, "claim", launch()?);
    let first = h.provider().claim(&req).await?;
    check(
        first.address.is_none(),
        "a claim must not expose an address before attach",
    )?;
    check(
        !first.image.id.is_empty() && !first.image.reference.is_empty(),
        "claim did not resolve its image",
    )?;
    check(
        h.provider().claim(&req).await? == first,
        "claim retry changed the machine",
    )?;
    check(
        h.fresh_provider().await?.claim(&req).await? == first,
        "claim retry after restart changed the machine",
    )?;
    let mut changes = Vec::new();
    let mut changed = req.clone();
    changed.launch.size = "8x32".parse()?;
    changes.push(changed);
    let mut changed = req.clone();
    changed.launch.channel = ImageChannel::Canary;
    changes.push(changed);
    let mut changed = req.clone();
    changed.launch.thread = Some("TH-43".parse()?);
    changes.push(changed);
    let mut changed = req.clone();
    changed.sandbox = h.unique_sandbox("other");
    changes.push(changed);
    let mut changed = req.clone();
    changed.zone = Some(first.zone.clone());
    changes.push(changed);
    for changed in changes {
        check(
            is_conflict(&h.provider().claim(&changed).await),
            "claim token reused with different arguments must conflict",
        )?;
    }
    Ok(())
});

contract_case!(workspace_is_idempotent, |h| {
    let machine = h
        .provider()
        .claim(&request(h, "workspace", launch()?))
        .await?;
    let req = WorkspaceRequest {
        token: h.unique_token("workspace"),
        sandbox: machine.sandbox.clone(),
        size_gb: 60,
        zone: machine.zone.clone(),
        launch: machine.launch.clone(),
        from: None,
    };
    let first = h.provider().create_workspace(&req).await?;
    check(
        h.provider().create_workspace(&req).await? == first,
        "workspace retry changed the workspace",
    )?;
    check(
        h.fresh_provider().await?.create_workspace(&req).await? == first,
        "workspace retry after restart changed the workspace",
    )?;
    let mut changed = req.clone();
    changed.size_gb = 61;
    check(
        is_conflict(&h.provider().create_workspace(&changed).await),
        "workspace token reused with different arguments must conflict",
    )?;
    Ok(())
});

contract_case!(capacity_is_enforced, |h| {
    let Some(max) = h.provider().capabilities().max_running else {
        return Ok(());
    };
    let mut machines = Vec::new();
    for _ in 0..max {
        machines.push(
            h.provider()
                .claim(&request(h, "capacity", launch()?))
                .await?,
        );
    }
    let extra = request(h, "over-capacity", launch()?);
    check(
        matches!(h.provider().claim(&extra).await, Err(SandboxError::CapacityExhausted { running, max: limit }) if running == max && limit == max),
        "one more claim must exhaust capacity",
    )?;
    if let Some(machine) = machines.first() {
        h.provider().terminate(machine).await?;
        h.provider().claim(&extra).await?;
    }
    Ok(())
});

contract_case!(attach_returns_address_and_launch, |h| {
    let (machine, workspace) = machine_and_workspace(h, "attach").await?;
    let attached = h.provider().attach(&machine, &workspace.id).await?;
    check(attached.address.is_some(), "attach must return an address")?;
    check(
        attached.id == machine.id
            && attached.launch == machine.launch
            && attached.image == machine.image
            && attached.limits == machine.limits,
        "attach changed the machine's launch metadata",
    )?;
    check(
        workspace.launch == attached.launch,
        "workspace lost launch settings",
    )?;
    check(
        h.provider().attach(&machine, &workspace.id).await? == attached,
        "same attach pair is not idempotent",
    )?;
    Ok(())
});

contract_case!(data_survives_suspend, |h| {
    let (machine, workspace) = machine_and_workspace(h, "persistence").await?;
    let attached = h.provider().attach(&machine, &workspace.id).await?;
    h.write_data_file(
        &attached,
        "workspace/persistent.txt",
        b"persistent fictional data",
    )
    .await?;
    h.provider().detach(&attached, &workspace.id).await?;
    h.provider().terminate(&attached).await?;
    let next = h
        .provider()
        .claim(&ClaimRequest {
            token: h.unique_token("resume"),
            sandbox: workspace.sandbox.clone(),
            launch: workspace.launch.clone(),
            zone: Some(workspace.zone.clone()),
        })
        .await?;
    check(next.id != machine.id, "resume must use a fresh claim")?;
    let next = h.provider().attach(&next, &workspace.id).await?;
    check(
        h.read_data_file(&next, "workspace/persistent.txt")
            .await?
            .as_deref()
            == Some(b"persistent fictional data".as_slice()),
        "workspace data did not survive suspend",
    )?;
    Ok(())
});

contract_case!(workspace_attachment_is_exclusive, |h| {
    let (machine, workspace) = machine_and_workspace(h, "exclusive").await?;
    h.provider().attach(&machine, &workspace.id).await?;
    let other = h
        .provider()
        .claim(&request(h, "other-machine", launch()?))
        .await?;
    let result = h
        .fresh_provider()
        .await?
        .attach(&other, &workspace.id)
        .await;
    check(
        matches!(
            result,
            Err(SandboxError::Conflict(_) | SandboxError::Busy(_))
        ),
        "a second machine attached the workspace",
    )?;
    let other_workspace = h
        .provider()
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token("other-workspace"),
            sandbox: machine.sandbox.clone(),
            size_gb: 60,
            zone: machine.zone.clone(),
            launch: machine.launch.clone(),
            from: None,
        })
        .await?;
    check(
        is_conflict(&h.provider().attach(&machine, &other_workspace.id).await),
        "one machine attached two workspaces",
    )?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().attach(&other, &workspace.id).await?;
    Ok(())
});

contract_case!(concurrent_attach_is_exclusive, |h| {
    let (machine, workspace) = machine_and_workspace(h, "race").await?;
    let other = h
        .provider()
        .claim(&request(h, "race-other", launch()?))
        .await?;
    let fresh = h.fresh_provider().await?;
    let (left, right) = tokio::join!(
        h.provider().attach(&machine, &workspace.id),
        fresh.attach(&other, &workspace.id)
    );
    check(
        !(left.is_ok() && right.is_ok()),
        "racing providers both attached a workspace",
    )?;
    for result in [left, right] {
        check(
            matches!(
                result,
                Ok(_) | Err(SandboxError::Conflict(_) | SandboxError::Busy(_))
            ),
            "attach race returned an unexpected error",
        )?;
    }
    Ok(())
});

contract_case!(snapshot_refused_while_attached, requires: declares_snapshots, |h| {
    let (machine, workspace) = machine_and_workspace(h, "snapshot-busy").await?;
    h.provider().attach(&machine, &workspace.id).await?;
    check(
        is_conflict(
            &h.provider()
                .snapshot(&workspace.id, &h.unique_token("snapshot-busy"))
                .await,
        ),
        "snapshot of attached workspace must conflict",
    )?;
    Ok(())
});

contract_case!(snapshot_restores_files_and_launch, requires: declares_snapshots, |h| {
    let (machine, workspace) = machine_and_workspace(h, "restore").await?;
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    h.write_data_file(&machine, "workspace/restored.txt", b"snapshot data")
        .await?;
    h.provider().detach(&machine, &workspace.id).await?;
    let snap = h
        .provider()
        .snapshot(&workspace.id, &h.unique_token("snapshot"))
        .await?;
    check(
        h.snapshot_files(&snap)
            .await?
            .get("workspace/restored.txt")
            .map(Vec::as_slice)
            == Some(b"snapshot data".as_slice()),
        "snapshot lost data",
    )?;
    // Mutating the source must not mutate the point-in-time copy.
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    h.write_data_file(&machine, "workspace/restored.txt", b"later data")
        .await?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().delete_workspace(&workspace.id).await?;
    let restored = h
        .provider()
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token("restored"),
            sandbox: workspace.sandbox.clone(),
            size_gb: workspace.size_gb,
            zone: workspace.zone.clone(),
            launch: workspace.launch.clone(),
            from: Some(snap.clone()),
        })
        .await?;
    check(
        restored.launch == workspace.launch && restored.from.as_ref() == Some(&snap),
        "restored workspace lost provenance or launch settings",
    )?;
    let machine = h.provider().attach(&machine, &restored.id).await?;
    check(
        h.read_data_file(&machine, "workspace/restored.txt")
            .await?
            .as_deref()
            == Some(b"snapshot data".as_slice()),
        "restore did not use the point-in-time snapshot",
    )?;
    let inventory = h.provider().inventory().await?;
    check(
        inventory.snapshots.iter().any(|entry| {
            entry.id == snap
                && entry.launch == workspace.launch
                && entry.source == workspace.id
                && entry.complete
        }),
        "snapshot lost source, completion or launch settings",
    )?;
    Ok(())
});

contract_case!(snapshot_is_idempotent, requires: declares_snapshots, |h| {
    let (machine, workspace) = machine_and_workspace(h, "snapshot-token").await?;
    let token = h.unique_token("snapshot-token");
    let first = h.provider().snapshot(&workspace.id, &token).await?;
    check(
        h.provider().snapshot(&workspace.id, &token).await? == first,
        "snapshot retry changed its id",
    )?;
    check(
        h.fresh_provider()
            .await?
            .snapshot(&workspace.id, &token)
            .await?
            == first,
        "snapshot retry after restart changed its id",
    )?;
    let other = h
        .provider()
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token("other"),
            sandbox: workspace.sandbox.clone(),
            size_gb: 60,
            zone: workspace.zone.clone(),
            launch: workspace.launch.clone(),
            from: None,
        })
        .await?;
    check(
        is_conflict(&h.provider().snapshot(&other.id, &token).await),
        "snapshot token reused for another workspace must conflict",
    )?;
    // Cold suspend deletes the original volume. A retry must still identify the
    // completed snapshot, whose token binding outlives that source volume.
    h.provider().delete_workspace(&workspace.id).await?;
    check(
        h.fresh_provider()
            .await?
            .snapshot(&workspace.id, &token)
            .await?
            == first,
        "snapshot retry after source deletion changed its identity",
    )?;
    h.provider().terminate(&machine).await?;
    h.provider().delete_snapshot(&first).await?;
    h.provider().delete_snapshot(&first).await?;
    check(
        !h.provider()
            .inventory()
            .await?
            .snapshots
            .iter()
            .any(|entry| entry.id == first),
        "deleted snapshot remains in inventory",
    )?;
    Ok(())
});

contract_case!(delete_refuses_attached, |h| {
    let (machine, workspace) = machine_and_workspace(h, "delete").await?;
    h.provider().attach(&machine, &workspace.id).await?;
    check(
        is_conflict(&h.provider().delete_workspace(&workspace.id).await),
        "deleted an attached workspace",
    )?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().delete_workspace(&workspace.id).await?;
    h.provider().delete_workspace(&workspace.id).await?;
    check(
        is_not_found(
            &h.provider().attach(&machine, &workspace.id).await,
            "workspace",
        ),
        "attach of deleted workspace must be NotFound",
    )?;
    Ok(())
});

contract_case!(runtime_files_are_ephemeral, requires: declares_runtime_files, |h| {
    let (machine, workspace) = machine_and_workspace(h, "runtime").await?;
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    let path: RuntimePath = "/run/wrapt/codex-auth/auth.json".parse()?;
    let removable: RuntimePath = "/run/wrapt/claude/auth.json".parse()?;
    let secret = b"fictional-secret-must-stay-on-tmpfs";
    for path in [&path, &removable] {
        h.provider()
            .put_runtime_file(
                &machine,
                RuntimeFile::new(
                    path.clone(),
                    RuntimeOwner::Dev,
                    0o600,
                    secret.to_vec().into(),
                )?,
            )
            .await?;
        check(
            h.read_runtime_file(&machine, path).await?.as_deref() == Some(secret.as_slice()),
            "runtime file is not readable in machine",
        )?;
    }
    check(
        !has_content(&h.workspace_files(&workspace.id).await?, secret),
        "runtime secret leaked into workspace",
    )?;
    h.provider()
        .remove_runtime_files(
            &machine,
            &[removable.clone(), "/run/wrapt/absent".parse()?],
        )
        .await?;
    h.provider()
        .remove_runtime_files(&machine, std::slice::from_ref(&removable))
        .await?;
    check(
        h.read_runtime_file(&machine, &removable).await?.is_none(),
        "remove_runtime_files did not remove file",
    )?;
    h.provider().detach(&machine, &workspace.id).await?;
    let snap = if h.provider().capabilities().snapshots {
        Some(
            h.provider()
                .snapshot(&workspace.id, &h.unique_token("runtime-snap"))
                .await?,
        )
    } else {
        None
    };
    check(
        !has_content(&h.workspace_files(&workspace.id).await?, secret),
        "runtime secret leaked into detached workspace",
    )?;
    if let Some(snap) = &snap {
        check(
            !has_content(&h.snapshot_files(snap).await?, secret),
            "runtime secret leaked into snapshot",
        )?;
    }
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    check(
        h.read_runtime_file(&machine, &path).await?.is_none(),
        "runtime file survived detach and reattach",
    )?;
    h.provider()
        .put_runtime_file(
            &machine,
            RuntimeFile::new(
                path.clone(),
                RuntimeOwner::Root,
                0o400,
                secret.to_vec().into(),
            )?,
        )
        .await?;
    h.provider().terminate(&machine).await?;
    let next = h
        .provider()
        .claim(&request(h, "runtime-resume", workspace.launch.clone()))
        .await?;
    let next = h.provider().attach(&next, &workspace.id).await?;
    check(
        h.read_runtime_file(&next, &path).await?.is_none(),
        "runtime file survived termination",
    )?;
    check(
        !has_content(&h.workspace_files(&workspace.id).await?, secret),
        "termination persisted runtime secret",
    )?;
    Ok(())
});

contract_case!(runtime_validation_precedes_backend, requires: declares_runtime_files, |h| {
    for invalid in [
        "relative",
        "/run/wraptx/a",
        "/run/wrapt",
        "/run/wrapt/",
        "/run/wrapt/../etc/passwd",
        "/run/wrapt//a",
        "/run/wrapt/./a",
        "/run/wrapt/é",
    ] {
        check(
            matches!(
                invalid.parse::<RuntimePath>(),
                Err(SandboxError::InvalidRequest(_))
            ),
            "unsafe runtime path reached backend boundary",
        )?;
    }
    for mode in [0o644, 0o666, 0o777, 0o1700, u32::MAX] {
        check(
            matches!(
                RuntimeFile::new(
                    "/run/wrapt/auth.json".parse()?,
                    RuntimeOwner::Dev,
                    mode,
                    Vec::new().into()
                ),
                Err(SandboxError::InvalidRequest(_))
            ),
            "unsafe runtime mode reached backend boundary",
        )?;
    }
    // No provider method is called: invalid input cannot construct backend arguments.
    Ok(())
});

contract_case!(detach_and_terminate_are_idempotent, |h| {
    let (machine, workspace) = machine_and_workspace(h, "idempotent").await?;
    let path: RuntimePath = "/run/wrapt/auth.json".parse()?;
    check(
        is_conflict(
            &h.provider()
                .put_runtime_file(
                    &machine,
                    RuntimeFile::new(path, RuntimeOwner::Root, 0o600, Vec::new().into())?,
                )
                .await,
        ),
        "runtime file accepted before attach",
    )?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().attach(&machine, &workspace.id).await?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().terminate(&machine).await?;
    h.provider().terminate(&machine).await?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().delete_workspace(&workspace.id).await?;
    h.provider().detach(&machine, &workspace.id).await?;
    Ok(())
});

contract_case!(terminate_preserves_workspace, |h| {
    let (machine, workspace) = machine_and_workspace(h, "crash").await?;
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    h.write_data_file(&machine, "docker/volume.dat", b"survives crash")
        .await?;
    h.provider().terminate(&machine).await?;
    let next = h
        .provider()
        .claim(&request(h, "after-crash", workspace.launch.clone()))
        .await?;
    let next = h.provider().attach(&next, &workspace.id).await?;
    check(
        h.read_data_file(&next, "docker/volume.dat")
            .await?
            .as_deref()
            == Some(b"survives crash".as_slice()),
        "terminate without detach destroyed workspace",
    )?;
    Ok(())
});

contract_case!(inventory_retains_ownership, |h| {
    let (machine, workspace) = machine_and_workspace(h, "inventory").await?;
    let snap = if h.provider().capabilities().snapshots {
        Some(
            h.provider()
                .snapshot(&workspace.id, &h.unique_token("inventory-snap"))
                .await?,
        )
    } else {
        None
    };
    h.provider().attach(&machine, &workspace.id).await?;
    let inventory = h.fresh_provider().await?.inventory().await?;
    check(
        inventory.machines.iter().any(|entry| {
            entry.id == machine.id
                && entry.sandbox == machine.sandbox
                && entry.launch == machine.launch
                && entry.attached_workspace.as_ref() == Some(&workspace.id)
                && entry.running
        }),
        "inventory lost machine metadata or attachment",
    )?;
    check(
        inventory.workspaces.iter().any(|entry| {
            entry.id == workspace.id
                && entry.sandbox == workspace.sandbox
                && entry.launch == workspace.launch
                && entry.attached_to.as_ref() == Some(&machine.id)
        }),
        "inventory lost workspace metadata or attachment",
    )?;
    if let Some(snap) = &snap {
        check(
            inventory.snapshots.iter().any(|entry| {
                entry.id == *snap
                    && entry.sandbox == workspace.sandbox
                    && entry.launch == workspace.launch
                    && entry.source == workspace.id
                    && entry.complete
            }),
            "inventory lost snapshot metadata",
        )?;
    }
    h.provider().detach(&machine, &workspace.id).await?;
    let inventory = h.provider().inventory().await?;
    check(
        inventory.machines.iter().any(|entry| {
            entry.id == machine.id && entry.attached_workspace.is_none() && !entry.running
        }),
        "inventory retained detached machine state",
    )?;
    check(
        inventory
            .workspaces
            .iter()
            .any(|entry| entry.id == workspace.id && entry.attached_to.is_none()),
        "inventory retained workspace attachment",
    )?;
    Ok(())
});

contract_case!(resume_retains_launch_settings, |h| {
    let nondefault = LaunchSettings {
        size: "8x32".parse()?,
        channel: ImageChannel::Canary,
        thread: Some("TH-73".parse()?),
    };
    let machine = h
        .provider()
        .claim(&request(h, "canary", nondefault.clone()))
        .await?;
    let workspace = h
        .provider()
        .create_workspace(&WorkspaceRequest {
            token: h.unique_token("canary-ws"),
            sandbox: machine.sandbox.clone(),
            size_gb: 60,
            zone: machine.zone.clone(),
            launch: nondefault.clone(),
            from: None,
        })
        .await?;
    let machine = h.provider().attach(&machine, &workspace.id).await?;
    h.provider().detach(&machine, &workspace.id).await?;
    h.provider().terminate(&machine).await?;
    // Image and channel assertions are for runners whose environment is an OCI image behind a
    // channel (ADR-0117 section 1); a host runner has none, but still keeps its launch settings.
    let oci = h.provider().capabilities().image == ImageKind::Oci;
    let published = if oci {
        let published = h.publish_channel_image(ImageChannel::Canary).await?;
        check(
            published.id != machine.image.id,
            "image publishing probe did not change the image",
        )?;
        Some(published)
    } else {
        None
    };
    let fresh = h.fresh_provider().await?;
    let inventory = fresh.inventory().await?;
    let stored = inventory
        .workspaces
        .iter()
        .find(|entry| entry.id == workspace.id)
        .ok_or_else(|| {
            SandboxError::Backend("provider contract: workspace missing after restart".into())
        })?;
    check(
        stored.launch == nondefault,
        "restart lost nondefault size or canary channel",
    )?;
    let req = ClaimRequest {
        token: h.unique_token("canary-resume"),
        sandbox: stored.sandbox.clone(),
        launch: stored.launch.clone(),
        zone: Some(stored.zone.clone()),
    };
    let next = fresh.claim(&req).await?;
    check(
        next.launch == nondefault,
        "resume failed to resolve the retained launch settings",
    )?;
    check(
        published.as_ref().is_none_or(|p| next.image == *p),
        "resume failed to resolve the retained channel",
    )?;
    let next = fresh.attach(&next, &workspace.id).await?;
    check(
        next.launch == nondefault,
        "attach lost resumed launch settings",
    )?;
    Ok(())
});

contract_case!(unknown_ids_are_not_found, |h| {
    let (machine, workspace) = machine_and_workspace(h, "unknown").await?;
    let mut unknown = machine.clone();
    unknown.id = format!("harness-m-{}", h.unique_token("missing")).parse()?;
    let missing_ws: WorkspaceId = format!("harness-ws-{}", h.unique_token("missing")).parse()?;
    let missing_snap: SnapshotId = format!("harness-snap-{}", h.unique_token("missing")).parse()?;
    check(
        is_not_found(
            &h.provider().attach(&unknown, &workspace.id).await,
            "machine",
        ),
        "unknown machine attach must be NotFound",
    )?;
    check(
        is_not_found(
            &h.provider().attach(&machine, &missing_ws).await,
            "workspace",
        ),
        "unknown workspace attach must be NotFound",
    )?;
    if h.provider().capabilities().snapshots {
        check(
            is_not_found(
                &h.provider()
                    .snapshot(&missing_ws, &h.unique_token("missing-snap"))
                    .await,
                "workspace",
            ),
            "unknown workspace snapshot must be NotFound",
        )?;
        check(
            is_not_found(
                &h.provider()
                    .create_workspace(&WorkspaceRequest {
                        token: h.unique_token("missing-restore"),
                        sandbox: workspace.sandbox.clone(),
                        size_gb: 60,
                        zone: workspace.zone.clone(),
                        launch: workspace.launch.clone(),
                        from: Some(missing_snap.clone()),
                    })
                    .await,
                "snapshot",
            ),
            "unknown snapshot restore must be NotFound",
        )?;
    }
    if h.provider().capabilities().runtime_files {
        let path: RuntimePath = "/run/wrapt/auth.json".parse()?;
        check(
            is_not_found(
                &h.provider()
                    .put_runtime_file(
                        &unknown,
                        RuntimeFile::new(
                            path.clone(),
                            RuntimeOwner::Dev,
                            0o600,
                            Vec::new().into(),
                        )?,
                    )
                    .await,
                "machine",
            ),
            "unknown runtime machine must be NotFound",
        )?;
        check(
            is_not_found(
                &h.provider().remove_runtime_files(&unknown, &[path]).await,
                "machine",
            ),
            "unknown runtime removal machine must be NotFound",
        )?;
    }
    h.provider().detach(&unknown, &missing_ws).await?;
    h.provider().terminate(&unknown).await?;
    h.provider().delete_workspace(&missing_ws).await?;
    if h.provider().capabilities().snapshots {
        h.provider().delete_snapshot(&missing_snap).await?;
    }
    Ok(())
});

/// Runs every case against `h` and reports each one: pass, fail with the error text, skipped
/// because the runner declares the feature absent, or not run because the runner offers no
/// conformance probes the case needs. Cases clean up after themselves, as in the macro form.
pub async fn run_suite<H: ContractWrapt>(h: &H) -> Report {
    let caps = h.provider().capabilities();
    let mut results = Vec::new();
    macro_rules! run_case {
        ($name:ident) => {
            run_case!($name, true, "")
        };
        ($name:ident, $declared:expr, $why:literal) => {{
            let outcome = if $declared {
                match $name(h).await {
                    Ok(()) => CaseOutcome::Pass,
                    Err(SandboxError::Unsupported(PROBES_UNAVAILABLE)) => CaseOutcome::NotRun(
                        "the runner offers no conformance probes this case needs".into(),
                    ),
                    Err(error) => CaseOutcome::Fail(error.to_string()),
                }
            } else {
                CaseOutcome::Skipped($why.into())
            };
            results.push(CaseResult::new(stringify!($name), outcome));
        }};
    }
    run_case!(capabilities_are_coherent);
    run_case!(claim_is_idempotent);
    run_case!(workspace_is_idempotent);
    run_case!(capacity_is_enforced);
    run_case!(attach_returns_address_and_launch);
    run_case!(data_survives_suspend);
    run_case!(workspace_attachment_is_exclusive);
    run_case!(concurrent_attach_is_exclusive);
    run_case!(
        snapshot_refused_while_attached,
        declares_snapshots(&caps),
        "the runner declares snapshots: false"
    );
    run_case!(
        snapshot_restores_files_and_launch,
        declares_snapshots(&caps),
        "the runner declares snapshots: false"
    );
    run_case!(
        snapshot_is_idempotent,
        declares_snapshots(&caps),
        "the runner declares snapshots: false"
    );
    run_case!(delete_refuses_attached);
    run_case!(
        runtime_files_are_ephemeral,
        declares_runtime_files(&caps),
        "the runner declares runtime_files: false"
    );
    run_case!(
        runtime_validation_precedes_backend,
        declares_runtime_files(&caps),
        "the runner declares runtime_files: false"
    );
    run_case!(detach_and_terminate_are_idempotent);
    run_case!(terminate_preserves_workspace);
    run_case!(inventory_retains_ownership);
    run_case!(resume_retains_launch_settings);
    run_case!(unknown_ids_are_not_found);
    Report::from_cases(results)
}

/// Expand into one Tokio test per contract case. The constructor is evaluated in
/// each test and may contain `.await` or `?`. Extra attributes apply to every case.
///
/// ```ignore
/// wrapt_runner_sdk::provider_contract_tests!(VmWrapt::connect().await?, #[ignore = "needs threads VM"]);
/// ```
#[macro_export]
macro_rules! provider_contract_tests {
    (@case $case:ident, $constructor:expr $(, #[$attr:meta])*) => {
        $(#[$attr])*
        #[tokio::test]
        async fn $case() -> Result<(), $crate::provider::SandboxError> {
            let wrapt = $constructor;
            $crate::contract::$case(&wrapt).await
        }
    };
    ($constructor:expr $(, #[$attr:meta])* $(,)?) => {
        $crate::provider_contract_tests!(@case capabilities_are_coherent, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case claim_is_idempotent, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case workspace_is_idempotent, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case capacity_is_enforced, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case attach_returns_address_and_launch, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case data_survives_suspend, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case workspace_attachment_is_exclusive, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case concurrent_attach_is_exclusive, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case snapshot_refused_while_attached, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case snapshot_restores_files_and_launch, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case snapshot_is_idempotent, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case delete_refuses_attached, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case runtime_files_are_ephemeral, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case runtime_validation_precedes_backend, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case detach_and_terminate_are_idempotent, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case terminate_preserves_workspace, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case inventory_retains_ownership, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case resume_retains_launch_settings, $constructor $(, #[$attr])*);
        $crate::provider_contract_tests!(@case unknown_ids_are_not_found, $constructor $(, #[$attr])*);
    };
}
