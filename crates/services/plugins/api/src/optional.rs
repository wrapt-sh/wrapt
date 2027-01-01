//! The handle to an optional neighbour (ADR-0115, PL7-0): a late cell for a module's service
//! plus the question "is that module enabled right now?". A module that can live without a
//! neighbour holds an [`Optional`] instead of an `Arc<dyn Service>`; every use goes through
//! [`Optional::get`], which is `None` unless the service is bound and the probe says the module
//! is enabled, and the probe is consulted on every call, so a disable or enable takes effect
//! without a restart.

use std::fmt;
use std::sync::{Arc, OnceLock};

/// Whether a module is enabled right now. The composition root implements it over the plugin
/// gate; the answer may change between two calls.
#[wrapt_core::contract]
pub trait ModuleProbe: Send + Sync {
    /// Whether the module with this namespace (such as `tasks`, `web-analytics` or `mail`) is
    /// enabled. It is a module namespace, not a plugin id: the gate resolves legacy namespaces.
    fn enabled(&self, module_id: &str) -> bool;

    /// Whether the module is on this server at all, switched on or off. A plugin that the server
    /// was built without can be installed while it runs.
    fn installed(&self, module_id: &str) -> bool {
        self.enabled(module_id)
    }
}

/// A probe that says every module is enabled. For unit tests only: a seed or a deployment
/// builds the real probe.
#[derive(Debug, Clone, Copy, Default)]
pub struct AlwaysOn;

impl ModuleProbe for AlwaysOn {
    fn enabled(&self, _module_id: &str) -> bool {
        true
    }
}

/// The late handle to an optional neighbour's service. Clones share one cell.
pub struct Optional<T: ?Sized> {
    module_id: &'static str,
    probe: Arc<dyn ModuleProbe>,
    cell: Arc<OnceLock<Arc<T>>>,
}

impl<T: ?Sized> Clone for Optional<T> {
    fn clone(&self) -> Self {
        Self {
            module_id: self.module_id,
            probe: self.probe.clone(),
            cell: self.cell.clone(),
        }
    }
}

impl<T: ?Sized> Optional<T> {
    /// An unbound handle for the module `module_id`, asking `probe`.
    #[must_use]
    pub fn new(module_id: &'static str, probe: Arc<dyn ModuleProbe>) -> Self {
        Self {
            module_id,
            probe,
            cell: Arc::new(OnceLock::new()),
        }
    }

    /// A handle already bound to `service`.
    #[must_use]
    pub fn bound(module_id: &'static str, probe: Arc<dyn ModuleProbe>, service: Arc<T>) -> Self {
        let handle = Self::new(module_id, probe);
        handle.bind(service);
        handle
    }

    /// Binds the service once. Returns whether this value was bound.
    pub fn bind(&self, service: Arc<T>) -> bool {
        self.cell.set(service).is_ok()
    }

    /// The module this handle is for.
    #[must_use]
    pub fn module_id(&self) -> &'static str {
        self.module_id
    }

    /// The service, when it is bound and the module is enabled now.
    #[must_use]
    pub fn get(&self) -> Option<Arc<T>> {
        if self.probe.enabled(self.module_id) {
            self.cell.get().cloned()
        } else {
            None
        }
    }

    /// Whether [`Optional::get`] would return the service now.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.get().is_some()
    }
}

impl<T: ?Sized> fmt::Debug for Optional<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Optional")
            .field("module", &self.module_id)
            .field("bound", &self.cell.get().is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    trait Greeter: Send + Sync {
        fn hi(&self) -> &'static str;
    }
    struct En;
    impl Greeter for En {
        fn hi(&self) -> &'static str {
            "hi"
        }
    }

    #[derive(Default)]
    struct Flag(AtomicBool);
    impl ModuleProbe for Flag {
        fn enabled(&self, module_id: &str) -> bool {
            module_id == "greet" && self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn unbound_is_none_even_when_enabled() {
        let h: Optional<dyn Greeter> = Optional::new("greet", Arc::new(AlwaysOn));
        assert!(h.get().is_none());
        assert!(!h.is_available());
    }

    #[test]
    fn bound_and_enabled_returns_the_service() {
        let h: Optional<dyn Greeter> = Optional::new("greet", Arc::new(AlwaysOn));
        assert!(h.bind(Arc::new(En)));
        assert_eq!(h.get().map(|g| g.hi()), Some("hi"));
        assert!(!h.bind(Arc::new(En)), "binds once");
    }

    #[test]
    fn bound_but_disabled_is_none_and_the_probe_is_asked_every_time() {
        let flag = Arc::new(Flag::default());
        let h: Optional<dyn Greeter> = Optional::bound("greet", flag.clone(), Arc::new(En));
        assert!(h.get().is_none());
        flag.0.store(true, Ordering::SeqCst);
        assert!(h.get().is_some());
        flag.0.store(false, Ordering::SeqCst);
        assert!(h.get().is_none());
    }

    #[test]
    fn clones_share_the_binding() {
        let h: Optional<dyn Greeter> = Optional::new("greet", Arc::new(AlwaysOn));
        let c = h.clone();
        h.bind(Arc::new(En));
        assert!(c.get().is_some());
    }

    #[test]
    fn the_probe_is_asked_about_the_handles_module() {
        let flag = Arc::new(Flag::default());
        flag.0.store(true, Ordering::SeqCst);
        let other: Optional<dyn Greeter> = Optional::bound("other", flag, Arc::new(En));
        assert!(other.get().is_none());
    }
}
