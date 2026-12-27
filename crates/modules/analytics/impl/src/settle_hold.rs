//! A test seam: holders whose settle answers "not settled" (plan `db-external-calls-analytics`,
//! the ownership rule of the claim modules). Nothing holds in production; a test holds the old
//! holder it takes over and releases it later.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use uuid::Uuid;

static HELD: LazyLock<Mutex<HashSet<Uuid>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Makes the settle of `holder`'s query prefix answer `false` until [`release`].
#[doc(hidden)]
pub fn hold(holder: Uuid) {
    if let Ok(mut held) = HELD.lock() {
        held.insert(holder);
    }
}

/// Lets the settle of `holder` ask ClickHouse again.
#[doc(hidden)]
pub fn release(holder: Uuid) {
    if let Ok(mut held) = HELD.lock() {
        held.remove(&holder);
    }
}

/// Whether a test holds `holder`'s settle at `false`.
pub(crate) fn is_held(holder: Uuid) -> bool {
    HELD.lock().is_ok_and(|held| held.contains(&holder))
}
