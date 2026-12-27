//! OV4b T7: the public routes. Profiles named like the pairing routes stay
//! readable and editable, every pairing route refuses a member and an agent, and the
//! profile read shows the pairing as pending and then confirmed.

use serde_json::{Value, json};
use uuid::Uuid;

use super::runner_pairing::{PAIRINGS, TOKENS};
use super::runner_pairing_guard::{confirm, paired};
use super::support::http::Api;

#[tokio::test]
async fn profiles_named_like_the_pairing_routes_are_readable_and_editable() {
    let api = Api::new().await;
    for name in ["pairings", "pairing-tokens"] {
        let r = api
            .call_as_session(
                "sess-admin",
                "POST",
                "/api/v1/admin/runners",
                "/api/v1/admin/runners",
                &[],
                Some(json!({"name": name, "kind": "docker", "config": {"host": "tcp://10.0.0.9:2376"}})),
            )
            .await;
        assert_eq!(r.status, 201, "{name}: {}", r.body);
        let uri = format!("/api/v1/admin/runners/{name}");
        let r = api
            .call_as_session(
                "sess-admin",
                "GET",
                "/api/v1/admin/runners/{name}",
                &uri,
                &[],
                None,
            )
            .await;
        assert_eq!(r.status, 200, "{name}: {}", r.body);
        assert_eq!(r.body["name"], name);
        let version = r.body["version"].clone();
        let r = api
            .call_as_session(
                "sess-admin",
                "PATCH",
                "/api/v1/admin/runners/{name}",
                &uri,
                &[],
                Some(json!({"config": {"host": "tcp://10.0.0.10:2376"}, "expected_version": version})),
            )
            .await;
        assert_eq!(r.status, 200, "{name}: {}", r.body);
        assert_eq!(
            r.body["config"]["host"], "tcp://10.0.0.10:2376",
            "{name}: {}",
            r.body
        );
    }
}

#[tokio::test]
async fn every_pairing_route_refuses_a_member_and_an_agent() {
    let api = Api::new().await;
    let id = Uuid::now_v7();
    let routes: Vec<(&str, String, String, Option<Value>)> = vec![
        (
            "POST",
            PAIRINGS.into(),
            PAIRINGS.into(),
            Some(json!({"address": "127.0.0.1:1", "code": "abcde-fghjk"})),
        ),
        ("GET", PAIRINGS.into(), PAIRINGS.into(), None),
        ("POST", TOKENS.into(), TOKENS.into(), Some(json!({}))),
        (
            "POST",
            "/api/v1/admin/runner-pairings:discover".into(),
            "/api/v1/admin/runner-pairings:discover".into(),
            Some(json!({})),
        ),
        (
            "POST",
            "/api/v1/admin/runner-pairings/{id}:confirm".into(),
            format!("{PAIRINGS}/{id}:confirm"),
            Some(json!({"fingerprint": "SHA256:x"})),
        ),
        (
            "POST",
            "/api/v1/admin/runner-pairings/{id}:cancel".into(),
            format!("{PAIRINGS}/{id}:cancel"),
            Some(json!({})),
        ),
    ];
    for (method, template, path, body) in routes {
        let member = api
            .call_as_session("sess-ann", method, &template, &path, &[], body.clone())
            .await;
        assert_eq!(
            member.status, 403,
            "member {method} {path}: {}",
            member.body
        );
        let agent = api
            .call("tok-agent", method, &template, &path, &[], body)
            .await;
        assert_eq!(agent.status, 403, "agent {method} {path}: {}", agent.body);
    }
}

#[tokio::test]
async fn the_profile_shows_its_pairing_pending_and_then_confirmed() {
    let api = Api::new().await;
    let p = paired(&api).await;
    let uri = format!("/api/v1/admin/runners/{}", p.profile);
    let read = || async {
        api.call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runners/{name}",
            &uri,
            &[],
            None,
        )
        .await
    };
    let r = read().await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["pairing"]["state"], "pending");
    assert_eq!(r.body["pairing"]["fingerprint"], p.fingerprint());
    let c = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
    assert_eq!(c.status, 200, "{}", c.body);
    let r = read().await;
    assert_eq!(r.body["pairing"]["state"], "confirmed", "{}", r.body);
    assert_eq!(r.body["pairing"]["fingerprint"], p.fingerprint());
    assert!(r.body["pairing"]["confirmed_at"].is_string(), "{}", r.body);
}
