//! The neutral defaults of a connection's config: no source key means the source `default`.

use serde_json::json;
use wrapt_integrations_stripe::SourceConfig;
use wrapt_integrations_stripe::source::{DEFAULT_SOURCE_KEY, DEFAULT_SOURCE_LABEL};

#[test]
fn a_config_without_a_source_key_names_the_default_source() {
    assert_eq!(DEFAULT_SOURCE_KEY, "default");
    assert_eq!(DEFAULT_SOURCE_LABEL, "Default");
    let parsed = SourceConfig::parse(&json!({"account_id": "acct_DT7cDefault01"})).unwrap();
    assert_eq!(parsed.source_key, "default");
    assert_eq!(parsed.label, "Default");
    assert_eq!(parsed.gate_key(), "stripe:default");
    let named = SourceConfig::parse(
        &json!({"account_id": "acct_DT7cDefault01", "source_key": "acme", "label": "Acme"}),
    )
    .unwrap();
    assert_eq!(
        (named.source_key.as_str(), named.label.as_str()),
        ("acme", "Acme")
    );
}
