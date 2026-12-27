//! Magic-link races (OS6i review findings): disabling the method against a concurrent request or
//! confirmation, and the lock order of a request against a wrong-browser confirmation. The
//! interleavings are made deterministic by holding a row lock in a raw transaction. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;
use std::time::Duration;

use sqlx::{query, query_scalar};
use support::magic::{BROWSER_A, BROWSER_B, magic_env, sha, token_of};
use support::{Fixture, MAYA, TOM, admin_cx};
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{Identity, IdentityEvent, MagicLinkFailure, MagicSignIn, ProviderKind};

const TOM_EMAIL: &str = "tom@wrapt.example";
const IP: &str = "198.51.100.7";
const OTHER_IP: &str = "198.51.100.8";

fn ip(text: &str) -> Option<IpAddr> {
    Some(text.parse().unwrap())
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

async fn pause() {
    tokio::time::sleep(Duration::from_millis(600)).await;
}

/// Starts a disable of the method in a task.
async fn disable(f: &Fixture) -> tokio::task::JoinHandle<()> {
    support::magic::keep_a_way_in(f).await;
    let admin = admin_cx(f, MAYA, 60);
    let identity = f.identity.clone();
    let list = identity.list_auth_providers(&admin).await.unwrap();
    let id = list
        .iter()
        .find(|p| p.kind == ProviderKind::MagicLink)
        .and_then(|p| p.id)
        .unwrap();
    tokio::spawn(async move {
        identity
            .set_auth_provider_enabled(&admin, id, false, None)
            .await
            .unwrap();
    })
}

async fn confirm_with(
    identity: &Identity,
    token: &str,
    browser: &str,
    from: &str,
) -> Result<MagicSignIn, MagicLinkFailure> {
    identity
        .magic_links()
        .confirm(
            token,
            Some(browser),
            &SessionRequest {
                presented: None,
                ip: ip(from),
                user_agent: Some("Fictional Browser/1.0"),
            },
        )
        .await
}

async fn issue(f: &Fixture, fake: &support::magic::Fake, n: usize) -> String {
    f.identity
        .magic_links()
        .request(TOM_EMAIL, ip(IP), BROWSER_A, None)
        .await
        .unwrap();
    token_of(&fake.links(n).await[n - 1].2)
}

#[tokio::test]
async fn disable_after_a_confirm_that_holds_the_link_leaves_no_live_session() {
    let (f, _router, fake) = magic_env().await;
    let token = issue(&f, &fake, 1).await;
    // The confirmation is past the person's row and stuck on the link row.
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.magic_link FOR UPDATE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let confirming = tokio::spawn({
        let identity = f.identity.clone();
        async move { confirm_with(&identity, &token, BROWSER_A, IP).await.is_ok() }
    });
    pause().await;
    let disabling = disable(&f).await;
    pause().await;
    hold.commit().await.unwrap();
    let _ = confirming.await.unwrap();
    disabling.await.unwrap();
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.session \
             WHERE sign_in_method = 'magic_link' AND revoked_at IS NULL"
        )
        .await,
        0,
        "no live magic-link session survives the disable"
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NULL"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_request_that_starts_while_a_disable_is_running_leaves_no_usable_link() {
    let (f, _router, fake) = magic_env().await;
    issue(&f, &fake, 1).await;
    // The disable is stuck on the open link row.
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.magic_link FOR UPDATE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let disabling = disable(&f).await;
    pause().await;
    let requesting = tokio::spawn({
        let identity = f.identity.clone();
        async move {
            identity
                .magic_links()
                .request(TOM_EMAIL, ip(OTHER_IP), BROWSER_B, None)
                .await
        }
    });
    pause().await;
    hold.commit().await.unwrap();
    disabling.await.unwrap();
    let answer = requesting.await.unwrap();
    assert!(
        matches!(answer, Err(MagicLinkFailure::Unavailable)),
        "{answer:?}"
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NULL"
        )
        .await,
        0,
        "no link a later enable could revive"
    );
}

#[tokio::test]
async fn a_confirm_that_starts_while_a_disable_is_running_is_unavailable_and_starts_no_session() {
    let (f, _router, fake) = magic_env().await;
    let token = issue(&f, &fake, 1).await;
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.magic_link FOR UPDATE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let disabling = disable(&f).await;
    pause().await;
    let confirming = tokio::spawn({
        let identity = f.identity.clone();
        async move { confirm_with(&identity, &token, BROWSER_A, IP).await }
    });
    pause().await;
    hold.commit().await.unwrap();
    disabling.await.unwrap();
    let answer = confirming.await.unwrap();
    assert!(
        matches!(answer, Err(MagicLinkFailure::Unavailable)),
        "{answer:?}"
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.session WHERE revoked_at IS NULL \
             AND sign_in_method = 'magic_link'"
        )
        .await,
        0
    );
}

/// Request (client key, then the person) against a wrong-browser confirm (the person, then the
/// client key) of one person from one address: one lock order, no deadlock.
#[tokio::test]
async fn a_request_and_a_wrong_browser_confirm_of_one_person_do_not_deadlock() {
    let (f, _router, fake) = magic_env().await;
    let token = issue(&f, &fake, 1).await;
    f.sink.take();
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.\"user\" WHERE id = $1 FOR NO KEY UPDATE")
        .bind(TOM.as_uuid())
        .execute(&mut *hold)
        .await
        .unwrap();
    let confirming = tokio::spawn({
        let identity = f.identity.clone();
        async move { confirm_with(&identity, &token, BROWSER_B, IP).await }
    });
    pause().await;
    let requesting = tokio::spawn({
        let identity = f.identity.clone();
        async move {
            identity
                .magic_links()
                .request(TOM_EMAIL, ip(IP), BROWSER_A, None)
                .await
        }
    });
    pause().await;
    hold.commit().await.unwrap();
    let confirmed = confirming.await.unwrap();
    let requested = requesting.await.unwrap();
    assert!(
        matches!(confirmed, Err(MagicLinkFailure::WrongBrowser)),
        "{confirmed:?}"
    );
    assert!(requested.is_ok(), "{requested:?}");
    let events = f.sink.take();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::SignInFailed { .. })),
        "the wrong browser is audited"
    );
}

/// A wrong-browser confirm that waits for the client key holds no lock on the person, so another
/// request for the person is not held up behind it.
#[tokio::test]
async fn a_wrong_browser_confirm_waiting_for_the_client_key_does_not_hold_the_person() {
    let (f, _router, fake) = magic_env().await;
    let token = issue(&f, &fake, 1).await;
    f.sink.take();
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.auth_throttle WHERE key_hash = $1 FOR UPDATE")
        .bind(sha(&format!("magic-ip:{IP}")))
        .execute(&mut *hold)
        .await
        .unwrap();
    let confirming = tokio::spawn({
        let identity = f.identity.clone();
        async move { confirm_with(&identity, &token, BROWSER_B, IP).await }
    });
    pause().await;
    let other = tokio::time::timeout(
        Duration::from_secs(2),
        f.identity
            .magic_links()
            .request(TOM_EMAIL, ip(OTHER_IP), BROWSER_A, None),
    )
    .await;
    assert!(
        matches!(other, Ok(Ok(()))),
        "the person's row was held by the waiting confirm: {other:?}"
    );
    hold.commit().await.unwrap();
    let confirmed = confirming.await.unwrap();
    assert!(
        matches!(confirmed, Err(MagicLinkFailure::WrongBrowser)),
        "{confirmed:?}"
    );
    let failures: i64 =
        query_scalar("SELECT failures FROM identity.auth_throttle WHERE key_hash = $1")
            .bind(sha(&format!("magic-ip:{IP}")))
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        failures, 2,
        "one request and one failed confirmation counted"
    );
}
