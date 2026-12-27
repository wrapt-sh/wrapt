#![allow(clippy::unwrap_used)]

use crate::support;

use garde::Validate;
use serde_json::json;
use support::{KEY, provider};
use wrapt_ai::config::{AiConfig, AnthropicConfig};
use wrapt_ai::provider::{ErrorClass, Provider};

#[test]
fn defaults_empty_keys_validation_and_redaction() {
    let default: AiConfig = serde_json::from_value(json!({})).unwrap();
    assert!(!default.anthropic_configured());
    assert_eq!(
        (
            default.lanes.interactive,
            default.lanes.pipeline,
            default.lanes.bulk
        ),
        (16, 8, 4)
    );
    assert!(default.validate().is_ok());
    for key in ["", " ", "\t\n"] {
        let config: AiConfig =
            serde_json::from_value(json!({"anthropic":{"api_key":key}})).unwrap();
        assert!(!config.anthropic_configured());
        assert_eq!(
            wrapt_ai::AnthropicProvider::new(config.anthropic.as_ref().unwrap())
                .unwrap_err()
                .class,
            ErrorClass::NotConfigured
        );
    }
    let config: AiConfig = serde_json::from_value(json!({"anthropic":{"api_key":KEY}})).unwrap();
    assert!(config.anthropic_configured());
    let anthropic = config.anthropic.as_ref().unwrap();
    assert_eq!(anthropic.base_url, "https://api.anthropic.com");
    assert_eq!(anthropic.inference_geo, "global");
    assert!(!format!("{config:?}").contains(KEY));
    assert!(!serde_json::to_string(&config).unwrap().contains(KEY));
    assert!(!format!("{:?}", provider("http://127.0.0.1:12345")).contains(KEY));
    let caps = provider("http://127.0.0.1:12345").capabilities();
    assert!(caps.server_fallback && caps.batches && caps.web_search && !caps.eu_residency);
    for lanes in [
        json!({"interactive":0}),
        json!({"pipeline":257}),
        json!({"bulk":0}),
    ] {
        let config: AiConfig = serde_json::from_value(json!({"lanes":lanes})).unwrap();
        assert!(config.validate().is_err());
    }
    for value in [
        json!({"unknown":1}),
        json!({"lanes":{"unknown":1}}),
        json!({"anthropic":{"api_key":KEY,"unknown":1}}),
    ] {
        assert!(serde_json::from_value::<AiConfig>(value).is_err());
    }
}

#[test]
fn endpoint_validation_allows_only_https_or_explicit_loopback_http() {
    for url in [
        "https://api.anthropic.com",
        "https://provider.example/prefix/",
        "http://127.0.0.1:12345",
        "http://localhost:12345",
        "http://[::1]:12345",
    ] {
        let config: AnthropicConfig =
            serde_json::from_value(json!({"api_key":KEY,"base_url":url})).unwrap();
        assert!(config.validate().is_ok(), "{url}");
    }
    for url in [
        "http://provider.example",
        "http://127.0.0.2",
        "http://localhost.provider.example",
        "ftp://localhost",
        "https://",
        "https://user:password@provider.example",
        "https://provider.example/?key=sample",
    ] {
        let config: AnthropicConfig =
            serde_json::from_value(json!({"api_key":KEY,"base_url":url})).unwrap();
        assert!(config.validate().is_err(), "{url}");
        assert!(wrapt_ai::AnthropicProvider::new(&config).is_err());
    }
}
