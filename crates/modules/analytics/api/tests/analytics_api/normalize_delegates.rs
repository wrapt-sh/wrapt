//! Analytics' email key delegates to `wrapt-identifiers` (DR2a): outputs equal the golden vectors.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use wrapt_analytics_api::identity::{canonical_email, email_hmac};

#[test]
fn canonical_email_and_hmac_equal_golden() {
    let path = format!(
        "{}/../../../platform/identifiers/tests/golden/emails.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for v in file["vectors"].as_array().unwrap() {
        let input = v["input"].as_str().unwrap();
        assert_eq!(
            canonical_email(input).as_deref(),
            v["canonical_email"].as_str(),
            "{input:?}"
        );
        assert_eq!(
            email_hmac(input, Some(b"test-pepper")).as_deref(),
            v["email_hmac"].as_str(),
            "{input:?}"
        );
    }
}
