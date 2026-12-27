//! Real-user monitoring (plan D13): the browser reports Web Vitals; until Product Analytics
//! exists each metric is recorded as a `tracing` event at target `wrapt_shell::rum`
//! (no OpenTelemetry metrics exporter exists yet, ADR-0017). No user identity is recorded.

use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_shell_api::ShellError;

/// The metrics a browser may report.
pub(crate) const NAMES: [&str; 5] = ["LCP", "INP", "CLS", "FCP", "TTFB"];
/// The ratings of Web Vitals.
pub(crate) const RATINGS: [&str; 3] = ["good", "needs-improvement", "poor"];
/// The largest value accepted (milliseconds, or the unitless CLS).
pub(crate) const MAX_VALUE: f64 = 1.0e9;

/// One validated metric.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Metric {
    pub name: String,
    pub value: f64,
    pub rating: Option<String>,
    pub route: String,
}

/// Records `metrics` for a browser session.
///
/// # Errors
/// [`ShellError::Forbidden`] unless `cx` is a browser session.
pub(crate) fn record(cx: &Ctx, metrics: &[Metric]) -> Result<(), ShellError> {
    if cx.principal().kind != PrincipalKind::Session {
        return Err(ShellError::Forbidden);
    }
    for m in metrics {
        tracing::info!(
            target: "wrapt_shell::rum",
            metric = %m.name,
            value = m.value,
            rating = m.rating.as_deref().unwrap_or(""),
            route = %m.route,
            "web vital"
        );
    }
    Ok(())
}
