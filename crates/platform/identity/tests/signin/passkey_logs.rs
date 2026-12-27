//! No passkey secret reaches a log line of ours (OS6h plan T6b, P15): a registration, a sign-in and
//! a step-up run under a subscriber that captures everything at TRACE, and no line written by a
//! `wrapt_*` target holds a challenge, a credential id or key material. The dependency's own
//! lines are covered by the silent-target filter in `wrapt-telemetry`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use sqlx::query_scalar;
use support::passkey::{ORIGIN, env, register, session_cx};
use support::virtual_authenticator::VirtualAuthenticator;
use support::{MAYA, TOM};
use tracing_subscriber::fmt::MakeWriter;
use wrapt_identity::password::SessionRequest;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Every string of 12 characters or more inside `value` (key bytes, ids, names of fields).
fn long_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) if s.len() >= 12 => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|v| long_strings(v, out)),
        Value::Object(m) => m.values().for_each(|v| long_strings(v, out)),
        _ => {}
    }
}

fn challenge_of(options: &impl serde::Serialize) -> String {
    let v = serde_json::to_value(options).unwrap();
    v["publicKey"]["challenge"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_ceremony_at_trace_logs_no_challenge_credential_id_or_key_from_our_code() {
    let f = env().await;
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_target(true)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let mut va = VirtualAuthenticator::new(ORIGIN);
    let mut secrets: Vec<String> = Vec::new();

    // Registration.
    let cx = support::member_cx(&f, MAYA);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    secrets.push(challenge_of(&start.options));
    let response = va.create(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap();
    let _ = register(&f, TOM, &mut VirtualAuthenticator::new(ORIGIN)).await;

    // Sign-in.
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    secrets.push(challenge_of(&start.options));
    let response = va.get(&start.options).unwrap();
    let request = SessionRequest {
        presented: None,
        ip: None,
        user_agent: Some("test-agent"),
    };
    let (session, _) = f
        .identity
        .passkeys()
        .finish_authentication(start.challenge_id, &response, &request)
        .await
        .unwrap();

    // Step-up, and a failed sign-in.
    let step_cx = session_cx(&f, &session).await;
    let step = f
        .identity
        .passkeys()
        .start_step_up(&step_cx, None)
        .await
        .unwrap();
    secrets.push(challenge_of(&step.options));
    let response = va.get(&step.options).unwrap();
    f.identity
        .passkeys()
        .finish_step_up(
            &step_cx,
            session.info.id,
            step.challenge_id,
            &response,
            &request,
        )
        .await
        .unwrap();
    // A failed sign-in: a response made for another origin.
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    secrets.push(challenge_of(&start.options));
    let wrong = va
        .get_for_origin(&start.options, "https://other.example")
        .unwrap();
    f.identity
        .passkeys()
        .finish_authentication(start.challenge_id, &wrong, &request)
        .await
        .unwrap_err();

    // The credential id and the stored key material.
    secrets.push(base64_url(&va.last_credential_id()));
    secrets.push(hex(&va.last_credential_id()));
    let credentials: Vec<Value> = query_scalar("SELECT credential FROM identity.passkey")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    for c in &credentials {
        long_strings(c, &mut secrets);
    }
    let ids: Vec<Vec<u8>> = query_scalar("SELECT credential_id FROM identity.passkey")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    for id in &ids {
        secrets.push(base64_url(id));
        secrets.push(hex(id));
    }
    secrets.retain(|s| s.len() >= 12);
    assert!(secrets.len() >= 6, "the probe has material to look for");

    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(!log.is_empty(), "the subscriber captured the ceremony");
    // Everything not written by the WebAuthn crates themselves: our own events and spans, and the
    // database layer's statement lines. (The crates' lines are dropped by `wrapt-telemetry`.)
    let ours: Vec<&str> = log.lines().filter(|l| !l.contains("webauthn_")).collect();
    assert!(!ours.is_empty(), "there are lines of ours to check");
    for line in &ours {
        for secret in &secrets {
            assert!(
                !line.contains(secret.as_str()),
                "a log line of ours holds secret material: {line}"
            );
        }
    }
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A response whose authenticator data is the marker bytes: the WebAuthn crates fail to parse it and
/// log the parser error, which carries the input (OS6h P15). Runs under the subscriber production
/// builds (`wrapt_telemetry::layer`, debug filter, JSON format), so the capture is what an
/// operator would see.
#[tokio::test]
async fn malformed_authenticator_data_never_reaches_a_production_log_line() {
    use tracing_subscriber::layer::SubscriberExt as _;
    use wrapt_telemetry::{LogFormat, TelemetryConfig};

    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let _ = register(&f, TOM, &mut va).await;

    let marker: Vec<u8> = (0..48u8).map(|i| 0xA0 ^ i.wrapping_mul(7)).collect();
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    let good = va.get(&start.options).unwrap();
    let mut json = serde_json::to_value(&good).unwrap();
    json["response"]["authenticatorData"] = Value::String(base64_url(&marker));
    let bad: webauthn_rs::prelude::PublicKeyCredential = serde_json::from_value(json).unwrap();

    let capture = Capture::default();
    let config = TelemetryConfig {
        service_name: "api".into(),
        environment: "test".into(),
        version: "1".into(),
        log_format: LogFormat::Json,
        log_filter: "debug".into(),
    };
    let layer = wrapt_telemetry::layer(&config, capture.clone()).unwrap();
    let subscriber = tracing_subscriber::Registry::default().with(layer);
    let result = {
        let _guard = tracing::subscriber::set_default(subscriber);
        f.identity
            .passkeys()
            .finish_authentication(
                start.challenge_id,
                &bad,
                &SessionRequest {
                    presented: None,
                    ip: None,
                    user_agent: None,
                },
            )
            .await
    };
    assert!(result.is_err(), "a malformed response is refused");

    let log = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    let decimal = format!("{marker:?}");
    let needles = [
        base64_url(&marker),
        hex(&marker),
        decimal,
        marker
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    ];
    for line in log.lines() {
        for needle in &needles {
            assert!(
                !line.contains(needle.as_str()),
                "a production log line holds the malformed bytes: {line}"
            );
        }
        assert!(
            !line.contains("webauthn_"),
            "a WebAuthn crate wrote a line at all: {line}"
        );
    }
}
