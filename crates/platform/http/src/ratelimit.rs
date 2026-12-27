//! Rate limiting (plan D15, ADR-0004's table).
//!
//! In-process GCRA buckets (`governor`, keyed limiters) per server instance, keyed by
//! `(class, subject)` for authenticated callers and `(class, client IP)` for the others
//! (`unknown` when the server was not given `ConnectInfo`). A request checks every class that
//! applies and is refused by the first that has no capacity: `429 rate_limited` with
//! `Retry-After` (whole seconds, at least 1). Responses carry `RateLimit-Policy` and `RateLimit`
//! (the IETF draft's structured fields) for the class with the least budget left.
//!
//! The daily write cap is not a bucket: it is a fixed-window counter per agent grant and UTC
//! day, dated by the injected [`Clock`](wrapt_core::time::Clock), so an agent can never do more
//! than the cap in one UTC day.

use std::collections::HashMap;
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use axum::middleware::Next;
use axum::response::Response;
use garde::Validate;
use governor::clock::Clock as GovernorClock;
use governor::middleware::StateInformationMiddleware;
use governor::nanos::Nanos;
use governor::state::keyed::DashMapStateStore;
use governor::{Quota, RateLimiter};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::auth::Authenticated;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::time::Timestamp;

use crate::auth::Authentication;
use crate::classify::is_read_class;
use crate::context::RequestInfo;
use crate::error::ApiError;
use crate::layers::{Shared, reject};
use crate::static_site::{Served, is_reserved};

/// Buckets are pruned once per this many requests.
const PRUNE_EVERY: u64 = 1024;

/// A rate: `requests` per `per_seconds`, with room for a burst of `burst` at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RateQuota {
    /// Requests allowed per period.
    #[garde(range(min = 1))]
    pub requests: u32,
    /// The period in seconds.
    #[garde(range(min = 1))]
    pub per_seconds: u32,
    /// How many requests may arrive at once from a full bucket.
    #[garde(range(min = 1))]
    pub burst: u32,
}

impl RateQuota {
    /// A quota of `requests` per `per_seconds` seconds with a burst of `burst`.
    #[must_use]
    pub const fn new(requests: u32, per_seconds: u32, burst: u32) -> Self {
        Self {
            requests,
            per_seconds,
            burst,
        }
    }

    fn quota(self) -> Quota {
        // Validation rejects zeros; the fallbacks only keep this total.
        let requests = self.requests.max(1);
        let period = Duration::from_secs(u64::from(self.per_seconds.max(1))) / requests;
        let burst = std::num::NonZeroU32::new(self.burst).unwrap_or(std::num::NonZeroU32::MIN);
        Quota::with_period(period)
            .unwrap_or_else(|| Quota::per_second(std::num::NonZeroU32::MIN))
            .allow_burst(burst)
    }
}

/// The rate limits (ADR-0004's table are the defaults).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimitConfig {
    /// A cookie session, per user: 50/s, burst 100.
    #[garde(dive)]
    pub session: RateQuota,
    /// A PAT, the CLI or a service account, per principal: 20/s, burst 40.
    #[garde(dive)]
    pub token: RateQuota,
    /// An agent grant, all calls: 300 per minute, burst 20.
    #[garde(dive)]
    pub agent: RateQuota,
    /// An agent grant, writes: 2/s, burst 10.
    #[garde(dive)]
    pub agent_write: RateQuota,
    /// At most this many writes per agent grant per UTC day (default 500).
    #[garde(range(min = 1))]
    pub agent_daily_writes: u32,
    /// Routes under `expensive_prefixes`, per principal: 5/s.
    #[garde(dive)]
    pub expensive: RateQuota,
    /// `/auth/*` without a valid credential, per IP: 10 per minute.
    #[garde(dive)]
    pub anonymous_auth: RateQuota,
    /// Route prefixes of the expensive class (search and analytics queries).
    #[garde(inner(custom(absolute_path)))]
    pub expensive_prefixes: Vec<String>,
    /// Route prefixes of the unauthenticated auth endpoints.
    #[garde(inner(custom(absolute_path)))]
    pub auth_prefixes: Vec<String>,
}

fn absolute_path(value: &str, _ctx: &()) -> garde::Result {
    if value.starts_with('/') && !value.ends_with('/') {
        Ok(())
    } else {
        Err(garde::Error::new("must start with / and not end with /"))
    }
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            session: RateQuota::new(50, 1, 100),
            token: RateQuota::new(20, 1, 40),
            agent: RateQuota::new(300, 60, 20),
            agent_write: RateQuota::new(2, 1, 10),
            agent_daily_writes: 500,
            expensive: RateQuota::new(5, 1, 5),
            anonymous_auth: RateQuota::new(10, 60, 10),
            expensive_prefixes: vec!["/api/v1/search".to_owned(), "/api/v1/analytics".to_owned()],
            auth_prefixes: vec![
                "/auth".to_owned(),
                "/api/v1/auth".to_owned(),
                // The move protocol's handshake: anonymous by nature (OV4f).
                "/api/move/v1/hello".to_owned(),
                "/api/move/v1/claim".to_owned(),
            ],
        }
    }
}

/// The time source of the `governor` buckets: the monotonic clock, or a fake one in tests.
#[derive(Debug, Clone)]
pub(crate) enum LimiterClock {
    Real(std::time::Instant),
    #[cfg(any(test, feature = "testing"))]
    Fake(governor::clock::FakeRelativeClock),
}

impl LimiterClock {
    pub(crate) fn real() -> Self {
        Self::Real(std::time::Instant::now())
    }
}

impl GovernorClock for LimiterClock {
    type Instant = Nanos;

    fn now(&self) -> Nanos {
        match self {
            Self::Real(start) => Nanos::from(start.elapsed()),
            #[cfg(any(test, feature = "testing"))]
            Self::Fake(clock) => clock.now(),
        }
    }
}

type Limiter<K> = RateLimiter<K, DashMapStateStore<K>, LimiterClock, StateInformationMiddleware>;

fn limiter<K: Hash + Eq + Clone>(quota: RateQuota, clock: &LimiterClock) -> Limiter<K> {
    Limiter::<K>::new(quota.quota(), DashMapStateStore::default(), clock.clone())
}

/// What a class has left, for the response headers.
#[derive(Debug, Clone)]
pub(crate) struct Standing {
    class: &'static str,
    quota: u32,
    window_secs: u64,
    remaining: u32,
    reset_secs: u64,
}

/// A refusal: how long to wait, and the exhausted class.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub(crate) retry_after_secs: u64,
    standing: Standing,
}

/// A write charge that was refused (see [`HttpContext::charge_agent_write`](crate::HttpContext)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateRefusal {
    /// Whole seconds to wait before retrying, at least 1.
    pub retry_after_secs: u64,
}

fn ceil_secs(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

/// Every limiter of one server instance.
pub(crate) struct RateLimits {
    clock: LimiterClock,
    config: RateLimitConfig,
    session: Limiter<Uuid>,
    token: Limiter<Uuid>,
    agent: Limiter<Uuid>,
    agent_write: Limiter<Uuid>,
    expensive: Limiter<Uuid>,
    anonymous: Limiter<Option<IpAddr>>,
    anonymous_auth: Limiter<Option<IpAddr>>,
    daily: Mutex<Daily>,
    requests: AtomicU64,
}

#[derive(Default)]
struct Daily {
    day: Option<jiff::civil::Date>,
    counts: HashMap<Uuid, u32>,
}

impl RateLimits {
    pub(crate) fn new(config: &RateLimitConfig, clock: LimiterClock) -> Self {
        Self {
            session: limiter(config.session, &clock),
            token: limiter(config.token, &clock),
            agent: limiter(config.agent, &clock),
            agent_write: limiter(config.agent_write, &clock),
            expensive: limiter(config.expensive, &clock),
            anonymous: limiter(config.session, &clock),
            anonymous_auth: limiter(config.anonymous_auth, &clock),
            daily: Mutex::new(Daily::default()),
            requests: AtomicU64::new(0),
            config: config.clone(),
            clock,
        }
    }

    fn hit<K: Hash + Eq + Clone>(
        &self,
        class: &'static str,
        limiter: &Limiter<K>,
        key: &K,
        quota: RateQuota,
    ) -> Result<Standing, Refusal> {
        match limiter.check_key(key) {
            Ok(snapshot) => {
                let quota = snapshot.quota();
                let burst = quota.burst_size().get();
                let period = quota.replenish_interval();
                let remaining = snapshot.remaining_burst_capacity();
                Ok(Standing {
                    class,
                    quota: burst,
                    window_secs: ceil_secs(period.saturating_mul(burst)).max(1),
                    remaining,
                    reset_secs: ceil_secs(period.saturating_mul(burst.saturating_sub(remaining))),
                })
            }
            Err(not_until) => {
                let retry = ceil_secs(not_until.wait_time_from(self.clock.now())).max(1);
                Err(Refusal {
                    retry_after_secs: retry,
                    standing: Standing {
                        class,
                        quota: quota.burst,
                        window_secs: ceil_secs(
                            quota
                                .quota()
                                .replenish_interval()
                                .saturating_mul(quota.burst),
                        )
                        .max(1),
                        remaining: 0,
                        reset_secs: retry,
                    },
                })
            }
        }
    }

    /// The daily write cap: a fixed-window counter per grant and UTC day.
    fn hit_daily(&self, grant: Uuid, now: Timestamp) -> Result<Standing, Refusal> {
        let cap = self.config.agent_daily_writes;
        let request_day = now.as_jiff().to_zoned(TimeZone::UTC).date();
        let mut daily = self
            .daily
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The stored day only moves forward. A request stamped before the mutex was taken can
        // belong to an earlier day than one already counted; it is counted against the stored
        // (newest) day and never resets anything.
        let today = match daily.day {
            Some(stored) if request_day <= stored => stored,
            _ => {
                daily.day = Some(request_day);
                daily.counts.clear();
                request_day
            }
        };
        let to_midnight = if request_day < today {
            // Measured from the start of the stored day: the full day, never less than 1 s.
            today.to_zoned(TimeZone::UTC).ok().map_or(86_400, |start| {
                seconds_to_next_midnight(today, start.timestamp().into())
            })
        } else {
            seconds_to_next_midnight(today, now)
        };
        let count = daily.counts.entry(grant).or_insert(0);
        let standing = |remaining: u32, reset: u64| Standing {
            class: "agent_daily",
            quota: cap,
            window_secs: 86_400,
            remaining,
            reset_secs: reset,
        };
        if *count >= cap {
            return Err(Refusal {
                retry_after_secs: to_midnight,
                standing: standing(0, to_midnight),
            });
        }
        *count += 1;
        Ok(standing(cap - *count, to_midnight))
    }

    /// Charges one write of an agent: a token of the agent-write bucket and one count of the
    /// daily per-grant cap, exactly as a write-class request would, without touching the
    /// "all calls" bucket. Any other principal is not charged.
    pub(crate) fn charge_agent_write(
        &self,
        who: &Authenticated,
        now: Timestamp,
    ) -> Result<(), RateRefusal> {
        if who.principal.kind != PrincipalKind::Agent {
            return Ok(());
        }
        let subject = who.subject();
        let charged = self
            .hit(
                "agent_write",
                &self.agent_write,
                &subject,
                self.config.agent_write,
            )
            .and_then(|_| self.hit_daily(subject, now));
        charged.map(|_| ()).map_err(|r| RateRefusal {
            retry_after_secs: r.retry_after_secs,
        })
    }

    /// Charges one call of an `expensive` MCP tool: a token of the `expensive` bucket under the
    /// key the layer uses for the REST class (the principal's subject), whatever the principal
    /// kind, and nothing else.
    pub(crate) fn charge_expensive(&self, who: &Authenticated) -> Result<(), RateRefusal> {
        self.hit(
            "expensive",
            &self.expensive,
            &who.subject(),
            self.config.expensive,
        )
        .map(|_| ())
        .map_err(|r| RateRefusal {
            retry_after_secs: r.retry_after_secs,
        })
    }

    /// Checks every class that applies to a request.
    pub(crate) fn check(
        &self,
        who: Option<&Authenticated>,
        ip: Option<IpAddr>,
        write: bool,
        operation: &str,
        now: Timestamp,
    ) -> Result<Standing, Refusal> {
        if self.requests.fetch_add(1, Ordering::Relaxed) % PRUNE_EVERY == PRUNE_EVERY - 1 {
            self.prune();
        }
        let c = &self.config;
        let mut tightest: Option<Standing> = None;
        let mut take = |standing: Standing| {
            if tightest
                .as_ref()
                .is_none_or(|t| standing.remaining < t.remaining)
            {
                tightest = Some(standing);
            }
        };
        match who {
            Some(who) => {
                let subject = who.subject();
                match who.principal.kind {
                    PrincipalKind::Session | PrincipalKind::Ticket => {
                        take(self.hit("session", &self.session, &subject, c.session)?);
                    }
                    PrincipalKind::Pat | PrincipalKind::ServiceAccount | PrincipalKind::System => {
                        take(self.hit("token", &self.token, &subject, c.token)?);
                    }
                    PrincipalKind::Agent => {
                        take(self.hit("agent", &self.agent, &subject, c.agent)?);
                        if write {
                            take(self.hit(
                                "agent_write",
                                &self.agent_write,
                                &subject,
                                c.agent_write,
                            )?);
                            take(self.hit_daily(subject, now)?);
                        }
                    }
                }
                if under_any(&c.expensive_prefixes, operation) {
                    take(self.hit("expensive", &self.expensive, &subject, c.expensive)?);
                }
            }
            None if under_any(&c.auth_prefixes, operation) => {
                take(self.hit(
                    "anonymous_auth",
                    &self.anonymous_auth,
                    &ip,
                    c.anonymous_auth,
                )?);
            }
            None => take(self.hit("anonymous", &self.anonymous, &ip, c.session)?),
        }
        tightest.ok_or_else(never_empty)
    }

    /// Drops the state of buckets that are indistinguishable from fresh ones.
    pub(crate) fn prune(&self) {
        self.session.retain_recent();
        self.token.retain_recent();
        self.agent.retain_recent();
        self.agent_write.retain_recent();
        self.expensive.retain_recent();
        self.anonymous.retain_recent();
        self.anonymous_auth.retain_recent();
    }

    /// How many keys the bucket state holds (tests).
    #[cfg(test)]
    fn live_keys(&self) -> usize {
        self.session.len()
            + self.token.len()
            + self.agent.len()
            + self.agent_write.len()
            + self.expensive.len()
            + self.anonymous.len()
            + self.anonymous_auth.len()
    }
}

/// Every branch of `check` takes a standing, so this is never reached; it keeps `check` total
/// without a panic.
fn never_empty() -> Refusal {
    Refusal {
        retry_after_secs: 1,
        standing: Standing {
            class: "none",
            quota: 1,
            window_secs: 1,
            remaining: 0,
            reset_secs: 1,
        },
    }
}

/// Whether `path` is one of `prefixes` or below one.
fn under_any(prefixes: &[String], path: &str) -> bool {
    prefixes.iter().any(|prefix| {
        path.strip_prefix(prefix.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/') || rest.starts_with(':'))
    })
}

/// Whole seconds from `now` to 00:00:00 UTC of the day after `today` (at least 1).
fn seconds_to_next_midnight(today: jiff::civil::Date, now: Timestamp) -> u64 {
    let next = today
        .tomorrow()
        .ok()
        .and_then(|d| d.to_zoned(TimeZone::UTC).ok())
        .map(|z| z.timestamp());
    let Some(next) = next else {
        return 86_400;
    };
    // `as_second` floors `now`, so the difference is the ceiling of the true remaining time.
    let left = next.as_second().saturating_sub(now.as_jiff().as_second());
    u64::try_from(left).unwrap_or(1).max(1)
}

impl Standing {
    fn apply(&self, headers: &mut HeaderMap) {
        let policy = format!("\"{}\";q={};w={}", self.class, self.quota, self.window_secs);
        let state = format!(
            "\"{}\";r={};t={}",
            self.class, self.remaining, self.reset_secs
        );
        if let Ok(value) = HeaderValue::from_str(&policy) {
            headers.insert(HeaderName::from_static("ratelimit-policy"), value);
        }
        if let Ok(value) = HeaderValue::from_str(&state) {
            headers.insert(HeaderName::from_static("ratelimit"), value);
        }
    }
}

fn client_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip())
}

/// The rate-limit layer: after authentication, before idempotency.
///
/// A `GET` or `HEAD` that no route matched and that lies outside the reserved prefixes may be
/// the web app's own file (a hashed chunk or the shell for a client route). The first page load
/// asks for hundreds of them at once, so the static site's answers are not counted. Such a
/// request is therefore checked after the fallback ran: a response the site served passes
/// uncounted, any other (the 404 problem) is counted as before and replaced by the 429 when
/// the budget is spent. The fallback has no side effects, so running it first changes nothing.
pub(crate) async fn rate_limit(State(shared): State<Shared>, req: Request, next: Next) -> Response {
    let maybe_static = matches!(*req.method(), Method::GET | Method::HEAD)
        && req.extensions().get::<MatchedPath>().is_none()
        && !is_reserved(req.uri().path());
    let info = req.extensions().get::<RequestInfo>().cloned();
    let who = match req.extensions().get::<Authentication>() {
        Some(Authentication::Authenticated(who)) => Some(who.clone()),
        _ => None,
    };
    let operation = info.as_ref().map_or_else(
        || req.uri().path().to_owned(),
        |i| i.classify_path().to_owned(),
    );
    let write = !is_read_class(req.method(), &operation);
    let ip = client_ip(&req);
    let check = || {
        shared.cx.rate_limits().check(
            who.as_deref(),
            ip,
            write,
            &operation,
            shared.cx.clock().now(),
        )
    };
    let refuse = |refusal: Refusal| {
        let error = ApiError::from_code(ErrorCode::RateLimited)
            .with_detail("Too many requests; retry after the time in Retry-After.")
            .with_header(RETRY_AFTER, HeaderValue::from(refusal.retry_after_secs));
        let mut response = reject(info.as_ref(), error);
        refusal.standing.apply(response.headers_mut());
        response
    };
    if maybe_static {
        let mut response = next.run(req).await;
        if response.extensions().get::<Served>().is_some() {
            return response;
        }
        return match check() {
            Ok(standing) => {
                standing.apply(response.headers_mut());
                response
            }
            Err(refusal) => refuse(refusal),
        };
    }
    match check() {
        Ok(standing) => {
            let mut response = next.run(req).await;
            standing.apply(response.headers_mut());
            response
        }
        Err(refusal) => refuse(refusal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use governor::clock::FakeRelativeClock;

    fn limits(config: &RateLimitConfig) -> (RateLimits, FakeRelativeClock) {
        let fake = FakeRelativeClock::default();
        (
            RateLimits::new(config, LimiterClock::Fake(fake.clone())),
            fake,
        )
    }

    #[test]
    fn prefixes_match_whole_segments() {
        let prefixes = vec!["/api/v1/search".to_owned()];
        assert!(under_any(&prefixes, "/api/v1/search"));
        assert!(under_any(&prefixes, "/api/v1/search/{q}"));
        assert!(under_any(&prefixes, "/api/v1/search:query"));
        assert!(!under_any(&prefixes, "/api/v1/searching"));
        assert!(!under_any(&prefixes, "/api/v1"));
    }

    #[test]
    fn the_local_auth_routes_share_the_anonymous_auth_bucket() {
        let config = RateLimitConfig {
            anonymous_auth: RateQuota::new(1, 60, 1),
            ..RateLimitConfig::default()
        };
        let now: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        let ip: Option<IpAddr> = Some("127.0.0.1".parse().unwrap());
        for route in ["/auth/local/sign-in", "/auth/setup/owner"] {
            let (limits, _) = limits(&config);
            assert!(limits.check(None, ip, true, route, now).is_ok());
            assert!(
                limits.check(None, ip, true, route, now).is_err(),
                "{route} is limited as anonymous_auth"
            );
        }
        // Another route is not in that bucket.
        let (limits, _) = limits(&config);
        assert!(limits.check(None, ip, true, "/healthz", now).is_ok());
        assert!(limits.check(None, ip, true, "/healthz", now).is_ok());
    }

    #[test]
    fn midnight_is_counted_in_whole_seconds() {
        let now: Timestamp = "2026-10-20T23:59:59Z".parse().unwrap();
        let today = now.as_jiff().to_zoned(TimeZone::UTC).date();
        assert_eq!(seconds_to_next_midnight(today, now), 1);
        let now: Timestamp = "2026-10-20T00:00:00Z".parse().unwrap();
        let today = now.as_jiff().to_zoned(TimeZone::UTC).date();
        assert_eq!(seconds_to_next_midnight(today, now), 86_400);
    }

    fn pat(subject: Uuid) -> Authenticated {
        use wrapt_core::principal::{Principal, Role};
        Authenticated {
            principal: std::sync::Arc::new(Principal::new(
                wrapt_core::id::UserId::from_uuid(subject),
                Role::Member,
                PrincipalKind::Pat,
            )),
            credential_id: Uuid::now_v7(),
            access_fingerprint: "fp".to_owned(),
            csrf_token: None,
        }
    }

    #[test]
    fn pruning_drops_idle_keys_and_keeps_working_buckets() {
        let config = RateLimitConfig {
            token: RateQuota::new(1, 1, 2),
            ..RateLimitConfig::default()
        };
        let (limits, fake) = limits(&config);
        let now: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        let (idle, busy) = (Uuid::now_v7(), Uuid::now_v7());
        let hit = |subject| limits.check(Some(&pat(subject)), None, false, "/r", now);
        hit(idle).unwrap();
        hit(busy).unwrap();
        assert_eq!(limits.live_keys(), 2);

        // Ten seconds on, `idle` has not been seen since; `busy` empties its bucket.
        fake.advance(Duration::from_secs(10));
        hit(busy).unwrap();
        hit(busy).unwrap();
        limits.prune();
        assert_eq!(limits.live_keys(), 1, "only the working bucket is kept");
        assert!(hit(busy).is_err(), "the depleted bucket still refuses");
    }

    #[test]
    fn the_layer_prunes_every_1024_requests() {
        let config = RateLimitConfig {
            token: RateQuota::new(1000, 1, 1000),
            ..RateLimitConfig::default()
        };
        let (limits, fake) = limits(&config);
        let now: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        let hit = || limits.check(Some(&pat(Uuid::now_v7())), None, false, "/r", now);
        for _ in 0..1000 {
            hit().unwrap();
        }
        assert_eq!(limits.live_keys(), 1000);
        fake.advance(Duration::from_secs(10));
        // The 1024th request prunes the 1000 idle keys before it is counted.
        for _ in 0..24 {
            hit().unwrap();
        }
        assert!(
            limits.live_keys() < 100,
            "idle keys were pruned: {}",
            limits.live_keys()
        );
    }
}
