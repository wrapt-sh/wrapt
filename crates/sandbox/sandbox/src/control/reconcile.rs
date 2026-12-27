//! Inventory scanning only enqueues observations. The sandbox worker owns all mutations.
use crate::provider::{MachineEntry, SandboxError, SandboxProvider};

pub const RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

pub async fn scan(
    provider: &dyn SandboxProvider,
    mut enqueue: impl FnMut(MachineEntry),
) -> Result<(), SandboxError> {
    for machine in provider.inventory().await?.machines {
        enqueue(machine);
    }
    Ok(())
}
