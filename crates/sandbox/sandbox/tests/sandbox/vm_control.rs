//! Run explicitly against a threads VM with the real threadd image. No Docker is
//! contacted by normal test runs. Driver forwarding belongs to G8c.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::vm;
use secrecy::SecretString;
use std::sync::Arc;
use wrapt_sandbox::{
    control::{
        core_client::CoreClient,
        worker::{Worker, WorkerOptions},
    },
    provider::{SandboxError, SandboxProvider},
};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S};

#[tokio::test]
#[ignore = "requires the real threads VM and an image with threadd; G8c adds the driver traffic bridge"]
async fn vm_control_start_ready_suspend_resume_finish_purge() -> Result<(), SandboxError> {
    let h = vm::VmWrapt::connect().await?;
    let mut command = fixtures::command();
    command.sandbox = format!("g8c-vm-{}", std::process::id());
    let b = command.binding.as_mut().unwrap();
    b.sandbox = command.sandbox.clone();
    b.repos.clear();
    command.repos.clear();
    let f = fake_core::FakeCore::start(command).await;
    let provider = Arc::new(h.local_provider().await?);
    let core =
        CoreClient::new(&f.url, SecretString::from("fictional-loopback-core-token")).unwrap();
    let mut worker = Worker::new(
        provider.clone(),
        provider.clone(),
        core,
        WorkerOptions::default(),
    );
    let outcome = async {
        worker
            .converge(f.command())
            .await
            .map_err(|_| vm::failure("control start failed"))?;
        vm::check(f.command().state == S::Ready, "control did not reach ready")?;
        for desired in [D::Suspended, D::Running, D::Finished, D::Purged] {
            worker
                .converge(f.desired(desired))
                .await
                .map_err(|_| vm::failure("control lifecycle failed"))?;
        }
        let inventory = provider.inventory().await?;
        let id = f.command().sandbox;
        vm::check(
            !inventory.machines.iter().any(|m| m.sandbox.as_str() == id)
                && !inventory
                    .workspaces
                    .iter()
                    .any(|w| w.sandbox.as_str() == id)
                && !inventory.snapshots.iter().any(|s| s.sandbox.as_str() == id),
            "control purge left resources",
        )
    }
    .await;
    // Only resources named by this fixture are cleaned up after a failed run.
    drop(worker);
    let inventory = provider.inventory().await?;
    let id = f.command().sandbox;
    for machine in inventory
        .machines
        .into_iter()
        .filter(|m| m.sandbox.as_str() == id)
    {
        provider.terminate(&machine.into()).await?;
    }
    for workspace in inventory
        .workspaces
        .into_iter()
        .filter(|w| w.sandbox.as_str() == id)
    {
        provider.delete_workspace(&workspace.id).await?;
    }
    for snapshot in inventory
        .snapshots
        .into_iter()
        .filter(|s| s.sandbox.as_str() == id)
    {
        provider.delete_snapshot(&snapshot.id).await?;
    }
    h.finish(outcome).await
}
