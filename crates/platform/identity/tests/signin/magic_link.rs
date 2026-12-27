//! Magic-link sign-in, service level (OS6i, ADR-0120 section 3): the token, single use, expiry,
//! the browser binding, the throttles, enumeration safety, the session it starts, the sweep and
//! erasure. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;
use std::sync::Arc;

use http::{HeaderMap, HeaderValue};
use sqlx::{query, query_scalar};
use support::magic::{BROWSER_A, BROWSER_B, Fake, magic_env, sha, token_of};
use support::{Fixture, MAYA, TOM, ZOE, admin_cx, advance, member_cx};
use wrapt_core::privacy::DoneKind;
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock as _, Ctx};
use wrapt_identity::password::SessionRequest;
use wrapt_identity::password::throttle::ThrottleKey;
use wrapt_identity::{IdentityEvent, MagicLinkFailure, MagicSignIn, SignInMethod, StartSession};
use wrapt_testkit::system_ctx;

const TOM_EMAIL: &str = "tom@wrapt.example";
const IP: &str = "198.51.100.7";

fn ip(text: &str) -> Option<IpAddr> {
    Some(text.parse().unwrap())
}

async fn ask(f: &Fixture, fake: &Arc<Fake>, email: &str, browser: &str, count: usize) -> String {
    f.identity
        .magic_links()
        .request(email, ip(IP), browser, None)
        .await
        .unwrap();
    let links = fake.links(count).await;
    assert_eq!(links.len(), count, "the link was delivered");
    token_of(&links[count - 1].2)
}

async fn confirm(
    f: &Fixture,
    token: &str,
    browser: Option<&str>,
) -> Result<MagicSignIn, MagicLinkFailure> {
    f.identity
        .magic_links()
        .confirm(
            token,
            browser,
            &SessionRequest {
                presented: None,
                ip: ip(IP),
                user_agent: Some("Fictional Browser/1.0"),
            },
        )
        .await
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

// --- the token -------------------------------------------------------------------------------

#[tokio::test]
async fn the_token_is_wpm_and_43_characters_and_only_hashes_are_stored() {
    let (f, _router, fake) = magic_env().await;
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    let rest = token.strip_prefix("wpm_").expect("the prefix");
    assert_eq!(rest.len(), 43, "32 bytes in base64url");
    assert!(
        rest.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    let (hash, browser): (Vec<u8>, Vec<u8>) =
        sqlx::query_as("SELECT token_hash, browser_hash FROM identity.magic_link")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(hash, sha(&token));
    assert_eq!(browser, sha(BROWSER_A));
    // No column holds the token, the cookie value or an address.
    let row: String = query_scalar("SELECT row_to_json(m)::text FROM identity.magic_link m")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    for secret in [token.as_str(), rest, BROWSER_A, TOM_EMAIL] {
        assert!(!row.contains(secret), "{row}");
    }
    let expires: Timestamp = query_scalar("SELECT expires_at FROM identity.magic_link")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let created: Timestamp = query_scalar("SELECT created_at FROM identity.magic_link")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        expires.as_nanosecond() - created.as_nanosecond(),
        900 * 1_000_000_000,
        "fifteen minutes"
    );
}

#[tokio::test]
async fn a_person_keeps_at_most_five_live_links() {
    let (f, _router, fake) = magic_env().await;
    for n in 1..=6 {
        ask(&f, &fake, TOM_EMAIL, BROWSER_A, n).await;
        // The address key locks after five; wait it out so the sixth is admitted too.
        advance(&f, 61);
    }
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.magic_link").await,
        5,
        "the sixth drops the oldest"
    );
}

// --- single use and expiry -------------------------------------------------------------------

#[tokio::test]
async fn a_link_signs_in_once() {
    let (f, _router, fake) = magic_env().await;
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    let ok = confirm(&f, &token, Some(BROWSER_A)).await.unwrap();
    assert_eq!(ok.user_id, TOM);
    assert_eq!(ok.return_path, "/");
    assert!(matches!(
        confirm(&f, &token, Some(BROWSER_A)).await,
        Err(MagicLinkFailure::Invalid)
    ));
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NOT NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn two_concurrent_confirms_make_one_session() {
    let (f, _router, fake) = magic_env().await;
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    let (a, b) = tokio::join!(
        confirm(&f, &token, Some(BROWSER_A)),
        confirm(&f, &token, Some(BROWSER_A))
    );
    let oks = [a.is_ok(), b.is_ok()];
    assert_eq!(oks.iter().filter(|ok| **ok).count(), 1, "{oks:?}");
    assert_eq!(count(&f, "SELECT count(*) FROM identity.session").await, 1);
}

#[tokio::test]
async fn a_link_works_at_14_59_and_not_at_15_01() {
    let (f, _router, fake) = magic_env().await;
    let early = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    let late = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 2).await;
    advance(&f, 14 * 60 + 59);
    confirm(&f, &early, Some(BROWSER_A)).await.unwrap();
    advance(&f, 2);
    assert!(matches!(
        confirm(&f, &late, Some(BROWSER_A)).await,
        Err(MagicLinkFailure::Invalid)
    ));
}

#[tokio::test]
async fn malformed_unknown_and_inactive_all_answer_invalid() {
    let (f, _router, fake) = magic_env().await;
    for bad in ["", "wpm_", "wpm_short", "wpr_AAAA", "not a token"] {
        assert!(matches!(
            confirm(&f, bad, Some(BROWSER_A)).await,
            Err(MagicLinkFailure::Invalid)
        ));
    }
    let unknown = format!("wpm_{}", "A".repeat(43));
    assert!(matches!(
        confirm(&f, &unknown, Some(BROWSER_A)).await,
        Err(MagicLinkFailure::Invalid)
    ));
    // A person suspended after the link was issued.
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.evict_cached_user(TOM);
    assert!(matches!(
        confirm(&f, &token, Some(BROWSER_A)).await,
        Err(MagicLinkFailure::Invalid)
    ));
    assert_eq!(count(&f, "SELECT count(*) FROM identity.session").await, 0);
}

// --- the browser binding ---------------------------------------------------------------------

#[tokio::test]
async fn a_missing_or_different_browser_is_refused_and_the_link_stays_live() {
    let (f, _router, fake) = magic_env().await;
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    assert!(matches!(
        confirm(&f, &token, None).await,
        Err(MagicLinkFailure::WrongBrowser)
    ));
    assert!(matches!(
        confirm(&f, &token, Some(BROWSER_B)).await,
        Err(MagicLinkFailure::WrongBrowser)
    ));
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NULL"
        )
        .await,
        1,
        "not consumed"
    );
    assert_eq!(count(&f, "SELECT count(*) FROM identity.session").await, 0);
    let events = f.sink.take();
    let failed: Vec<&IdentityEvent> = events
        .iter()
        .filter(|e| matches!(e, IdentityEvent::SignInFailed { .. }))
        .collect();
    assert_eq!(failed.len(), 2);
    for event in &failed {
        let IdentityEvent::SignInFailed { reason, .. } = event else {
            unreachable!()
        };
        assert_eq!(reason, "magic_wrong_browser");
    }
    let dump = format!("{events:?}");
    for secret in [TOM_EMAIL, token.as_str(), BROWSER_A, BROWSER_B] {
        assert!(!dump.contains(secret), "{dump}");
    }
    // The right browser still signs in.
    confirm(&f, &token, Some(BROWSER_A)).await.unwrap();
}

// --- enumeration -----------------------------------------------------------------------------

#[tokio::test]
async fn every_address_gets_the_same_answer_and_only_an_active_person_gets_a_mail() {
    let (f, _router, fake) = magic_env().await;
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(ZOE.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let system: String = query_scalar("SELECT email FROM identity.\"user\" WHERE is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    for email in [
        TOM_EMAIL,
        "nobody@wrapt.example",
        "zoe@wrapt.example",
        system.as_str(),
        "",
        "   ",
    ] {
        f.identity
            .magic_links()
            .request(email, ip(IP), BROWSER_A, None)
            .await
            .unwrap();
    }
    let sent = fake.links(1).await;
    fake.nothing_more(1).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, TOM_EMAIL);
    let events = f.sink.take();
    let requested = events
        .iter()
        .filter(|e| matches!(e, IdentityEvent::MagicLinkRequested { user_id } if *user_id == TOM))
        .count();
    assert_eq!(requested, 1, "{events:?}");
    let dump = format!("{events:?}");
    assert!(
        !dump.contains(TOM_EMAIL) && !dump.contains("wpm_"),
        "{dump}"
    );
}

#[tokio::test]
async fn the_notice_debug_omits_the_address_and_the_link() {
    let (f, _router, fake) = magic_env().await;
    ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    // The notice type formats without either secret.
    let notice = wrapt_identity::MagicLinkNotice {
        link_id: uuid::Uuid::now_v7(),
        to: TOM_EMAIL.to_owned(),
        link: "https://wrapt.example/auth/magic-link/confirm#token=wpm_secret".to_owned(),
        expires_at: f.clock.now(),
    };
    let text = format!("{notice:?}");
    assert!(
        !text.contains(TOM_EMAIL) && !text.contains("wpm_secret"),
        "{text}"
    );
}

#[tokio::test]
async fn without_a_notifier_the_method_is_unavailable_and_nothing_is_made() {
    let (f, _router, _fake) = support::magic::magic_env().await;
    let (other, _sink) = support::another(&f, support::base_config());
    let r = other
        .magic_links()
        .request(TOM_EMAIL, ip(IP), BROWSER_A, None)
        .await;
    assert!(matches!(r, Err(MagicLinkFailure::Unavailable)), "{r:?}");
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.magic_link").await,
        0
    );
}

// --- throttles -------------------------------------------------------------------------------

#[tokio::test]
async fn the_sixth_request_for_an_address_issues_nothing_but_answers_the_same() {
    let (f, _router, fake) = magic_env().await;
    for _ in 0..6 {
        f.identity
            .magic_links()
            .request(TOM_EMAIL, ip(IP), BROWSER_A, None)
            .await
            .unwrap();
    }
    assert_eq!(fake.links(5).await.len(), 5);
    fake.nothing_more(5).await;
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.magic_link").await,
        5
    );
}

#[tokio::test]
async fn the_twenty_first_request_from_one_address_issues_nothing() {
    let (f, _router, fake) = magic_env().await;
    for n in 0..20 {
        // Unknown addresses count against the address key too, so the database work is the same.
        f.identity
            .magic_links()
            .request(&format!("u{n}@wrapt.example"), ip(IP), BROWSER_A, None)
            .await
            .unwrap();
    }
    f.identity
        .magic_links()
        .request(TOM_EMAIL, ip(IP), BROWSER_A, None)
        .await
        .unwrap();
    fake.nothing_more(0).await;
    // Another client address is not affected.
    f.identity
        .magic_links()
        .request(TOM_EMAIL, ip("198.51.100.8"), BROWSER_A, None)
        .await
        .unwrap();
    assert_eq!(fake.links(1).await.len(), 1);
}

#[tokio::test]
async fn the_magic_keys_are_independent_of_the_sign_in_and_reset_keys() {
    let (f, _router, fake) = magic_env().await;
    let cx = sys(&f);
    // Lock the sign-in keys of the address and of the client: a magic link still goes out.
    let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    for _ in 0..30 {
        f.identity
            .throttle()
            .record_failure(&mut tx, &ThrottleKey::account(TOM_EMAIL))
            .await
            .unwrap();
        f.identity
            .throttle()
            .record_failure(&mut tx, &ThrottleKey::ip(IP))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    assert_ne!(
        ThrottleKey::magic(TOM_EMAIL),
        ThrottleKey::account(TOM_EMAIL)
    );
    assert_ne!(ThrottleKey::magic(TOM_EMAIL), ThrottleKey::reset(TOM_EMAIL));
    assert_ne!(ThrottleKey::magic_ip(IP), ThrottleKey::ip(IP));
}

#[tokio::test]
async fn a_locked_address_gets_throttled_on_confirm() {
    let (f, _router, _fake) = magic_env().await;
    let unknown = format!("wpm_{}", "B".repeat(43));
    for _ in 0..20 {
        assert!(matches!(
            confirm(&f, &unknown, Some(BROWSER_A)).await,
            Err(MagicLinkFailure::Invalid)
        ));
    }
    let r = confirm(&f, &unknown, Some(BROWSER_A)).await;
    let Err(MagicLinkFailure::Throttled { retry_after_secs }) = r else {
        panic!("expected a throttle, got {r:?}");
    };
    assert!((1..=900).contains(&retry_after_secs));
}

// --- the session -----------------------------------------------------------------------------

#[tokio::test]
async fn the_session_records_magic_link_and_an_auth_time_of_now_and_rotates_the_presented_one() {
    let (f, _router, fake) = magic_env().await;
    let old = support::sign_in(&f, TOM).await;
    let token = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    advance(&f, 30);
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::COOKIE,
        HeaderValue::from_str(support::cookie_pair(&old.set_cookie)).unwrap(),
    );
    let signed = f
        .identity
        .magic_links()
        .confirm(
            &token,
            Some(BROWSER_A),
            &SessionRequest {
                presented: Some(&headers),
                ip: ip(IP),
                user_agent: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(signed.session.info.auth_time, Some(f.clock.now()));
    let method: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(signed.session.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "magic_link");
    assert_eq!(SignInMethod::MagicLink.as_str(), "magic_link");
    assert_eq!(SignInMethod::MagicLink.to_string(), "magic_link");
    let old_revoked: bool =
        query_scalar("SELECT revoked_at IS NOT NULL FROM identity.session WHERE id = $1")
            .bind(old.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(old_revoked, "the presented session is rotated out");
    let listed = f
        .identity
        .sessions()
        .list_mine(&member_cx(&f, TOM), None)
        .await
        .unwrap();
    assert!(
        listed
            .iter()
            .any(|s| s.id == signed.session.info.id && s.sign_in_method == SignInMethod::MagicLink),
        "{listed:?}"
    );
    let events = f.sink.take();
    assert!(events.iter().any(|e| matches!(
        e,
        IdentityEvent::SignedIn { user_id, method: SignInMethod::MagicLink } if *user_id == TOM
    )));
}

#[tokio::test]
async fn a_success_clears_the_account_key_and_admins_may_use_it() {
    let (f, _router, fake) = magic_env().await;
    let cx = sys(&f);
    let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    for _ in 0..3 {
        f.identity
            .throttle()
            .record_failure(&mut tx, &ThrottleKey::account("maya@wrapt.example"))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let token = ask(&f, &fake, "maya@wrapt.example", BROWSER_A, 1).await;
    let signed = confirm(&f, &token, Some(BROWSER_A)).await.unwrap();
    assert_eq!(signed.user_id, MAYA);
    let _ = admin_cx(&f, MAYA, 1);
    let acct = ThrottleKey::account("maya@wrapt.example");
    let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    assert!(
        f.identity
            .throttle()
            .locked_until(&mut tx, &acct)
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
    let left: i64 = query_scalar("SELECT failures FROM identity.auth_throttle WHERE key_hash = $1")
        .bind(sha("acct:maya@wrapt.example"))
        .fetch_optional(f.test.admin())
        .await
        .unwrap()
        .unwrap_or(0);
    assert_eq!(left, 0, "the sign-in key is forgotten");
}

#[tokio::test]
async fn the_return_path_comes_only_from_the_request_and_only_as_a_same_origin_path() {
    let (f, _router, fake) = magic_env().await;
    let ml = f.identity.magic_links();
    ml.request(
        TOM_EMAIL,
        ip("198.51.100.20"),
        BROWSER_A,
        Some("/tasks?x=1"),
    )
    .await
    .unwrap();
    ml.request(
        TOM_EMAIL,
        ip("198.51.100.21"),
        BROWSER_A,
        Some("https://evil.example/x"),
    )
    .await
    .unwrap();
    ml.request(
        TOM_EMAIL,
        ip("198.51.100.22"),
        BROWSER_A,
        Some("//evil.example"),
    )
    .await
    .unwrap();
    let links = fake.links(3).await;
    let good = confirm(&f, &token_of(&links[0].2), Some(BROWSER_A))
        .await
        .unwrap();
    assert_eq!(good.return_path, "/tasks?x=1");
    for link in &links[1..] {
        let signed = confirm(&f, &token_of(&link.2), Some(BROWSER_A))
            .await
            .unwrap();
        assert_eq!(signed.return_path, "/");
    }
}

// --- the sweep and erasure -------------------------------------------------------------------

#[tokio::test]
async fn the_sweep_removes_links_used_or_expired_more_than_a_day_ago() {
    let (f, _router, fake) = magic_env().await;
    let used = ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    confirm(&f, &used, Some(BROWSER_A)).await.unwrap();
    ask(&f, &fake, TOM_EMAIL, BROWSER_A, 2).await; // will expire unused
    advance(&f, 23 * 3_600);
    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.magic_links, 0, "inside the day nothing goes");
    advance(&f, 2 * 3_600);
    ask(&f, &fake, TOM_EMAIL, BROWSER_A, 3).await; // fresh, stays
    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.magic_links, 2);
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.magic_link").await,
        1
    );
}

#[tokio::test]
async fn erasure_removes_a_persons_links() {
    let (f, _router, fake) = magic_env().await;
    ask(&f, &fake, TOM_EMAIL, BROWSER_A, 1).await;
    let done = f
        .identity
        .privacy_erase(&[TOM.as_uuid()], &[], &[], &|_| None)
        .await
        .unwrap();
    let deleted: u64 = done
        .iter()
        .filter(|d| d.store == "identity.magic_link" && d.kind == DoneKind::Deleted)
        .map(|d| d.count)
        .sum();
    assert_eq!(deleted, 1, "{done:?}");
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.magic_link").await,
        0
    );
    let _ = StartSession::new(TOM, SignInMethod::MagicLink);
}
