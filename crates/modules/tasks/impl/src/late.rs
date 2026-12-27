//! Platform handles for registrations constructed before the composition root exists.
use crate::TasksDeps;
use std::sync::{Arc, OnceLock};

/// Tasks dependencies filled once by an app factory in both server and worker roles.
#[derive(Debug, Clone, Default)]
pub struct LateTasks {
    deps: Arc<OnceLock<TasksDeps>>,
    gate: crate::LateTaskGate,
}
impl LateTasks {
    /// An empty handle, safe to give to consumers and condition checks before app construction.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Installs the dependencies once. Returns whether this value was installed.
    pub fn set(&self, deps: TasksDeps) -> bool {
        self.deps.set(deps).is_ok()
    }
    /// The shared proposal gate, bound by the shell adapter.
    #[must_use]
    pub fn gate(&self) -> crate::LateTaskGate {
        self.gate.clone()
    }
    // Handlers retain only their dependency cell. Retaining the gate as well would make
    // a cycle through the shell service and the registry that owns those handlers.
    pub(crate) fn into_handler_deps(self) -> Arc<OnceLock<TasksDeps>> {
        self.deps
    }
    pub(crate) fn get(&self) -> Option<&TasksDeps> {
        self.deps.get()
    }
}
