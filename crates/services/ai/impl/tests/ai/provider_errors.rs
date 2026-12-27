#![allow(clippy::unwrap_used)]

use crate::support;

use serde_json::json;
use std::{
    io::Write,
    sync::{Arc, Mutex},
    time::Duration,
};
use support::{KEY, provider, request};
use tracing::instrument::WithSubscriber;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
use wrapt_ai::provider::{ErrorClass, Provider};
use wrapt_ai_api::AiError;

#[tokio::test]
async fn all_rate_limit_headers_request_id_and_retry_after_are_parsed() {
    let server = MockServer::start().await;
    let mut response = ResponseTemplate::new(429)
        .insert_header("retry-after", "7")
        .insert_header("request-id", "req_sample")
        .set_body_json(json!({"type":"error","error":{"type":"rate_limit_error","message":KEY}}));
    for prefix in ["requests", "tokens", "input-tokens", "output-tokens"] {
        for (suffix, value) in [
            ("limit", "100"),
            ("remaining", "20"),
            ("reset", "2026-10-25T12:34:56.789Z"),
        ] {
            response = response.insert_header(
                format!("anthropic-ratelimit-{prefix}-{suffix}").as_str(),
                value,
            );
        }
    }
    Mock::given(method("POST"))
        .respond_with(response)
        .mount(&server)
        .await;
    let error = provider(&server.uri()).send(&request()).await.unwrap_err();
    assert_eq!(error.class, ErrorClass::RateLimited);
    assert_eq!(error.status, Some(429));
    assert_eq!(error.error_type.as_deref(), Some("rate_limit_error"));
    assert_eq!(error.request_id.as_deref(), Some("req_sample"));
    assert_eq!(error.retry_after, Some(Duration::from_secs(7)));
    for limit in [
        &error.rate_limits.requests,
        &error.rate_limits.tokens,
        &error.rate_limits.input_tokens,
        &error.rate_limits.output_tokens,
    ] {
        assert_eq!(limit.limit, Some(100));
        assert_eq!(limit.remaining, Some(20));
        assert_eq!(limit.reset.unwrap().to_string(), "2026-10-25T12:34:56.789Z");
    }
    assert_eq!(
        error.into_ai_error(),
        AiError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
}

#[tokio::test]
async fn status_and_api_error_mapping_never_retains_provider_messages() {
    let cases = [
        (
            400,
            "invalid_request_error",
            ErrorClass::InvalidRequest,
            AiError::InvalidRequest,
        ),
        (401, "authentication_error", ErrorClass::Auth, AiError::Auth),
        (403, "permission_error", ErrorClass::Auth, AiError::Auth),
        (
            404,
            "not_found_error",
            ErrorClass::NotFound,
            AiError::InvalidRequest,
        ),
        (
            413,
            "request_too_large",
            ErrorClass::TooLarge,
            AiError::InvalidRequest,
        ),
        (
            429,
            "rate_limit_error",
            ErrorClass::RateLimited,
            AiError::RateLimited {
                retry_after: Duration::from_secs(30),
            },
        ),
        (
            500,
            "api_error",
            ErrorClass::Unavailable,
            AiError::Unavailable,
        ),
        (
            502,
            "api_error",
            ErrorClass::Unavailable,
            AiError::Unavailable,
        ),
        (
            529,
            "overloaded_error",
            ErrorClass::Overloaded,
            AiError::Overloaded {
                retry_after: Duration::from_secs(30),
            },
        ),
    ];
    for (status, kind, class, ai_error) in cases {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_json(json!({"type":"error","error":{"type":kind,"message":KEY}})),
            )
            .mount(&server)
            .await;
        let error = provider(&server.uri()).send(&request()).await.unwrap_err();
        assert_eq!(error.class, class);
        assert_eq!(error.error_type.as_deref(), Some(kind));
        assert!(!format!("{error} {error:?}").contains(KEY));
        assert_eq!(error.into_ai_error(), ai_error);
    }
}

#[tokio::test]
async fn both_spend_limit_signals_and_non_matching_400() {
    for (status, body, spend_limit) in [
        (
            429,
            json!({"error":{"type":"rate_limit_error","message":KEY,
            "details":{"error_code":"enforced_spend_limit_reached"}}}),
            true,
        ),
        (
            400,
            json!({"error":{"type":"invalid_request_error",
            "message":format!("You have reached your specified monthly limit {KEY}")}}),
            true,
        ),
        (
            400,
            json!({"error":{"type":"invalid_request_error",
            "message":"A request mentioned You have reached your specified"}}),
            false,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let error = provider(&server.uri()).send(&request()).await.unwrap_err();
        assert_eq!(error.spend_limit, spend_limit);
        assert!(!format!("{error} {error:?}").contains(KEY));
        if spend_limit {
            assert_eq!(error.into_ai_error(), AiError::SpendLimit);
        }
    }
}

#[tokio::test]
async fn refused_connection_timeout_malformed_json_and_redirect() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let error = provider(&format!("http://{address}"))
        .send(&request())
        .await
        .unwrap_err();
    assert_eq!(error.class, ErrorClass::Transport);
    assert_eq!(error.into_ai_error(), AiError::Unavailable);
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(1))
                .set_body_string(KEY),
        )
        .mount(&server)
        .await;
    let error = provider(&server.uri())
        .with_timeout(Duration::from_millis(20))
        .send(&request())
        .await
        .unwrap_err();
    assert_eq!(error.class, ErrorClass::Timeout);
    assert_eq!(error.into_ai_error(), AiError::Timeout);
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string(KEY))
        .mount(&server)
        .await;
    let error = provider(&server.uri()).send(&request()).await.unwrap_err();
    assert_eq!(error.class, ErrorClass::Protocol);
    assert!(!format!("{error} {error:?}").contains(KEY));
    server.reset().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", "https://untrusted.example/collect"),
        )
        .mount(&server)
        .await;
    assert!(provider(&server.uri()).send(&request()).await.is_err());
}

#[derive(Clone)]
struct Buffer(Arc<Mutex<Vec<u8>>>);
impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn key_never_appears_in_debug_errors_or_captured_trace_logs() {
    let server = MockServer::start().await;
    // Also put the canary in dynamic metadata, which must never be debug-printed.
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(400)
                .insert_header("request-id", KEY)
                .set_body_json(json!({"error":{"type":KEY,"message":KEY}})),
        )
        .mount(&server)
        .await;
    let buffer = Buffer(Arc::new(Mutex::new(Vec::new())));
    let writer = buffer.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let dispatch = tracing::Dispatch::new(subscriber);
    async {
        let provider = provider(&server.uri());
        let error = provider.send(&request()).await.unwrap_err();
        tracing::error!(?provider, ?error, "sample provider failure");
        assert!(!format!("{provider:?} {error} {error:?}").contains(KEY));
    }
    .with_subscriber(dispatch)
    .await;
    let captured = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    assert!(captured.contains("sample provider failure"));
    assert!(!captured.contains(KEY));
}
