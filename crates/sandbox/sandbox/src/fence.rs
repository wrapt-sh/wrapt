//! Resource fencing by lease epoch (ADR-0117 section 5).
//!
//! A control plane owns a runner profile through a fenced lease whose epoch grows with every
//! takeover. The `local` and `k8s` providers stamp each resource they create with the owner's
//! epoch (`workplace.epoch`, next to the `harness.*` labels) and refuse a mutation of a resource
//! stamped with a higher epoch: an old owner that is still alive, and whose lease was taken over,
//! cannot touch what the new owner created or adopted.
use crate::provider::SandboxError;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// The label (Docker) or annotation (Kubernetes) that carries the owner's epoch.
pub const EPOCH_LABEL: &str = "workplace.epoch";

/// The current lease epoch of one profile, shared between the control loop that learns it from
/// the core, the provider that stamps and checks it and the clients that report it. `0` is "no
/// epoch" (an unfenced process): nothing is stamped and nothing is refused.
#[derive(Clone, Debug, Default)]
pub struct EpochCell(Arc<AtomicU64>);

impl EpochCell {
    /// A cell with no epoch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A cell that already holds `epoch`.
    #[must_use]
    pub fn with(epoch: u64) -> Self {
        let cell = Self::new();
        cell.set(epoch);
        cell
    }

    /// Records the epoch the core granted.
    pub fn set(&self, epoch: u64) {
        self.0.store(epoch, Ordering::SeqCst);
    }

    /// Forgets the epoch (the lease is gone).
    pub fn clear(&self) {
        self.0.store(0, Ordering::SeqCst);
    }

    /// The epoch, when one was granted.
    #[must_use]
    pub fn get(&self) -> Option<u64> {
        match self.0.load(Ordering::SeqCst) {
            0 => None,
            epoch => Some(epoch),
        }
    }

    /// Stamps a resource that is being created.
    pub fn stamp(&self, labels: &mut BTreeMap<String, String>) {
        if let Some(epoch) = self.get() {
            labels.insert(EPOCH_LABEL.into(), epoch.to_string());
        }
    }

    /// `Conflict` when the resource is stamped with a higher epoch than this owner's.
    ///
    /// # Errors
    /// `SandboxError::Conflict` for a resource of a newer owner.
    pub fn check(&self, labels: &BTreeMap<String, String>) -> Result<(), SandboxError> {
        let Some(mine) = self.get() else {
            return Ok(());
        };
        match labels.get(EPOCH_LABEL).and_then(|v| v.parse::<u64>().ok()) {
            Some(stamped) if stamped > mine => Err(SandboxError::Conflict(format!(
                "resource belongs to a newer lease epoch ({stamped} > {mine})"
            ))),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_higher_stamp_is_refused_and_an_unfenced_owner_checks_nothing() {
        let stamped: BTreeMap<_, _> = [(EPOCH_LABEL.to_owned(), "5".to_owned())].into();
        assert!(EpochCell::with(4).check(&stamped).is_err());
        assert!(EpochCell::with(5).check(&stamped).is_ok());
        assert!(EpochCell::with(6).check(&stamped).is_ok());
        assert!(EpochCell::new().check(&stamped).is_ok());
        assert!(EpochCell::with(1).check(&BTreeMap::new()).is_ok());
    }

    #[test]
    fn stamping_writes_the_epoch_only_when_there_is_one() {
        let mut labels = BTreeMap::new();
        EpochCell::new().stamp(&mut labels);
        assert!(labels.is_empty());
        EpochCell::with(3).stamp(&mut labels);
        assert_eq!(labels.get(EPOCH_LABEL).map(String::as_str), Some("3"));
    }
}
