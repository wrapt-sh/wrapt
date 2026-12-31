//! Contract crate of the tasks module.
#![warn(missing_docs)]

/// Service other modules call to reach tasks.
#[wrapt_core::contract]
pub trait TasksService {
    /// Number of tasks items.
    fn count(&self) -> usize;
}
