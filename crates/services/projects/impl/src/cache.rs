//! The principal cache the registry keeps fresh: identity caches a principal (with its project set
//! and the switched-off modules) for 30 s, and the registry evicts it when a membership or a module
//! switch changes (ADR-0112 "Authorization"; plan T4).

use wrapt_core::id::UserId;
use wrapt_identity::Identity;

/// Drops cached principals in this process.
pub trait PrincipalCache: Send + Sync {
    /// Drops every cached principal of `user`.
    fn evict_user(&self, user: UserId);
    /// Drops every cached principal (a module switch or activation whose users are not known).
    fn evict_all(&self);
}

impl PrincipalCache for Identity {
    fn evict_user(&self, user: UserId) {
        self.evict_projects_for(user);
    }

    fn evict_all(&self) {
        self.evict_projects_all();
    }
}

/// A [`PrincipalCache`] bound after construction: the eviction consumer is registered before
/// identity exists (events are built first), so the composition root registers this handle with
/// the consumer and binds identity to it once identity is built. Until then evictions are no-ops
/// (nothing is cached yet). Cheap to clone; every clone shares the binding.
#[derive(Clone, Default)]
pub struct LatePrincipalCache(
    std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<dyn PrincipalCache>>>>,
);

impl std::fmt::Debug for LatePrincipalCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatePrincipalCache").finish_non_exhaustive()
    }
}

impl LatePrincipalCache {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the cache evictions go to; replaces an earlier binding.
    pub fn bind(&self, cache: std::sync::Arc<dyn PrincipalCache>) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cache);
    }

    fn bound(&self) -> Option<std::sync::Arc<dyn PrincipalCache>> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl PrincipalCache for LatePrincipalCache {
    fn evict_user(&self, user: UserId) {
        if let Some(cache) = self.bound() {
            cache.evict_user(user);
        }
    }

    fn evict_all(&self) {
        if let Some(cache) = self.bound() {
            cache.evict_all();
        }
    }
}
