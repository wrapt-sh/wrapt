//! Shared test support: an in-memory `CallGate` that copies `jobs::rate_limit`'s arithmetic.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod conn;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use secrecy::SecretString;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError};
use wrapt_integrations_stripe::{
    ClientMetrics, Limiter, RetryPolicy, StripeClient, StripeClientConfig,
};

/// One `admit` call as the gate saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct Admission {
    pub at: Timestamp,
    pub key: String,
    pub per_minute: u32,
    pub granted: bool,
}

#[derive(Default)]
struct State {
    /// key -> (tokens, updated_at)
    buckets: HashMap<String, (f64, Timestamp)>,
    admissions: Vec<Admission>,
    outcomes: Vec<CallOutcome>,
    /// Answers returned before the bucket arithmetic is consulted, in order.
    forced: VecDeque<Result<(), ConnectorError>>,
    /// Answered on every call after the queue is empty, when set.
    always: Option<ConnectorError>,
}

/// Token buckets exactly as `jobs::rate_limit`: capacity and refill `per_minute`, created full,
/// the newest `per_minute` caps the tokens, `Wait` is the time to one token.
pub struct MemGate {
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
}

impl MemGate {
    pub fn new(clock: Arc<dyn Clock>) -> Arc<Self> {
        Arc::new(Self {
            clock,
            state: Mutex::new(State::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn force(&self, answer: Result<(), ConnectorError>) {
        self.lock().forced.push_back(answer);
    }

    pub fn always(&self, error: ConnectorError) {
        self.lock().always = Some(error);
    }

    pub fn admissions(&self) -> Vec<Admission> {
        self.lock().admissions.clone()
    }

    pub fn granted(&self) -> Vec<Admission> {
        self.admissions()
            .into_iter()
            .filter(|a| a.granted)
            .collect()
    }

    pub fn outcomes(&self) -> Vec<CallOutcome> {
        self.lock().outcomes.clone()
    }

    pub fn tokens(&self, key: &str) -> Option<f64> {
        self.lock().buckets.get(key).map(|b| b.0)
    }
}

impl std::fmt::Debug for MemGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemGate")
    }
}

const NANOS_PER_MINUTE: f64 = 60.0 * 1_000_000_000.0;

#[async_trait]
impl CallGate for MemGate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        let now = self.clock.now();
        let mut s = self.lock();
        let record = |s: &mut State, granted: bool| {
            s.admissions.push(Admission {
                at: now,
                key: key.to_owned(),
                per_minute,
                granted,
            });
        };
        if let Some(answer) = s.forced.pop_front() {
            record(&mut s, answer.is_ok());
            return answer;
        }
        if let Some(error) = s.always.clone() {
            record(&mut s, false);
            return Err(error);
        }
        let cap = f64::from(per_minute);
        let (tokens, updated) = s.buckets.get(key).copied().unwrap_or((cap, now));
        #[allow(clippy::cast_precision_loss)]
        let elapsed = (now.as_nanosecond() - updated.as_nanosecond()).max(0) as f64;
        let tokens = (tokens + elapsed / NANOS_PER_MINUTE * cap).min(cap);
        let stamp = now.max(updated);
        if tokens >= 1.0 {
            s.buckets.insert(key.to_owned(), (tokens - 1.0, stamp));
            record(&mut s, true);
            Ok(())
        } else {
            s.buckets.insert(key.to_owned(), (tokens, stamp));
            record(&mut s, false);
            let minutes = (1.0 - tokens) / cap;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = (minutes * 60_000.0).ceil().max(1.0) as u64;
            Err(ConnectorError::RateLimited {
                retry_after: Duration::from_millis(ms),
            })
        }
    }

    async fn record(&self, outcome: CallOutcome) {
        self.lock().outcomes.push(outcome);
    }
}

/// A client against `base` (a mock server) with a tiny retry policy, a `MemGate` and the given
/// clock for `fetched_at`.
pub fn client_for(base: &str, clock: Arc<dyn Clock>) -> StripeClient {
    let mut cfg = StripeClientConfig::new(
        SecretString::from("sk_test_dt7a_fake_key_0001".to_owned()),
        "stripe:acme",
    );
    cfg.base_url = base.parse().unwrap();
    cfg.retry = RetryPolicy {
        max_retries: 1,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
    };
    let wall: Arc<dyn Clock> = Arc::new(wrapt_core::time::SystemClock);
    let gate = MemGate::new(wall.clone());
    let limiter = Arc::new(Limiter::new(
        gate as Arc<dyn CallGate>,
        wall,
        cfg.gate_key.clone(),
        cfg.profile,
        cfg.max_wait,
    ));
    StripeClient::new(cfg, limiter, clock, Arc::new(ClientMetrics::default()))
        .unwrap()
        .with_jitter_seed(7)
}

/// A client with its gate and metrics, for tests that read the counters.
pub struct Built {
    pub client: StripeClient,
    pub metrics: Arc<ClientMetrics>,
    pub gate: Arc<MemGate>,
}

/// A client for `base` with `key`, `max_retries` retries of 1-2 ms and the given clock for
/// `fetched_at` (the gate and limiter run on the wall clock).
pub fn build_client(base: &str, key: &str, max_retries: u32, clock: Arc<dyn Clock>) -> Built {
    let mut cfg = StripeClientConfig::new(SecretString::from(key.to_owned()), "stripe:acme");
    cfg.base_url = base.parse().unwrap();
    cfg.retry = RetryPolicy {
        max_retries,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
    };
    let wall: Arc<dyn Clock> = Arc::new(wrapt_core::time::SystemClock);
    let gate = MemGate::new(wall.clone());
    let limiter = Arc::new(Limiter::new(
        gate.clone() as Arc<dyn CallGate>,
        wall,
        cfg.gate_key.clone(),
        cfg.profile,
        cfg.max_wait,
    ));
    let metrics = Arc::new(ClientMetrics::default());
    let client = StripeClient::new(cfg, limiter, clock, metrics.clone())
        .unwrap()
        .with_jitter_seed(7);
    Built {
        client,
        metrics,
        gate,
    }
}
