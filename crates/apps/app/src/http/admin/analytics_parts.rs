//! Which server parts of the analytics plugins this installation has (ADR-0133 section 6). The
//! setups of Revenue, Web, Product and the CRM read it, so it belongs to no plugin and answers
//! whichever of them is on.
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::require_admin;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Problem;
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_revenue::{DbtRunner, RunnerError};

use crate::collector::{CollectorStatus, StatusCell};

/// How long a part may take to answer before it counts as unreachable.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Deps {
    clickhouse: Option<ClickHouse>,
    runner: Arc<dyn DbtRunner>,
    collector: StatusCell,
    public_address: String,
}

pub(super) fn routes(platform: &crate::Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Deps>::new().routes(routes!(analytics_parts));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(Deps {
            clickhouse: platform.clickhouse.clone(),
            runner: crate::modules::revenue::dbt_runner(platform),
            collector: platform.collector.clone(),
            public_address: platform.http.app_origin.trim_end_matches('/').to_owned(),
        })
}

/// One part of the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum PartState {
    /// It is there and answers.
    Ready,
    /// The installation does not have it.
    Missing,
    /// It is set up and does not answer.
    Unreachable,
}

/// The part that receives visits and events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum CollectorState {
    /// It receives them.
    Ready,
    /// The installation does not have it.
    Off,
    /// It is switched on, but the files store has no buckets for its archive.
    ArchiveMissing,
}

/// Whether a visitor's country can be found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum CountryState {
    /// The table in the server's image gives it.
    Table,
    /// Nothing does: every visitor's country is unknown.
    None,
}

/// The server parts of the analytics plugins.
#[derive(Debug, Serialize, ToSchema)]
struct AnalyticsParts {
    /// The analytics store (ClickHouse).
    store: PartState,
    /// The service that calculates revenue.
    revenue: PartState,
    /// The part that receives visits and events.
    collector: CollectorState,
    /// How a visitor's country is found.
    country: CountryState,
    /// The address of this installation; sites forward `/_hx/` to it.
    #[schema(example = "https://wrapt.example")]
    public_address: String,
    /// Whether that address can be reached from the internet, as far as it says: false for this
    /// machine and for a private network.
    public: bool,
}

/// Whether `address` names a host on the internet. A name that only a private network knows cannot
/// be told from a public one, except by its ending.
fn is_public(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Ipv4(ip)) => {
            let shared = ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 64;
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || shared)
        }
        Some(url::Host::Ipv6(ip)) => {
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local())
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.');
            let private = [
                "localhost",
                "local",
                "internal",
                "lan",
                "home.arpa",
                "ts.net",
            ];
            name.contains('.') && !private.iter().any(|end| name.ends_with(&format!(".{end}")))
        }
        None => false,
    }
}

async fn store(clickhouse: Option<&ClickHouse>) -> PartState {
    let Some(clickhouse) = clickhouse else {
        return PartState::Missing;
    };
    match tokio::time::timeout(PATIENCE, clickhouse.ping()).await {
        Ok(Ok(())) => PartState::Ready,
        _ => PartState::Unreachable,
    }
}

async fn revenue(runner: &dyn DbtRunner) -> PartState {
    match tokio::time::timeout(PATIENCE, runner.check()).await {
        Ok(Ok(())) => PartState::Ready,
        Ok(Err(RunnerError::Unavailable)) => PartState::Missing,
        _ => PartState::Unreachable,
    }
}

/// Which server parts the analytics plugins have here. Administrators only.
#[utoipa::path(get,path="/analytics/parts",operation_id="analytics_parts",tag="analytics",
    responses((status=200,description="The parts and their state",body=AnalyticsParts),
    (status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
    (status=403,description="Admin access required",body=Problem,content_type="application/problem+json")))]
async fn analytics_parts(State(s): State<Deps>, cx: Ctx) -> Result<Json<AnalyticsParts>, ApiError> {
    require_admin(cx.principal())?;
    let (store, revenue) = tokio::join!(store(s.clickhouse.as_ref()), revenue(s.runner.as_ref()));
    let (collector, country) = match s.collector.get() {
        CollectorStatus::Off => (CollectorState::Off, CountryState::None),
        CollectorStatus::ArchiveMissing => (CollectorState::ArchiveMissing, CountryState::None),
        CollectorStatus::Ready { countries } => (
            CollectorState::Ready,
            if countries.is_some() {
                CountryState::Table
            } else {
                CountryState::None
            },
        ),
    };
    Ok(Json(AnalyticsParts {
        store,
        revenue,
        collector,
        country,
        public: is_public(&s.public_address),
        public_address: s.public_address,
    }))
}

#[cfg(test)]
mod tests {
    use super::is_public;

    #[test]
    fn an_address_on_the_internet_is_told_from_one_at_home() {
        for address in [
            "https://wrapt.example",
            "https://wrapt.example:8443",
            "http://203.0.113.7:8080",
            "https://[2001:db8::7]",
        ] {
            assert!(is_public(address), "{address}");
        }
        for address in [
            "http://localhost:8080",
            "http://127.0.0.1:8080",
            "http://wrapt.localhost",
            "http://[::1]:8080",
            "http://192.168.1.20",
            "http://10.0.0.4",
            "http://100.100.4.2",
            "http://studio",
            "http://studio.local:8080",
            "https://wrapt.tail1234.ts.net",
            "nonsense",
        ] {
            assert!(!is_public(address), "{address}");
        }
    }
}
