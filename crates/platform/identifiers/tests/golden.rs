//! Golden vectors (DR2a). `emails.json` and `domains.json` hold the outputs of the CRM's and
//! Analytics' functions as they were before the extraction; `names.json` pins the new
//! `company_name_key`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use wrapt_identifiers::{
    canonical_email, company_name_key, derive_name, email_hmac, match_key, normalize_email,
    normalize_host, normalize_website, registrable_domain,
};

fn load(name: &str) -> Value {
    let path = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn vectors(name: &str) -> Vec<Value> {
    load(name)["vectors"].as_array().unwrap().clone()
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

#[test]
fn golden_match_key() {
    for v in vectors("emails") {
        let input = v["input"].as_str().unwrap();
        assert_eq!(match_key(input), s(&v["match_key"]), "match_key({input:?})");
        let full = normalize_email(input).ok();
        let expected = &v["crm_normalize_email"];
        assert_eq!(
            full.is_some(),
            !expected.is_null(),
            "normalize_email({input:?})"
        );
        if let Some(full) = full {
            assert_eq!(full.email, expected["email"].as_str().unwrap());
            assert_eq!(full.match_key, expected["match_key"].as_str().unwrap());
            assert_eq!(full.domain, expected["domain"].as_str().unwrap());
        }
    }
}

#[test]
fn golden_canonical_email() {
    for v in vectors("emails") {
        let input = v["input"].as_str().unwrap();
        assert_eq!(
            canonical_email(input),
            s(&v["canonical_email"]),
            "canonical_email({input:?})"
        );
    }
}

#[test]
fn golden_email_hmac() {
    let file = load("emails");
    let pepper = file["pepper"].as_str().unwrap().as_bytes();
    assert_eq!(pepper, b"test-pepper");
    for v in file["vectors"].as_array().unwrap() {
        let input = v["input"].as_str().unwrap();
        assert_eq!(
            email_hmac(input, Some(pepper)),
            s(&v["email_hmac"]),
            "email_hmac({input:?})"
        );
        assert_eq!(email_hmac(input, None), None);
        assert_eq!(email_hmac(input, Some(b"")), None);
    }
}

#[test]
fn golden_registrable_domain() {
    for v in vectors("domains") {
        let input = v["input"].as_str().unwrap();
        let domain = registrable_domain(input);
        assert_eq!(
            domain,
            s(&v["registrable_domain"]),
            "registrable_domain({input:?})"
        );
        assert_eq!(
            normalize_host(input).ok(),
            s(&v["normalize_host"]),
            "normalize_host({input:?})"
        );
        let website = normalize_website(input).ok();
        let expected = &v["normalize_website"];
        assert_eq!(
            website.is_some(),
            !expected.is_null(),
            "normalize_website({input:?})"
        );
        if let Some(website) = website {
            assert_eq!(website.website, expected["website"].as_str().unwrap());
            assert_eq!(website.domain, expected["domain"].as_str().unwrap());
        }
        assert_eq!(domain.as_deref().map(derive_name), s(&v["derive_name"]));
    }
}

#[test]
fn golden_name_key() {
    let file = load("names");
    assert!(
        file["description"]
            .as_str()
            .unwrap()
            .contains("pinned: new function")
    );
    for v in file["vectors"].as_array().unwrap() {
        let input = v["input"].as_str().unwrap();
        assert_eq!(
            company_name_key(input),
            v["company_name_key"].as_str().unwrap(),
            "company_name_key({input:?})"
        );
    }
}
