//! What the collaboration runtime needs from the platform: the pool, the clock and the module's
//! two seams. The generic form of Notes' `NotesDeps` (settings, realtime configuration and the
//! authenticator join it with the socket, which needs them).

use std::sync::Arc;

use wrapt_core::time::Clock;
use wrapt_db::Db;

use crate::authority::CollabAuthority;
use crate::store::CollabStore;

/// The dependencies of one module's collaboration runtime. The composition root builds it.
#[derive(Clone)]
pub struct CollabDeps {
    /// The application pool.
    pub db: Db,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// The module's tables.
    pub store: Arc<dyn CollabStore>,
    /// The module's access rules.
    pub authority: Arc<dyn CollabAuthority>,
}

impl std::fmt::Debug for CollabDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollabDeps").finish_non_exhaustive()
    }
}
