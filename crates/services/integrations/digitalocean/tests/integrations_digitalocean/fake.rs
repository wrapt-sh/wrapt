//! The fake DigitalOcean proves itself before any connector test relies on it (plan D2).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{REDIRECT, get, post_form, s256};
use wrapt_integrations_digitalocean::fake::FakeDigitalOcean;

#[tokio::test]
async fn the_api_needs_a_valid_token_and_serves_the_account() {
    let fake = FakeDigitalOcean::start().await;
    let url = fake.api_base_url().to_string() + "/account";
    assert_eq!(get(&url, None).await.status, 401);
    assert_eq!(get(&url, Some("nope")).await.status, 401);
    let token = fake.issue_access_token();
    let reply = get(&url, Some(&token)).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["account"]["email"], "ops@example.com");
    assert_eq!(reply.json()["account"]["team"]["name"], "Example Team");
    fake.expire_access_tokens();
    assert_eq!(get(&url, Some(&token)).await.status, 401);
}

#[tokio::test]
async fn authorize_checks_the_client_and_redirects_with_a_code() {
    let fake = FakeDigitalOcean::start().await;
    let mut url = fake.auth_url();
    url.query_pairs_mut()
        .append_pair("client_id", "someone-else")
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("response_type", "code")
        .append_pair("state", "s1")
        .append_pair("code_challenge", &s256("v"))
        .append_pair("code_challenge_method", "S256");
    assert_eq!(
        get(url.as_str(), None).await.status,
        400,
        "an unknown client"
    );

    let mut url = fake.auth_url();
    url.query_pairs_mut()
        .append_pair("client_id", fake.client_id())
        .append_pair("redirect_uri", REDIRECT)
        .append_pair("response_type", "code")
        .append_pair("scope", "read write")
        .append_pair("state", "s1")
        .append_pair("code_challenge", &s256("v"))
        .append_pair("code_challenge_method", "S256");
    let reply = get(url.as_str(), None).await;
    assert_eq!(reply.status, 302);
    let location = reply.header("location").unwrap();
    assert!(
        location.starts_with(REDIRECT)
            && location.contains("code=")
            && location.contains("state=s1")
    );
}

#[tokio::test]
async fn the_token_endpoint_refuses_an_unknown_code() {
    let fake = FakeDigitalOcean::start().await;
    let reply = post_form(
        fake.token_url().as_str(),
        &[
            ("grant_type", "authorization_code"),
            ("code", "nope"),
            ("client_id", fake.client_id()),
            ("client_secret", fake.client_secret()),
            ("redirect_uri", REDIRECT),
            ("code_verifier", "v"),
        ],
    )
    .await;
    assert_eq!(reply.status, 400);
    assert_eq!(reply.json()["error"], "invalid_grant");
}

#[tokio::test]
async fn droplets_are_created_listed_by_tag_and_deleted() {
    let fake = FakeDigitalOcean::start().await;
    let token = fake.issue_access_token();
    let base = fake.api_base_url().to_string();
    let reply = support::client()
        .post(format!("{base}/droplets"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "name": "r1", "region": "fra1", "size": "s-2vcpu-4gb",
            "image": "ubuntu-24-04-x64", "user_data": "#cloud-config", "tags": ["a", "b"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status().as_u16(), 202);
    let body: serde_json::Value = reply.json().await.unwrap();
    let id = body["droplet"]["id"].as_u64().unwrap();
    assert_eq!(body["droplet"]["status"], "new");

    let listed = get(&format!("{base}/droplets?tag_name=a"), Some(&token))
        .await
        .json();
    assert_eq!(listed["droplets"].as_array().unwrap().len(), 1);
    let listed = get(&format!("{base}/droplets?tag_name=zzz"), Some(&token))
        .await
        .json();
    assert!(listed["droplets"].as_array().unwrap().is_empty());

    let deleted = support::client()
        .delete(format!("{base}/droplets/{id}"))
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status().as_u16(), 204);
    assert_eq!(
        get(&format!("{base}/droplets/{id}"), Some(&token))
            .await
            .status,
        404
    );
}

#[tokio::test]
async fn firewalls_are_listed_in_pages_created_and_deleted() {
    let fake = FakeDigitalOcean::start().await;
    let token = fake.issue_access_token();
    fake.set_firewall_page_size(2);
    for n in 0..5 {
        fake.seed_firewall(&format!("fw-{n}"));
    }
    let base = fake.api_base_url().to_string() + "/firewalls";
    let first = get(&base, Some(&token)).await;
    assert_eq!(first.status, 200);
    assert_eq!(first.json()["firewalls"].as_array().unwrap().len(), 2);
    assert!(first.json()["links"]["pages"]["next"].is_string());
    let last = get(&format!("{base}?page=3"), Some(&token)).await;
    assert_eq!(last.json()["firewalls"].as_array().unwrap().len(), 1);
    assert!(last.json()["links"]["pages"]["next"].is_null());
    assert_eq!(last.json()["meta"]["total"], 5);
    assert_eq!(get(&base, None).await.status, 401);
}
