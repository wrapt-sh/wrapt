//! [`ConnGuard`]: a pooled connection that is closed, not returned, unless it is released clean.

use std::ops::{Deref, DerefMut};

use sqlx::pool::PoolConnection;
use sqlx::{PgConnection, Postgres};

/// Owns a pooled connection that carries session state (a session advisory lock, a session
/// `lock_timeout`). It is dirty from creation: dropping it, on a cancelled future, an early error
/// or a panic, detaches the connection from the pool and drops it, which closes the socket, so the
/// server releases the lock and the setting. Only [`release`](ConnGuard::release), called after
/// the holder proved the lock released, the settings reset and the transaction ended, returns it
/// to the pool.
///
/// It dereferences to [`PgConnection`].
#[derive(Debug)]
pub struct ConnGuard {
    conn: Option<PoolConnection<Postgres>>,
}

impl ConnGuard {
    /// Takes ownership of `conn`, dirty.
    #[must_use]
    pub fn new(conn: PoolConnection<Postgres>) -> ConnGuard {
        ConnGuard { conn: Some(conn) }
    }

    /// Returns the connection to the pool. Call it only when the connection is clean.
    pub fn release(mut self) {
        drop(self.conn.take());
    }
}

// `conn` is `Some` from `new` until `release` or `drop` consumes the guard, so `expect` cannot fire.
#[allow(clippy::expect_used)]
impl Deref for ConnGuard {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        self.conn
            .as_deref()
            .expect("a live ConnGuard owns its connection")
    }
}

#[allow(clippy::expect_used)]
impl DerefMut for ConnGuard {
    fn deref_mut(&mut self) -> &mut PgConnection {
        self.conn
            .as_deref_mut()
            .expect("a live ConnGuard owns its connection")
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            // Detaching removes it from the pool; dropping the raw connection closes the socket.
            drop(conn.detach());
        }
    }
}
