//! The reconnect policy of the notification socket (ADR-0005 "reconnect with backoff"). No Tauri
//! types, no clock and no randomness of its own: the caller injects both.

use std::time::Duration;

const BASE_MS: u64 = 500;
const MAX_MS: u64 = 30_000;
const STABLE: Duration = Duration::from_secs(60);
/// The longest delay a server `reconnect.after_ms` is trusted for.
const SERVER_MAX_MS: u64 = 300_000;

/// A source of numbers in `[0, 1)`.
pub trait Random {
    fn next_unit(&mut self) -> f64;
}

/// The system random source (`getrandom`). A failure degrades to the top of the range, which only
/// makes the delay longer.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsRandom;

impl Random for OsRandom {
    fn next_unit(&mut self) -> f64 {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            return 0.999_999;
        }
        (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// What to do after the socket closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Authentication ended (4401): do not reconnect.
    Stop,
    /// Reconnect after a backoff delay.
    Retry,
}

/// Close code 4401 stops; every other code (4008, 1012, 1013, normal, none) retries.
#[must_use]
pub const fn classify_close(code: Option<u16>) -> CloseAction {
    match code {
        Some(4401) => CloseAction::Stop,
        _ => CloseAction::Retry,
    }
}

/// Exponential backoff, 0.5 s to 30 s, with full jitter.
#[derive(Debug, Default, Clone)]
pub struct Backoff {
    attempt: u32,
    server_ms: Option<u64>,
}

impl Backoff {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            attempt: 0,
            server_ms: None,
        }
    }

    /// The delay before the next attempt: the server's `after_ms` once when one was given, else a
    /// random delay in `[0, min(30 s, 0.5 s * 2^attempt)]`.
    pub fn next_delay(&mut self, rng: &mut impl Random) -> Duration {
        if let Some(ms) = self.server_ms.take() {
            return Duration::from_millis(ms.min(SERVER_MAX_MS));
        }
        let cap = MAX_MS.min(BASE_MS.saturating_mul(1u64 << self.attempt.min(20)));
        self.attempt = self.attempt.saturating_add(1);
        let unit = rng.next_unit().clamp(0.0, 1.0);
        Duration::from_millis((cap as f64 * unit) as u64)
    }

    /// The server asked for a delay (`reconnect.after_ms`); it applies to the next attempt only.
    pub const fn server_delay(&mut self, after_ms: u64) {
        self.server_ms = Some(after_ms);
    }

    /// A connection that lasted `connected_for` ended; a stable one (60 s) resets the attempts.
    pub fn connection_ended(&mut self, connected_for: Duration) {
        if connected_for >= STABLE {
            self.reset();
        }
    }

    pub const fn reset(&mut self) {
        self.attempt = 0;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A seeded xorshift source: the tests never touch real randomness or time.
    struct Seeded(u64);
    impl Random for Seeded {
        fn next_unit(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Always the top of the range, so the cap is visible.
    struct Max;
    impl Random for Max {
        fn next_unit(&mut self) -> f64 {
            0.999_999_999
        }
    }

    #[test]
    fn delays_stay_within_the_exponential_cap_for_fifty_attempts() {
        let mut backoff = Backoff::new();
        let mut rng = Seeded(0x9E37_79B9_7F4A_7C15);
        for n in 0..50u32 {
            let cap = 30_000u64.min(500u64.saturating_mul(1u64 << n.min(20)));
            let delay = backoff.next_delay(&mut rng);
            assert!(
                delay <= Duration::from_millis(cap),
                "attempt {n}: {delay:?} > {cap}"
            );
        }
    }

    #[test]
    fn the_cap_doubles_from_half_a_second_to_thirty() {
        let mut backoff = Backoff::new();
        let mut rng = Max;
        let delays: Vec<u64> = (0..9)
            .map(|_| u64::try_from(backoff.next_delay(&mut rng).as_millis()).unwrap())
            .collect();
        assert!(delays[0] <= 500 && delays[0] >= 499);
        assert!(delays[1] <= 1000 && delays[1] >= 999);
        assert!(delays[2] <= 2000 && delays[2] >= 1999);
        assert!(delays[8] <= 30_000 && delays[8] >= 29_999);
    }

    #[test]
    fn a_stable_connection_resets_the_attempt_count() {
        let mut backoff = Backoff::new();
        let mut rng = Max;
        for _ in 0..6 {
            backoff.next_delay(&mut rng);
        }
        backoff.connection_ended(Duration::from_secs(60));
        let delay = backoff.next_delay(&mut rng);
        assert!(delay <= Duration::from_millis(500));
    }

    #[test]
    fn a_short_connection_does_not_reset() {
        let mut backoff = Backoff::new();
        let mut rng = Max;
        for _ in 0..4 {
            backoff.next_delay(&mut rng);
        }
        backoff.connection_ended(Duration::from_secs(59));
        let delay = backoff.next_delay(&mut rng);
        assert!(delay > Duration::from_millis(500));
    }

    #[test]
    fn the_server_delay_overrides_the_next_delay_once() {
        let mut backoff = Backoff::new();
        let mut rng = Seeded(7);
        backoff.server_delay(2300);
        assert_eq!(backoff.next_delay(&mut rng), Duration::from_millis(2300));
        assert!(backoff.next_delay(&mut rng) <= Duration::from_millis(1000));
    }

    #[test]
    fn an_absurd_server_delay_is_clamped() {
        let mut backoff = Backoff::new();
        let mut rng = Seeded(7);
        backoff.server_delay(u64::MAX);
        assert_eq!(backoff.next_delay(&mut rng), Duration::from_secs(300));
    }

    #[test]
    fn close_codes_decide_between_stop_and_retry() {
        assert_eq!(classify_close(Some(4401)), CloseAction::Stop);
        assert_eq!(classify_close(Some(4008)), CloseAction::Retry);
        assert_eq!(classify_close(Some(1012)), CloseAction::Retry);
        assert_eq!(classify_close(Some(1013)), CloseAction::Retry);
        assert_eq!(classify_close(Some(1000)), CloseAction::Retry);
        assert_eq!(classify_close(None), CloseAction::Retry);
    }
}
