//! The relying party and the ceremony-state store (OS6h plan T2, P4, P5): the relying party comes
//! from `identity.public_origin`; a challenge is single use, lasts 5 minutes, belongs to its purpose
//! and its owner, is capped, and the sweep removes only the expired. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;

use rstest::rstest;
use serde_json::json;
use sqlx::query_scalar;
use support::{Fixture, MAYA, TOM, advance, fixture, seeds};
use url::Url;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_identity::SCHEMA;
use wrapt_identity::passkey::challenge::{Challenges, LIVE_CAP, Purpose, TTL_SECS};
use wrapt_identity::passkey::rp::{RelyingParty, is_usable_origin};

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

#[test]
fn the_relying_party_is_the_host_and_the_origin_of_the_public_origin() {
    let rp = RelyingParty::from_origin(&url("https://wrapt.example")).unwrap();
    assert_eq!(rp.id, "wrapt.example");
    assert_eq!(rp.origin.as_str(), "https://wrapt.example/");

    let rp = RelyingParty::from_origin(&url("http://localhost:5173")).unwrap();
    assert_eq!(rp.id, "localhost");
    assert_eq!(
        rp.origin.origin().ascii_serialization(),
        "http://localhost:5173"
    );

    // The port stays part of the origin of an https host too; the id never has one.
    let rp = RelyingParty::from_origin(&url("https://wrapt.example:8443")).unwrap();
    assert_eq!(rp.id, "wrapt.example");
    assert_eq!(
        rp.origin.origin().ascii_serialization(),
        "https://wrapt.example:8443"
    );
}

#[test]
fn the_webauthn_it_builds_allows_exactly_that_origin_and_names_the_service() {
    let rp = RelyingParty::from_origin(&url("https://wrapt.example")).unwrap();
    let w = rp.webauthn("Wrapt").unwrap();
    let origins: Vec<String> = w
        .get_allowed_origins()
        .iter()
        .map(|u| u.origin().ascii_serialization())
        .collect();
    assert_eq!(origins, ["https://wrapt.example"]);
    let (ccr, _state) = w
        .start_passkey_registration(Uuid::now_v7(), "tom@wrapt.example", "Tom Becker", None)
        .unwrap();
    assert_eq!(ccr.public_key.rp.id, "wrapt.example");
    assert_eq!(ccr.public_key.rp.name, "Wrapt");
    // The ceremony lasts 5 minutes, matching the stored challenge.
    assert_eq!(ccr.public_key.timeout, Some(300_000));
}

#[rstest]
#[case("http://wrapt.example")]
#[case("http://localhost.example")]
#[case("http://127.0.0.1:5173")]
#[case("https://192.0.2.7")]
#[case("https://[2001:db8::1]")]
#[case("http://[::1]:5173")]
fn an_origin_a_browser_cannot_use_leaves_the_method_off(#[case] origin: &str) {
    let origin = url(origin);
    assert!(!is_usable_origin(&origin), "{origin}");
    assert!(RelyingParty::from_origin(&origin).is_none(), "{origin}");
}

#[rstest]
#[case("https://wrapt.example")]
#[case("https://localhost")]
#[case("http://localhost")]
#[case("http://localhost:5173")]
fn an_https_origin_or_localhost_is_usable(#[case] origin: &str) {
    assert!(is_usable_origin(&url(origin)));
}

async fn tx(f: &Fixture) -> Tx {
    let cx = wrapt_testkit::system_ctx(f.clock.clone());
    Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap()
}

async fn setup() -> (Fixture, Challenges) {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let c = f.identity.passkey_challenges();
    (f, c)
}

async fn insert(
    f: &Fixture,
    c: &Challenges,
    purpose: Purpose,
    user: Option<UserId>,
    ip: Option<&str>,
) -> Uuid {
    let ip: Option<IpAddr> = ip.map(|i| i.parse().unwrap());
    let mut t = tx(f).await;
    let id = c
        .insert(&mut t, purpose, user, ip, &json!({"state": "x"}))
        .await
        .unwrap();
    t.commit().await.unwrap();
    id
}

async fn consume(
    f: &Fixture,
    c: &Challenges,
    id: Uuid,
    purpose: Purpose,
    user: Option<UserId>,
) -> Option<serde_json::Value> {
    let mut t = tx(f).await;
    let got = c.consume(&mut t, id, purpose, user).await.unwrap();
    t.commit().await.unwrap();
    got
}

async fn live(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_challenge_is_consumed_once_and_returns_its_state() {
    let (f, c) = setup().await;
    let id = insert(&f, &c, Purpose::Register, Some(TOM), None).await;
    let state = consume(&f, &c, id, Purpose::Register, Some(TOM)).await;
    assert_eq!(state, Some(json!({"state": "x"})));
    assert_eq!(
        consume(&f, &c, id, Purpose::Register, Some(TOM)).await,
        None
    );
    assert_eq!(live(&f).await, 0);
}

#[tokio::test]
async fn a_challenge_lasts_five_minutes_by_the_identity_clock() {
    assert_eq!(TTL_SECS, 300);
    let (f, c) = setup().await;
    let early = insert(&f, &c, Purpose::StepUp, Some(MAYA), None).await;
    advance(&f, 299);
    assert!(
        consume(&f, &c, early, Purpose::StepUp, Some(MAYA))
            .await
            .is_some(),
        "299 seconds in"
    );
    let late = insert(&f, &c, Purpose::StepUp, Some(MAYA), None).await;
    advance(&f, 300);
    assert_eq!(
        consume(&f, &c, late, Purpose::StepUp, Some(MAYA)).await,
        None,
        "expired"
    );
    // An expired challenge is not consumed: only the sweep removes it.
    assert_eq!(live(&f).await, 1);
}

#[tokio::test]
async fn another_purpose_or_another_person_finds_nothing_and_leaves_it_usable() {
    let (f, c) = setup().await;
    let id = insert(&f, &c, Purpose::Register, Some(TOM), None).await;
    assert_eq!(consume(&f, &c, id, Purpose::StepUp, Some(TOM)).await, None);
    assert_eq!(
        consume(&f, &c, id, Purpose::Authenticate, Some(TOM)).await,
        None
    );
    assert_eq!(
        consume(&f, &c, id, Purpose::Register, Some(MAYA)).await,
        None,
        "another person"
    );
    assert_eq!(
        consume(&f, &c, id, Purpose::Register, None).await,
        None,
        "nobody"
    );
    assert_eq!(live(&f).await, 1, "the wrong callers consumed nothing");
    assert!(
        consume(&f, &c, id, Purpose::Register, Some(TOM))
            .await
            .is_some(),
        "the legitimate person still finishes"
    );
}

#[tokio::test]
async fn an_anonymous_challenge_is_for_nobody_in_particular_and_not_for_a_person() {
    let (f, c) = setup().await;
    let id = insert(&f, &c, Purpose::Authenticate, None, Some("192.0.2.7")).await;
    assert_eq!(
        consume(&f, &c, id, Purpose::Authenticate, Some(TOM)).await,
        None
    );
    assert!(
        consume(&f, &c, id, Purpose::Authenticate, None)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_person_holds_at_most_twenty_live_challenges_and_the_oldest_go_first() {
    assert_eq!(LIVE_CAP, 20);
    let (f, c) = setup().await;
    let mut ids = Vec::new();
    for _ in 0..25 {
        advance(&f, 1);
        ids.push(insert(&f, &c, Purpose::Register, Some(TOM), None).await);
    }
    let kept: i64 =
        query_scalar("SELECT count(*) FROM identity.passkey_challenge WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(kept, 20);
    assert_eq!(
        consume(&f, &c, ids[0], Purpose::Register, Some(TOM)).await,
        None,
        "the oldest was deleted"
    );
    assert!(
        consume(&f, &c, ids[24], Purpose::Register, Some(TOM))
            .await
            .is_some(),
        "the newest is kept"
    );
    // Another person is not affected.
    let other = insert(&f, &c, Purpose::Register, Some(MAYA), None).await;
    assert!(
        consume(&f, &c, other, Purpose::Register, Some(MAYA))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn a_client_address_holds_at_most_twenty_live_challenges() {
    let (f, c) = setup().await;
    let mut ids = Vec::new();
    for _ in 0..22 {
        advance(&f, 1);
        ids.push(insert(&f, &c, Purpose::Authenticate, None, Some("192.0.2.7")).await);
    }
    // Another address is its own count.
    advance(&f, 1);
    let other = insert(&f, &c, Purpose::Authenticate, None, Some("192.0.2.8")).await;
    assert_eq!(live(&f).await, 21);
    assert_eq!(
        consume(&f, &c, ids[0], Purpose::Authenticate, None).await,
        None
    );
    assert_eq!(
        consume(&f, &c, ids[1], Purpose::Authenticate, None).await,
        None
    );
    assert!(
        consume(&f, &c, ids[2], Purpose::Authenticate, None)
            .await
            .is_some()
    );
    assert!(
        consume(&f, &c, other, Purpose::Authenticate, None)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn the_address_is_stored_only_as_a_hash() {
    let (f, c) = setup().await;
    insert(&f, &c, Purpose::Authenticate, None, Some("192.0.2.7")).await;
    let (hash_len, clear): (i32, bool) = sqlx::query_as(
        "SELECT octet_length(client_hash), position('192.0.2.7' IN state::text || encode(client_hash, 'escape')) > 0 \
         FROM identity.passkey_challenge",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(hash_len, 32);
    assert!(!clear);
}

#[tokio::test]
async fn the_sweep_removes_only_expired_challenges() {
    let (f, c) = setup().await;
    let old = insert(&f, &c, Purpose::Register, Some(TOM), None).await;
    advance(&f, 200);
    let fresh = insert(&f, &c, Purpose::Register, Some(MAYA), None).await;
    advance(&f, 101); // the first is 301 seconds old, the second 101
    let mut t = tx(&f).await;
    let swept = c.sweep(&mut t).await.unwrap();
    t.commit().await.unwrap();
    assert_eq!(swept, 1);
    assert_eq!(
        consume(&f, &c, old, Purpose::Register, Some(TOM)).await,
        None
    );
    assert!(
        consume(&f, &c, fresh, Purpose::Register, Some(MAYA))
            .await
            .is_some()
    );
}
