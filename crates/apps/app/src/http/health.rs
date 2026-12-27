//! `GET /api/health` and `GET /api/health/ready` (plan D16): anonymous, inside the standard
//! stack, in the OpenAPI document.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::ErrorCode;
use wrapt_db::Db;
use wrapt_http::{ApiError, ApiRouter};

/// How long readiness waits for the database before it answers 503.
const DATABASE_WAIT: Duration = Duration::from_secs(1);

/// Whether the startup checks have passed. `serve` sets it once `App::startup_checks`
/// succeeded; readiness answers 503 until then. Clones share the flag.
#[derive(Debug, Clone, Default)]
pub struct Readiness {
    flag: Arc<AtomicBool>,
    realtime: Option<wrapt_realtime::Realtime>,
}

impl Readiness {
    /// A flag that is not set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the startup checks as passed.
    pub fn set_ready(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// This flag, which is also not ready until `realtime` is: the tailer has read the head of
    /// the feed and the broadcaster listens (a load balancer must not route a socket to a server
    /// that would miss `notify` frames). Clones made before this call keep the old gate.
    #[must_use]
    pub fn with_realtime(mut self, realtime: wrapt_realtime::Realtime) -> Self {
        self.realtime = Some(realtime);
        self
    }

    /// Whether the startup checks have passed and, when gated, realtime is ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
            && self
                .realtime
                .as_ref()
                .is_none_or(wrapt_realtime::Realtime::is_ready)
    }
}

#[derive(Clone)]
pub(crate) struct HealthState {
    pub(crate) db: Db,
    pub(crate) readiness: Readiness,
    /// Whether `[clickhouse]` resolved to a URL (configuration presence only, never probed).
    pub(crate) clickhouse: bool,
}

/// The body of both health endpoints.
#[derive(Debug, Serialize, ToSchema)]
pub struct Health {
    /// `ok` for liveness, `ready` for readiness.
    #[schema(example = "ok")]
    pub status: String,
}

/// The body of readiness: [`Health`] plus whether the analytics store is configured.
#[derive(Debug, Serialize, ToSchema)]
pub struct Ready {
    /// `ready`.
    #[schema(example = "ready")]
    pub status: String,
    /// `configured` when `[clickhouse]` names a server, else `not_configured`. Configuration
    /// presence only: it is never probed and never a reason for a 503.
    #[schema(example = "not_configured")]
    pub clickhouse: String,
}

/// Liveness: the process answers. It never touches the database.
#[utoipa::path(
    get,
    path = "/api/health",
    operation_id = "health_live",
    tag = "platform",
    security(()),
    responses((status = 200, description = "The process is up", body = Health))
)]
async fn live() -> Json<Health> {
    Json(Health {
        status: "ok".to_owned(),
    })
}

/// Readiness: the startup checks passed and the database answers within one second.
#[utoipa::path(
    get,
    path = "/api/health/ready",
    operation_id = "health_ready",
    tag = "platform",
    security(()),
    responses(
        (status = 200, description = "Ready to serve", body = Ready),
        (status = 503, description = "Starting, or the database does not answer"),
    )
)]
async fn ready(State(state): State<HealthState>) -> Result<Json<Ready>, ApiError> {
    if !state.readiness.is_ready() {
        return Err(unavailable("The server is starting."));
    }
    let probe = sqlx::query("SELECT 1").execute(state.db.pool());
    match tokio::time::timeout(DATABASE_WAIT, probe).await {
        Ok(Ok(_)) => Ok(Json(Ready {
            status: "ready".to_owned(),
            clickhouse: if state.clickhouse {
                "configured"
            } else {
                "not_configured"
            }
            .to_owned(),
        })),
        _ => Err(unavailable("The database does not answer.")),
    }
}

fn unavailable(detail: &'static str) -> ApiError {
    ApiError::from_code(ErrorCode::ServiceUnavailable).with_detail(detail)
}

/// The two health routes over `db` and `readiness`.
pub(crate) fn routes(db: Db, readiness: Readiness, clickhouse: bool) -> ApiRouter {
    ApiRouter::<HealthState>::new()
        .routes(routes!(live))
        .routes(routes!(ready))
        .with_state(HealthState {
            db,
            readiness,
            clickhouse,
        })
}
