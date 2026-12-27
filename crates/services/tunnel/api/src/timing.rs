//! Shared console and tunnel intervals and byte limits from AG4 plan D6–D10.

use std::time::Duration;

/// Flush a viewer's terminal output at this interval.
pub const OUTPUT_BATCH_INTERVAL: Duration = Duration::from_millis(16);
/// Flush output when a batch reaches 32 KiB.
pub const OUTPUT_BATCH_BYTES: usize = 32 * 1024;
/// A viewer's bounded queue; overflow triggers a PTY reattach.
pub const VIEWER_BUFFER_BYTES: usize = 1024 * 1024;
/// Both tunnel peers send a heartbeat every 15 seconds.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// Missed heartbeats before closing a tunnel.
pub const HEARTBEAT_MISSED_LIMIT: u32 = 3;
/// Initial ceiling for full-jitter reconnect backoff.
pub const BACKOFF_INITIAL: Duration = Duration::from_millis(250);
/// Maximum ceiling for reconnect backoff.
pub const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// Batch re-authorization interval for every live transport and tunnel.
pub const ACCESS_RECHECK_INTERVAL: Duration = Duration::from_secs(20);
/// Timeout of a batch access check.
pub const ACCESS_CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum life of a successful authorization without a fresh check.
pub const AUTHORIZATION_VALIDITY: Duration = Duration::from_secs(45);
/// Close each recording chunk at this interval.
pub const RECORDING_CHUNK_INTERVAL: Duration = Duration::from_secs(60);
/// Close each recording chunk at 1 MiB.
pub const RECORDING_CHUNK_BYTES: usize = 1024 * 1024;
/// Maximum unacknowledged recording spool, with chunk-zero headers pinned.
pub const RECORDING_SPOOL_BYTES: usize = 64 * 1024 * 1024;
/// Client tunnel certificate life, measured from issue time.
pub const TUNNEL_CERT_VALIDITY: Duration = Duration::from_secs(24 * 3600);
/// Renew client certificates at two thirds of their life.
pub const TUNNEL_CERT_RENEW_AFTER: Duration = Duration::from_secs(16 * 3600);
/// Certificate backdating for clock skew.
pub const CERT_CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);
/// OpenSSH user certificate life.
pub const SSH_CERT_VALIDITY: Duration = Duration::from_secs(15 * 60);

/// Endless exponential backoff with an injected full-jitter sampler.
///
/// The sampler receives the current ceiling and should draw uniformly from `0..=ceiling`.
/// This keeps randomness in the caller (and allows deterministic tests). Samples beyond the
/// ceiling are clamped. [`Self::reset`] restarts the ceiling after a successful connection.
pub struct Backoff<R> {
    random: R,
    ceiling: Duration,
}

impl<R: FnMut(Duration) -> Duration> Backoff<R> {
    /// Starts at a 250 ms ceiling using the supplied uniform duration sampler.
    pub fn new(random: R) -> Self {
        Self {
            random,
            ceiling: BACKOFF_INITIAL,
        }
    }

    /// Resets the next ceiling to 250 ms, preserving the random source.
    pub fn reset(&mut self) {
        self.ceiling = BACKOFF_INITIAL;
    }
}

impl<R: FnMut(Duration) -> Duration> Iterator for Backoff<R> {
    type Item = Duration;

    fn next(&mut self) -> Option<Self::Item> {
        let delay = (self.random)(self.ceiling).min(self.ceiling);
        self.ceiling = (self.ceiling * 2).min(BACKOFF_MAX);
        Some(delay)
    }
}
