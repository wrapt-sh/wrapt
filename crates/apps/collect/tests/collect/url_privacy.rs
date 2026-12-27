//! DT3a review B1: personal data hidden in URL-derived fields (percent-encoded or in campaign
//! columns) is redacted before storage (ADR-0068). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::fixtures::*;

fn run_one(m: Value) -> wrapt_collect::pipeline::Outcome {
    run(pipeline(true), &snapshot(), &Req::browser("US"), vec![m])
}

fn base(path: &str, search: &str) -> Value {
    let mut m = page(1, consent("granted"));
    set(&mut m, "/context/page/path", json!(path));
    set(&mut m, "/context/page/search", json!(search));
    m
}

/// Every stored text of the row must be free of the secrets.
fn assert_clean(out: &wrapt_collect::pipeline::Outcome, secrets: &[&str]) {
    assert_eq!(out.events.len(), 1);
    let e = &out.events[0];
    let all = format!("{e:?}");
    for s in secrets {
        assert!(!all.contains(s), "{s} leaked: {all}");
    }
}

const EMAIL_ENC: &str = "maya%40shop.example";
const EMAIL_RAW: &str = "maya@shop.example";

#[test]
fn an_encoded_email_in_the_path_is_redacted() {
    let out = run_one(base(&format!("/u/{EMAIL_ENC}"), ""));
    assert_eq!(out.events[0].path, "/u/[redacted:email]");
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}

#[test]
fn an_encoded_email_in_a_retained_query_parameter_is_redacted() {
    let out = run_one(base("/search", &format!("?q={EMAIL_ENC}&page=2")));
    assert!(
        out.events[0].url_query.contains("[redacted:email]"),
        "{}",
        out.events[0].url_query
    );
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}

#[test]
fn an_encoded_phone_and_card_in_the_path_and_query_are_redacted() {
    let out = run_one(base(
        "/call/%2B1%20415%20555%200123",
        "?note=4111%201111%201111%201111",
    ));
    let e = &out.events[0];
    assert!(e.path.contains("[redacted:phone]"), "{}", e.path);
    assert!(e.url_query.contains("[redacted:card]"), "{}", e.url_query);
    assert_clean(&out, &["415", "4111"]);
}

#[test]
fn campaign_fields_from_the_tracker_are_redacted() {
    let mut m = base("/", "");
    m["context"]["campaign"] = json!({
        "source": EMAIL_RAW, "medium": "email", "name": EMAIL_ENC,
        "term": EMAIL_ENC, "content": EMAIL_RAW
    });
    let out = run_one(m);
    let e = &out.events[0];
    for v in [&e.utm_source, &e.utm_campaign, &e.utm_term, &e.utm_content] {
        assert_eq!(v, "[redacted:email]");
    }
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}

#[test]
fn campaign_fields_from_the_url_query_are_redacted() {
    let out = run_one(base(
        "/",
        &format!(
            "?utm_source={EMAIL_ENC}&utm_campaign={EMAIL_ENC}&utm_term={EMAIL_ENC}&utm_content={EMAIL_ENC}"
        ),
    ));
    let e = &out.events[0];
    assert_eq!(e.utm_campaign, "[redacted:email]");
    assert_eq!(e.utm_source, "[redacted:email]");
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}

#[test]
fn an_encoded_email_in_the_referrer_is_redacted() {
    let mut m = base("/", "");
    set(
        &mut m,
        "/context/page/referrer",
        json!(format!("https://news.example/r/{EMAIL_ENC}")),
    );
    let out = run_one(m);
    assert!(
        out.events[0].referrer.contains("[redacted:email]"),
        "{}",
        out.events[0].referrer
    );
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}

#[test]
fn click_ids_and_the_referral_are_redacted() {
    let mut m = base("/", "");
    m["context"]["campaign"] = json!({"ref": EMAIL_ENC, "clickIds": {"gclid": EMAIL_ENC}});
    let out = run_one(m);
    assert_clean(&out, &[EMAIL_ENC, EMAIL_RAW, "maya"]);
}
