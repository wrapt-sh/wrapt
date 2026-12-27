use crate::{LogFormat, TelemetryConfig, TelemetryError, init, layer};
use serde_json::Value;
use std::io;
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

struct BufWriter(Arc<Mutex<Vec<u8>>>);

impl io::Write for BufWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Ok(mut v) = self.0.lock() {
            v.extend_from_slice(data);
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Buf {
    type Writer = BufWriter;
    fn make_writer(&'a self) -> Self::Writer {
        BufWriter(Arc::clone(&self.0))
    }
}

impl Buf {
    fn text(&self) -> String {
        let bytes = self.0.lock().map(|v| v.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

fn cfg(format: LogFormat, filter: &str) -> TelemetryConfig {
    TelemetryConfig {
        service_name: "api".into(),
        environment: "test".into(),
        version: "1.2.3".into(),
        log_format: format,
        log_filter: filter.into(),
    }
}

fn capture(c: &TelemetryConfig, f: impl FnOnce()) -> String {
    let buf = Buf::default();
    let l = layer(c, buf.clone()).unwrap_or_else(|e| panic!("{e}"));
    let sub = tracing_subscriber::Registry::default().with(l);
    tracing::subscriber::with_default(sub, f);
    buf.text()
}

#[test]
fn json_lines_carry_all_fields() {
    let out = capture(&cfg(LogFormat::Json, "info"), || {
        let span = tracing::info_span!("request", request_id = "r-1", attempt = 2);
        let _g = span.enter();
        tracing::info!(user = "u1", count = 3, ok = true, "hello world");
    });
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 1, "{out}");
    let v: Value = serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["level"], "INFO");
    assert_eq!(v["target"], "wrapt_telemetry::tests");
    assert_eq!(v["message"], "hello world");
    assert_eq!(v["fields"]["user"], "u1");
    assert_eq!(v["fields"]["count"], 3);
    assert_eq!(v["fields"]["ok"], true);
    assert_eq!(v["span"]["name"], "request");
    assert_eq!(v["span"]["request_id"], "r-1");
    assert_eq!(v["span"]["attempt"], 2);
    assert_eq!(v["service"], "api");
    assert_eq!(v["env"], "test");
    assert_eq!(v["version"], "1.2.3");
    let ts = v["timestamp"].as_str().unwrap_or_default();
    assert!(ts.ends_with('Z'), "{ts}");
    assert!(ts.parse::<jiff::Timestamp>().is_ok(), "{ts}");
}

#[test]
fn json_nested_spans_are_listed_from_root_to_current() {
    let out = capture(&cfg(LogFormat::Json, "info"), || {
        let outer = tracing::info_span!("request", request_id = "r-1");
        let _o = outer.enter();
        let inner = tracing::info_span!("service", key = "T-1");
        let _i = inner.enter();
        tracing::info!("deep");
    });
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    let spans = v["spans"]
        .as_array()
        .unwrap_or_else(|| panic!("no spans: {out}"));
    assert_eq!(spans.len(), 2, "{out}");
    assert_eq!(spans[0]["name"], "request");
    assert_eq!(spans[0]["request_id"], "r-1");
    assert_eq!(spans[1]["name"], "service");
    assert_eq!(spans[1]["key"], "T-1");
    assert_eq!(v["span"]["name"], "service");
    assert_eq!(v["span"]["key"], "T-1");
}

#[test]
fn json_event_without_span_has_no_span_key() {
    let out = capture(&cfg(LogFormat::Json, "info"), || tracing::warn!("x"));
    let v: Value = serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(v["level"], "WARN");
    assert!(v.get("span").is_none());
    assert!(v.get("spans").is_none());
}

#[test]
fn pretty_format_is_not_json() {
    let out = capture(&cfg(LogFormat::Pretty, "info"), || {
        tracing::info!("hello pretty");
    });
    assert!(out.contains("hello pretty"), "{out}");
    assert!(serde_json::from_str::<Value>(out.trim()).is_err(), "{out}");
}

#[test]
fn filter_drops_debug_at_info() {
    let out = capture(&cfg(LogFormat::Json, "info"), || {
        tracing::debug!("hidden");
        tracing::info!("shown");
    });
    assert!(!out.contains("hidden"));
    assert!(out.contains("shown"));
}

#[test]
fn filter_admits_debug_when_configured() {
    let out = capture(&cfg(LogFormat::Json, "debug"), || tracing::debug!("seen"));
    assert!(out.contains("seen"));
}

#[test]
fn invalid_filter_is_typed_error() {
    let buf = Buf::default();
    let r = layer::<tracing_subscriber::Registry, _>(&cfg(LogFormat::Json, "info,[bad"), buf);
    assert!(matches!(r, Err(TelemetryError::InvalidFilter { .. })));
}

fn from_toml(body: &str) -> TelemetryConfig {
    config::Config::builder()
        .add_source(config::File::from_str(body, config::FileFormat::Toml))
        .build()
        .and_then(|c| c.get::<TelemetryConfig>("telemetry"))
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn config_deserialises_with_defaults() {
    let c = from_toml("[telemetry]\nservice_name = \"api\"\n");
    assert_eq!(c.service_name, "api");
    assert_eq!(c.log_format, LogFormat::Pretty);
    assert_eq!(c.log_filter, "info");
    assert_eq!(
        c,
        TelemetryConfig {
            service_name: "api".into(),
            ..TelemetryConfig::default()
        }
    );
}

#[test]
fn config_deserialises_full_section() {
    let c = from_toml(
        "[telemetry]\nservice_name = \"api\"\nenvironment = \"prod\"\nversion = \"9\"\nlog_format = \"json\"\nlog_filter = \"warn\"\n",
    );
    assert_eq!(c.log_format, LogFormat::Json);
    assert_eq!(c.environment, "prod");
    assert_eq!(c.version, "9");
    assert_eq!(c.log_filter, "warn");
}

#[test]
fn telemetry_section_typo_fails() {
    let r = config::Config::builder()
        .add_source(config::File::from_str(
            "[telemetry]\nlog_fromat = \"json\"\n",
            config::FileFormat::Toml,
        ))
        .build()
        .and_then(|c| c.get::<TelemetryConfig>("telemetry"));
    assert!(r.is_err());
}

/// Only test that installs a global subscriber (own process under nextest).
#[test]
fn init_succeeds_once_then_reports_already_initialized() {
    let c = cfg(LogFormat::Json, "info");
    assert!(init(&c).is_ok());
    assert!(matches!(init(&c), Err(TelemetryError::AlreadyInitialized)));
}

/// Emits one event per case; each carries its case name as the message.
fn emit_rmcp_cases() {
    tracing::debug!(target: "rmcp::service", "rmcp-service-debug");
    tracing::trace!(target: "rmcp::service", "rmcp-service-trace");
    tracing::debug!(target: "rmcp", "rmcp-root-debug");
    tracing::trace!(target: "rmcp::transport::streamable_http_server", "rmcp-deep-trace");
    tracing::info!(target: "rmcp::service", "rmcp-service-info");
    tracing::warn!(target: "rmcp::service", "rmcp-service-warn");
    tracing::error!(target: "rmcp", "rmcp-root-error");
    tracing::debug!(target: "rmcp_other", "rmcpother-debug");
    tracing::debug!(target: "wrapt_mcp::gateway", "gateway-debug");
    tracing::trace!(target: "wrapt_mcp::gateway", "gateway-trace");
}

#[test]
fn content_bearing_and_silent_targets_are_listed() {
    assert_eq!(crate::CONTENT_BEARING_TARGETS, ["rmcp"]);
    assert_eq!(
        crate::SILENT_TARGETS,
        [
            "webauthn_rs_core",
            "webauthn_rs",
            "webauthn_rs_proto",
            "webauthn_attestation_ca"
        ]
    );
}

#[test]
fn no_log_filter_re_enables_rmcp_below_warn() {
    // (filter, whether other targets' debug events pass it)
    for (filter, others) in [
        ("trace", true),
        ("rmcp=trace", false),
        ("debug,rmcp=trace", true),
        ("rmcp::service=trace,trace", true),
    ] {
        for format in [LogFormat::Json, LogFormat::Pretty] {
            let out = capture(&cfg(format, filter), emit_rmcp_cases);
            for dropped in [
                "rmcp-service-debug",
                "rmcp-service-trace",
                "rmcp-root-debug",
                "rmcp-deep-trace",
                "rmcp-service-info",
            ] {
                assert!(!out.contains(dropped), "{filter}: {dropped} leaked:\n{out}");
            }
            let mut kept = vec!["rmcp-service-warn", "rmcp-root-error"];
            if others {
                kept.extend(["rmcpother-debug", "gateway-debug"]);
            }
            for kept in kept {
                assert!(out.contains(kept), "{filter}: {kept} missing:\n{out}");
            }
        }
    }
}

/// One event per level and target of the WebAuthn crates (OS6h P15): they log registration state and
/// credential data at TRACE and DEBUG.
fn emit_webauthn_cases() {
    tracing::trace!(target: "webauthn_rs_core::core", "wa-core-trace");
    tracing::debug!(target: "webauthn_rs_core::attestation", "wa-core-debug");
    tracing::info!(target: "webauthn_rs_core", "wa-core-info");
    tracing::trace!(target: "webauthn_rs", "wa-rs-trace");
    tracing::debug!(target: "webauthn_rs::interface", "wa-rs-debug");
    tracing::debug!(target: "webauthn_rs_proto", "wa-proto-debug");
    tracing::trace!(target: "webauthn_attestation_ca", "wa-ca-trace");
    tracing::warn!(target: "webauthn_rs_core::core", "wa-core-warn");
    tracing::error!(target: "webauthn_rs", "wa-rs-error");
    tracing::error!(target: "webauthn_rs_core::interface", "wa-core-error");
    tracing::debug!(target: "webauthn_rs_other", "waother-debug");
    tracing::debug!(target: "wrapt_identity::passkey", "identity-debug");
}

#[test]
fn the_webauthn_crates_emit_nothing_at_any_level_whatever_the_filter_says() {
    for filter in [
        "trace",
        "webauthn_rs_core=trace",
        "debug,webauthn_rs=trace,webauthn_rs_core=trace",
        "webauthn_attestation_ca::x=trace,trace",
        "error",
    ] {
        for format in [LogFormat::Json, LogFormat::Pretty] {
            let out = capture(&cfg(format, filter), emit_webauthn_cases);
            // Their parser errors carry the input bytes (`error!(?e)`), so even ERROR stays out.
            for dropped in [
                "wa-core-trace",
                "wa-core-debug",
                "wa-core-info",
                "wa-rs-trace",
                "wa-rs-debug",
                "wa-proto-debug",
                "wa-ca-trace",
                "wa-core-warn",
                "wa-rs-error",
                "wa-core-error",
            ] {
                assert!(!out.contains(dropped), "{filter}: {dropped} leaked:\n{out}");
            }
            if filter == "trace" {
                // A longer crate name and our own code keep the configured filter.
                for kept in ["waother-debug", "identity-debug"] {
                    assert!(out.contains(kept), "{filter}: {kept} missing:\n{out}");
                }
            }
        }
    }
}

#[test]
fn the_cap_does_not_change_the_configured_filter_for_other_targets() {
    let out = capture(
        &cfg(LogFormat::Json, "info,wrapt_mcp=error"),
        emit_rmcp_cases,
    );
    assert!(out.contains("rmcp-service-warn"), "{out}");
    assert!(!out.contains("gateway-debug"), "{out}");
    let out = capture(&cfg(LogFormat::Json, "error"), emit_rmcp_cases);
    assert!(
        !out.contains("rmcp-service-warn"),
        "the configured filter still applies:\n{out}"
    );
    assert!(out.contains("rmcp-root-error"), "{out}");
}

#[test]
fn spans_of_a_content_bearing_target_are_dropped_too() {
    let out = capture(&cfg(LogFormat::Json, "trace"), || {
        let span =
            tracing::debug_span!(target: "rmcp::service", "rmcp_request", body = "sentinel-body");
        let _g = span.enter();
        tracing::info!("inside");
    });
    assert!(
        !out.contains("sentinel-body") && !out.contains("rmcp_request"),
        "{out}"
    );
    assert!(out.contains("inside"), "{out}");
}
