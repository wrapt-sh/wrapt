//! Building and installing the subscriber.

use crate::json::JsonFormat;
use crate::{LogFormat, TelemetryConfig, TelemetryError};
use tracing::Level;
use tracing::Subscriber;
use tracing_subscriber::filter::{FilterExt, filter_fn};
use tracing_subscriber::fmt::format::JsonFields;
use tracing_subscriber::fmt::{self, MakeWriter};
use tracing_subscriber::layer::Filter;
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Registry};

/// Targets whose events carry request and result content at `DEBUG` and `TRACE` (`rmcp` logs whole
/// MCP requests and results, from its own tasks too). [`layer`] caps them, and their submodules
/// (`rmcp::...`), at `WARN` whatever `log_filter` says, so no filter re-enables them.
pub const CONTENT_BEARING_TARGETS: &[&str] = &["rmcp"];

/// Targets that emit nothing at any level (OS6h): the WebAuthn crates log registration state,
/// responses and credential data, and their parser errors carry the input bytes (`error!(?e)`), so
/// even `ERROR` would put a client's raw authenticator data in a log line. [`layer`] drops them, and
/// their submodules, whatever `log_filter` says. Our own events (`wrapt_identity::passkey`)
/// report a refusal by its reason.
pub const SILENT_TARGETS: &[&str] = &[
    "webauthn_rs_core",
    "webauthn_rs",
    "webauthn_rs_proto",
    "webauthn_attestation_ca",
];

/// Whether `target` is one of `names` or a submodule (`rmcp::service`); a longer name such as
/// `rmcp_other` is not.
fn is_listed(names: &[&str], target: &str) -> bool {
    names.iter().any(|t| {
        target
            .strip_prefix(t)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

/// The fixed cap: everything passes except the content-bearing targets below `WARN` and the silent
/// targets at every level. A second per-layer filter; an event or span must pass this and the
/// configured filter.
fn content_cap<S>() -> impl Filter<S> {
    filter_fn(|meta| {
        let target = meta.target();
        !is_listed(SILENT_TARGETS, target)
            && (!is_listed(CONTENT_BEARING_TARGETS, target) || *meta.level() <= Level::WARN)
    })
}

/// Build the logging layer (format plus filter) writing to `make_writer`.
///
/// # Errors
/// [`TelemetryError::InvalidFilter`] when `cfg.log_filter` does not parse.
///
/// The configured filter is combined with a fixed cap: [`CONTENT_BEARING_TARGETS`] at `WARN` and
/// [`SILENT_TARGETS`] off.
pub fn layer<S, W>(
    cfg: &TelemetryConfig,
    make_writer: W,
) -> Result<Box<dyn Layer<S> + Send + Sync + 'static>, TelemetryError>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let filter =
        EnvFilter::try_new(&cfg.log_filter).map_err(|e| TelemetryError::InvalidFilter {
            filter: cfg.log_filter.clone(),
            reason: e.to_string(),
        })?;
    let boxed: Box<dyn Layer<S> + Send + Sync + 'static> = match cfg.log_format {
        LogFormat::Json => fmt::layer()
            .fmt_fields(JsonFields::new())
            .event_format(JsonFormat {
                service: cfg.service_name.clone(),
                env: cfg.environment.clone(),
                version: cfg.version.clone(),
            })
            .with_writer(make_writer)
            .with_filter(filter.and(content_cap::<S>()))
            .boxed(),
        LogFormat::Pretty => fmt::layer()
            .compact()
            .with_ansi(false)
            .with_writer(make_writer)
            .with_filter(filter.and(content_cap::<S>()))
            .boxed(),
    };
    Ok(boxed)
}

/// Install the global subscriber writing to stdout.
///
/// # Errors
/// [`TelemetryError::InvalidFilter`] or [`TelemetryError::AlreadyInitialized`].
pub fn init(cfg: &TelemetryConfig) -> Result<(), TelemetryError> {
    let layer = layer(cfg, std::io::stdout)?;
    tracing::subscriber::set_global_default(Registry::default().with(layer))
        .map_err(|_| TelemetryError::AlreadyInitialized)
}
