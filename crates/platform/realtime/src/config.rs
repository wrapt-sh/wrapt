//! The realtime layer's configuration (KR8 plan section 5, D11): ADR-0005's limits and
//! timings with their defaults, and the consistency rules `validate` enforces.

use std::time::Duration;

use crate::hub::HubConfig;
use crate::outbound::QueueLimits;
use crate::protocol::MAX_SUBSCRIPTIONS;

/// The longest time a revocation may take to reach an open socket (ADR-0009).
pub const REVOCATION_BOUND: Duration = Duration::from_secs(60);

/// Why a [`RealtimeConfig`] is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// A text setting is empty.
    #[error("`{0}` must not be empty")]
    Empty(&'static str),
    /// A number or duration that must be positive is zero.
    #[error("`{0}` must be greater than zero")]
    Zero(&'static str),
    /// Two settings contradict each other.
    #[error("`{smaller}` must be shorter than `{larger}`")]
    Order {
        /// The setting that must be the smaller.
        smaller: &'static str,
        /// The setting that must be the larger.
        larger: &'static str,
    },
    /// A revocation could take longer than ADR-0009 allows (D11).
    #[error(
        "`max_auth_age` ({max_auth_age:?}) plus `credential_cache_ttl` ({ttl:?}) exceeds the \
         revocation bound of {bound:?}"
    )]
    RevocationBound {
        /// How old the last successful authentication may be before the socket closes.
        max_auth_age: Duration,
        /// How long the credential cache may serve a stale answer.
        ttl: Duration,
        /// The bound.
        bound: Duration,
    },
}

/// Sizes and counts (ADR-0005 "Limits").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most active subscriptions of one connection.
    pub max_subscriptions: usize,
    /// Inbound frames per second (a token bucket; excess frames wait).
    pub inbound_per_second: u32,
    /// The longest inbound frame, in bytes.
    pub max_inbound_bytes: usize,
    /// Frames an outbound queue may hold (queued and held together).
    pub queue_frames: usize,
    /// Serialized bytes an outbound queue may hold.
    pub queue_bytes: usize,
    /// Items the feed ring holds.
    pub ring_items: usize,
    /// The most events a resume reads from the database.
    pub replay_db_events: usize,
    /// The most connections one user may hold on this instance.
    pub max_connections_per_user: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_subscriptions: MAX_SUBSCRIPTIONS,
            inbound_per_second: 20,
            max_inbound_bytes: 64 * 1024,
            queue_frames: 2_000,
            queue_bytes: 1 << 20,
            ring_items: 50_000,
            replay_db_events: 5_000,
            max_connections_per_user: 32,
        }
    }
}

/// Durations (ADR-0005 "Keepalive", D11, D12, D13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timings {
    /// How long a new connection may stay silent before its `hello`.
    pub hello_timeout: Duration,
    /// The interval of the server's WebSocket pings.
    pub ping_interval: Duration,
    /// Silence from the client for this long closes the connection (`1001`).
    pub idle_timeout: Duration,
    /// How often a connection re-authenticates with its original credentials.
    pub reauth_interval: Duration,
    /// How old the last successful authentication may get before the socket closes (`1013`).
    pub max_auth_age: Duration,
    /// How long the identity layer's credential cache may serve a stale answer (ADR-0009).
    pub credential_cache_ttl: Duration,
    /// How long an outbound queue may stay full before the connection closes (`4008`).
    pub full_queue_close: Duration,
    /// How long one write to the socket may take before the connection is given up (a peer
    /// that stopped reading cannot hold a connection by blocking its writer).
    pub write_timeout: Duration,
    /// How long a connection that is being closed (a slow consumer, the drain, a revocation,
    /// a protocol error) is given to write its close frame before it ends anyway.
    pub close_grace: Duration,
    /// How long the feed ring keeps an item.
    pub ring_age: Duration,
    /// How often the tailer polls the feed when no wake-up arrives, and ticks the hub.
    pub poll_interval: Duration,
    /// The window in which notifications are batched into one `pg_notify` statement.
    pub broadcast_window: Duration,
    /// The upper bound of the random delay of a `reconnect` frame.
    pub reconnect_spread: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            hello_timeout: Duration::from_secs(10),
            ping_interval: Duration::from_secs(15),
            idle_timeout: Duration::from_secs(45),
            reauth_interval: Duration::from_secs(10),
            max_auth_age: Duration::from_secs(25),
            credential_cache_ttl: Duration::from_secs(30),
            full_queue_close: Duration::from_secs(10),
            write_timeout: Duration::from_secs(10),
            close_grace: Duration::from_secs(1),
            ring_age: Duration::from_secs(10 * 60),
            poll_interval: Duration::from_secs(1),
            broadcast_window: Duration::from_millis(50),
            reconnect_spread: Duration::from_secs(5),
        }
    }
}

/// Everything the realtime layer is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeConfig {
    /// The one origin the SPA is served from (the `Origin` of an upgrade must equal it).
    pub app_origin: String,
    /// The name of the session cookie.
    pub session_cookie: String,
    /// The server's version, sent in `welcome`.
    pub server_version: String,
    /// The oldest client version the server still serves, sent in `welcome`.
    pub min_client_version: String,
    /// Sizes and counts.
    pub limits: Limits,
    /// Durations.
    pub timings: Timings,
}

impl Default for RealtimeConfig {
    /// ADR-0005's limits and timings; the origin, cookie name and versions are placeholders
    /// that the composition root replaces.
    fn default() -> Self {
        Self {
            app_origin: "http://localhost:5173".to_owned(),
            session_cookie: "wrapt_session".to_owned(),
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            min_client_version: "0.0.0".to_owned(),
            limits: Limits::default(),
            timings: Timings::default(),
        }
    }
}

impl RealtimeConfig {
    /// Checks the settings against each other.
    ///
    /// # Errors
    /// [`ConfigError`]: an empty text, a zero limit or duration, a pair of durations in the
    /// wrong order (`ping_interval < idle_timeout`, `reauth_interval < max_auth_age`), or
    /// `max_auth_age + credential_cache_ttl` above the 60 s revocation bound of ADR-0009.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let texts = [
            ("app_origin", &self.app_origin),
            ("session_cookie", &self.session_cookie),
            ("server_version", &self.server_version),
            ("min_client_version", &self.min_client_version),
        ];
        for (name, value) in texts {
            if value.trim().is_empty() {
                return Err(ConfigError::Empty(name));
            }
        }
        let l = &self.limits;
        let counts = [
            ("max_subscriptions", l.max_subscriptions),
            ("inbound_per_second", l.inbound_per_second as usize),
            ("max_inbound_bytes", l.max_inbound_bytes),
            ("queue_frames", l.queue_frames),
            ("queue_bytes", l.queue_bytes),
            ("ring_items", l.ring_items),
            ("replay_db_events", l.replay_db_events),
            ("max_connections_per_user", l.max_connections_per_user),
        ];
        for (name, value) in counts {
            if value == 0 {
                return Err(ConfigError::Zero(name));
            }
        }
        let t = &self.timings;
        let durations = [
            ("hello_timeout", t.hello_timeout),
            ("ping_interval", t.ping_interval),
            ("idle_timeout", t.idle_timeout),
            ("reauth_interval", t.reauth_interval),
            ("max_auth_age", t.max_auth_age),
            ("credential_cache_ttl", t.credential_cache_ttl),
            ("full_queue_close", t.full_queue_close),
            ("write_timeout", t.write_timeout),
            ("close_grace", t.close_grace),
            ("ring_age", t.ring_age),
            ("poll_interval", t.poll_interval),
            ("broadcast_window", t.broadcast_window),
        ];
        for (name, value) in durations {
            if value.is_zero() {
                return Err(ConfigError::Zero(name));
            }
        }
        if t.ping_interval >= t.idle_timeout {
            return Err(ConfigError::Order {
                smaller: "ping_interval",
                larger: "idle_timeout",
            });
        }
        if t.reauth_interval >= t.max_auth_age {
            return Err(ConfigError::Order {
                smaller: "reauth_interval",
                larger: "max_auth_age",
            });
        }
        if t.max_auth_age + t.credential_cache_ttl > REVOCATION_BOUND {
            return Err(ConfigError::RevocationBound {
                max_auth_age: t.max_auth_age,
                ttl: t.credential_cache_ttl,
                bound: REVOCATION_BOUND,
            });
        }
        Ok(())
    }

    /// The outbound queue limits every connection gets.
    #[must_use]
    pub const fn queue_limits(&self) -> QueueLimits {
        QueueLimits {
            frames: self.limits.queue_frames,
            bytes: self.limits.queue_bytes,
            full_close: self.timings.full_queue_close,
        }
    }

    /// The hub's settings.
    #[must_use]
    pub fn hub_config(&self) -> HubConfig {
        HubConfig {
            queue: self.queue_limits(),
            max_subscriptions: self.limits.max_subscriptions,
            ..HubConfig::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_adr_0005s_and_valid() {
        let c = RealtimeConfig::default();
        assert_eq!(c.validate(), Ok(()));
        assert_eq!(c.limits.max_subscriptions, 200);
        assert_eq!(c.limits.inbound_per_second, 20);
        assert_eq!(c.limits.max_inbound_bytes, 64 * 1024);
        assert_eq!(c.limits.queue_frames, 2_000);
        assert_eq!(c.limits.queue_bytes, 1 << 20);
        assert_eq!(c.limits.ring_items, 50_000);
        assert_eq!(c.limits.replay_db_events, 5_000);
        assert_eq!(c.limits.max_connections_per_user, 32);
        assert_eq!(c.timings.hello_timeout, Duration::from_secs(10));
        assert_eq!(c.timings.ping_interval, Duration::from_secs(15));
        assert_eq!(c.timings.idle_timeout, Duration::from_secs(45));
        assert_eq!(c.timings.reauth_interval, Duration::from_secs(10));
        assert_eq!(c.timings.max_auth_age, Duration::from_secs(25));
        assert_eq!(c.timings.credential_cache_ttl, Duration::from_secs(30));
        assert_eq!(c.timings.full_queue_close, Duration::from_secs(10));
        assert_eq!(c.timings.write_timeout, Duration::from_secs(10));
        assert_eq!(c.timings.close_grace, Duration::from_secs(1));
        assert_eq!(c.timings.ring_age, Duration::from_secs(600));
        assert_eq!(c.timings.poll_interval, Duration::from_secs(1));
        assert_eq!(c.timings.broadcast_window, Duration::from_millis(50));
        assert_eq!(c.timings.reconnect_spread, Duration::from_secs(5));
    }

    #[test]
    fn a_revocation_longer_than_sixty_seconds_is_refused() {
        let mut c = RealtimeConfig::default();
        c.timings.max_auth_age = Duration::from_secs(31);
        assert!(matches!(
            c.validate(),
            Err(ConfigError::RevocationBound { .. })
        ));
        c.timings.max_auth_age = Duration::from_secs(30);
        assert_eq!(c.validate(), Ok(()), "exactly 60 s is allowed");
        c.timings.credential_cache_ttl = Duration::from_secs(31);
        assert!(c.validate().is_err());
    }

    #[test]
    fn zero_empty_and_misordered_settings_are_refused() {
        let mut c = RealtimeConfig::default();
        c.limits.ring_items = 0;
        assert_eq!(c.validate(), Err(ConfigError::Zero("ring_items")));

        let mut c = RealtimeConfig::default();
        c.timings.poll_interval = Duration::ZERO;
        assert_eq!(c.validate(), Err(ConfigError::Zero("poll_interval")));

        let mut c = RealtimeConfig::default();
        c.timings.close_grace = Duration::ZERO;
        assert_eq!(c.validate(), Err(ConfigError::Zero("close_grace")));

        let c = RealtimeConfig {
            app_origin: " ".into(),
            ..RealtimeConfig::default()
        };
        assert_eq!(c.validate(), Err(ConfigError::Empty("app_origin")));

        let mut c = RealtimeConfig::default();
        c.timings.idle_timeout = c.timings.ping_interval;
        assert!(matches!(c.validate(), Err(ConfigError::Order { .. })));

        let mut c = RealtimeConfig::default();
        c.timings.reauth_interval = c.timings.max_auth_age;
        assert!(matches!(c.validate(), Err(ConfigError::Order { .. })));
    }

    #[test]
    fn the_hub_and_queue_settings_follow_the_config() {
        let mut c = RealtimeConfig::default();
        c.limits.queue_frames = 7;
        c.limits.queue_bytes = 700;
        c.limits.max_subscriptions = 3;
        c.timings.full_queue_close = Duration::from_secs(2);
        let q = c.queue_limits();
        assert_eq!(
            (q.frames, q.bytes, q.full_close),
            (7, 700, Duration::from_secs(2))
        );
        let h = c.hub_config();
        assert_eq!(h.queue, q);
        assert_eq!(h.max_subscriptions, 3);
    }
}
