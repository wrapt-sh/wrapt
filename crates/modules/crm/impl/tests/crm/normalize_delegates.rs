//! The CRM's normalisation delegates to `wrapt-identifiers` (DR2a): its outputs equal the golden
//! vectors recorded before the extraction.

use serde_json::Value;
use wrapt_crm::matching::normalize::{
    derive_name, normalize_domain, normalize_email, normalize_host, normalize_website,
};

fn load(name: &str) -> Vec<Value> {
    let path = format!(
        "{}/../../../platform/identifiers/tests/golden/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let file: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    file["vectors"].as_array().unwrap().clone()
}

#[test]
fn email_outputs_equal_golden() {
    for v in load("emails") {
        let input = v["input"].as_str().unwrap();
        let got = normalize_email(input).ok();
        let expected = &v["crm_normalize_email"];
        assert_eq!(got.is_some(), !expected.is_null(), "{input:?}");
        if let Some(got) = got {
            assert_eq!(got.email, expected["email"].as_str().unwrap());
            assert_eq!(got.match_key, expected["match_key"].as_str().unwrap());
            assert_eq!(got.domain, expected["domain"].as_str().unwrap());
        }
    }
}

#[test]
fn domain_outputs_equal_golden() {
    for v in load("domains") {
        let input = v["input"].as_str().unwrap();
        let domain = normalize_domain(input).ok();
        assert_eq!(
            domain.as_deref(),
            v["registrable_domain"].as_str(),
            "{input:?}"
        );
        assert_eq!(
            normalize_host(input).ok().as_deref(),
            v["normalize_host"].as_str()
        );
        let website = normalize_website(input).ok();
        let expected = &v["normalize_website"];
        assert_eq!(website.is_some(), !expected.is_null(), "{input:?}");
        if let Some(website) = website {
            assert_eq!(website.website, expected["website"].as_str().unwrap());
            assert_eq!(website.domain, expected["domain"].as_str().unwrap());
        }
        assert_eq!(
            domain.as_deref().map(derive_name).as_deref(),
            v["derive_name"].as_str()
        );
    }
}
