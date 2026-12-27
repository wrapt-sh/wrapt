//! Sessions (plan D8): cookies, lifetimes, rotation, sign-out, revocation. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::{
    Fixture, MAYA, TOM, admin_cx, advance, authenticate, cookie_headers, cookie_pair, fixture,
    fixture_with, https_config, seeds, sign_in,
};
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, PrincipalKind};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{
    Authentication, GrantTarget, IdentityEvent, SignInMethod, StartSession, UserStatus,
};

const DAY: i64 = 86_400;
const HOUR: i64 = 3_600;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn attributes(set_cookie: &str) -> Vec<String> {
    set_cookie
        .split(';')
        .skip(1)
        .map(|a| a.trim().to_owned())
        .collect()
}

async fn resolves(f: &Fixture, set_cookie: &str) -> bool {
    !matches!(
        authenticate(&f.identity, &cookie_headers(set_cookie))
            .await
            .unwrap(),
        Authentication::Anonymous
    )
}

async fn last_seen(f: &Fixture, id: Uuid) -> Timestamp {
    query_scalar("SELECT last_seen_at FROM identity.session WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn http_origin_cookie_has_no_secure_and_no_host_prefix() {
    let f = seeded().await;
    assert_eq!(f.identity.session_cookie_name(), "wrapt_session");
    let s = sign_in(&f, TOM).await;
    assert!(
        s.set_cookie.starts_with("wrapt_session="),
        "{}",
        s.set_cookie
    );
    let attrs = attributes(&s.set_cookie);
    for want in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=2592000"] {
        assert!(attrs.iter().any(|a| a == want), "{want} in {attrs:?}");
    }
    assert!(!attrs.iter().any(|a| a == "Secure"));
    assert!(!attrs.iter().any(|a| a.starts_with("Domain")));
    let clear = f.identity.clear_session_cookie();
    assert!(clear.starts_with("wrapt_session=;"), "{clear}");
    let attrs = attributes(&clear);
    for want in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=0"] {
        assert!(attrs.iter().any(|a| a == want), "{want} in {attrs:?}");
    }
    assert!(!attrs.iter().any(|a| a == "Secure"));
}

#[tokio::test]
async fn https_origin_cookie_is_secure_and_host_prefixed() {
    let f = fixture_with(https_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    assert_eq!(f.identity.session_cookie_name(), "__Host-wrapt_session");
    let s = sign_in(&f, MAYA).await;
    assert!(
        s.set_cookie.starts_with("__Host-wrapt_session="),
        "{}",
        s.set_cookie
    );
    let attrs = attributes(&s.set_cookie);
    for want in [
        "Secure",
        "HttpOnly",
        "SameSite=Lax",
        "Path=/",
        "Max-Age=43200",
    ] {
        assert!(attrs.iter().any(|a| a == want), "{want} in {attrs:?}");
    }
    assert!(!attrs.iter().any(|a| a.starts_with("Domain")));
    let clear = f.identity.clear_session_cookie();
    assert!(clear.starts_with("__Host-wrapt_session=;"), "{clear}");
    let attrs = attributes(&clear);
    for want in ["Secure", "HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=0"] {
        assert!(attrs.iter().any(|a| a == want), "{want} in {attrs:?}");
    }
    // The cookie resolves over the https configuration too.
    assert!(resolves(&f, &s.set_cookie).await);
}

#[tokio::test]
async fn the_id_is_random_and_only_its_hash_is_stored() {
    let f = seeded().await;
    let a = sign_in(&f, TOM).await;
    let b = sign_in(&f, TOM).await;
    let value = cookie_pair(&a.set_cookie).split_once('=').unwrap().1;
    assert_eq!(value.len(), 43);
    assert!(
        value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
    assert_ne!(cookie_pair(&a.set_cookie), cookie_pair(&b.set_cookie));
    let raw = {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(value)
            .unwrap()
    };
    assert_eq!(raw.len(), 32);
    let stored: Vec<u8> = query_scalar("SELECT id_hash FROM identity.session WHERE id = $1")
        .bind(a.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(&raw).to_vec());
    let secret: Vec<u8> = query_scalar("SELECT csrf_secret FROM identity.session WHERE id = $1")
        .bind(a.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(secret.len(), 32);
    assert_ne!(secret, raw);
    // The CSRF token is the secret, base64url.
    assert_eq!(a.info.csrf_token.len(), 43);
    let debug = format!("{:?}", a.info);
    assert!(!debug.contains(&a.info.csrf_token), "{debug}");
}

#[tokio::test]
async fn start_session_records_method_ip_agent_and_auth_time() {
    let f = seeded().await;
    let t = f.clock.now();
    let long_agent = "x".repeat(600);
    let s = f
        .identity
        .start_session(StartSession {
            user_id: TOM,
            method: SignInMethod::Google,
            auth_time: Some(t),
            presented: None,
            ip: Some("203.0.113.9".parse().unwrap()),
            user_agent: Some(&long_agent),
            provider_id: None,
        })
        .await
        .unwrap();
    assert_eq!(s.info.auth_time, Some(t));
    let (method, ip, agent): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT sign_in_method, host(ip), user_agent FROM identity.session WHERE id = $1",
    )
    .bind(s.info.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(method, "google");
    assert_eq!(ip.as_deref(), Some("203.0.113.9"));
    assert_eq!(agent.unwrap().chars().count(), 512);
    assert_eq!(
        f.sink.take(),
        vec![IdentityEvent::SignedIn {
            user_id: TOM,
            method: SignInMethod::Google
        }]
    );
    // The principal carries the session's auth time.
    let auth = authenticate(&f.identity, &cookie_headers(&s.set_cookie))
        .await
        .unwrap();
    let Authentication::Session { principal, session } = auth else {
        panic!("expected a session");
    };
    assert_eq!(principal.kind, PrincipalKind::Session);
    assert_eq!(principal.auth_time, Some(t));
    assert_eq!(session.id, s.info.id);
    assert_eq!(session.csrf_token, s.info.csrf_token);
}

#[tokio::test]
async fn a_session_needs_an_active_real_user() {
    let f = seeded().await;
    for user in [UserId::new(), wrapt_core::principal::SYSTEM_USER_ID] {
        let e = f
            .identity
            .start_session(StartSession::new(user, SignInMethod::Dev))
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
    }
    f.identity
        .set_status(&admin_cx(&f, MAYA, 60), TOM, UserStatus::Suspended)
        .await
        .unwrap();
    let e = f
        .identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Unauthenticated);
    let n: i64 = query_scalar("SELECT count(*) FROM identity.session WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn member_session_idle_is_seven_days_and_absolute_thirty() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    advance(&f, 6 * DAY);
    assert!(resolves(&f, &s.set_cookie).await, "used on day 6");
    advance(&f, 6 * DAY);
    assert!(
        resolves(&f, &s.set_cookie).await,
        "used on day 12, idle 6 days"
    );
    advance(&f, 8 * DAY);
    assert!(!resolves(&f, &s.set_cookie).await, "idle 8 days");

    let s = sign_in(&f, TOM).await;
    // Used every 5 days: idle never expires, the absolute 30 days does.
    for _ in 0..5 {
        advance(&f, 5 * DAY);
        assert!(resolves(&f, &s.set_cookie).await);
    }
    advance(&f, 5 * DAY + 1);
    assert!(!resolves(&f, &s.set_cookie).await, "absolute 30 days");
}

#[tokio::test]
async fn admin_session_lasts_twelve_hours_in_total() {
    let f = seeded().await;
    let s = sign_in(&f, MAYA).await;
    advance(&f, 6 * HOUR);
    assert!(resolves(&f, &s.set_cookie).await);
    advance(&f, 5 * HOUR + 50 * 60);
    assert!(resolves(&f, &s.set_cookie).await, "11h50m");
    advance(&f, 11 * 60);
    assert!(!resolves(&f, &s.set_cookie).await, "12h01m");
}

#[tokio::test]
async fn a_session_that_expired_in_the_cache_fails_within_the_ttl() {
    let f = seeded().await;
    let s = sign_in(&f, MAYA).await;
    advance(&f, 11 * HOUR + 59 * 60 + 50);
    assert!(resolves(&f, &s.set_cookie).await, "cached at 11h59m50s");
    advance(&f, 15);
    assert!(
        !resolves(&f, &s.set_cookie).await,
        "15 s later is past the 12 h lifetime, inside the 30 s cache"
    );
}

#[tokio::test]
async fn a_member_promoted_to_admin_mid_session_expires_twelve_hours_after_creation() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    advance(&f, 2 * HOUR);
    f.identity
        .set_role(
            &admin_cx(&f, MAYA, 60),
            TOM,
            wrapt_core::principal::Role::Admin,
        )
        .await
        .unwrap();
    advance(&f, 9 * HOUR);
    assert!(resolves(&f, &s.set_cookie).await, "11 h after creation");
    advance(&f, 2 * HOUR);
    assert!(!resolves(&f, &s.set_cookie).await, "13 h after creation");
    // The stored expiry was 30 days; the tier is applied at resolution.
    let days: f64 = query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::float8 / 86400 FROM identity.session WHERE id = $1",
    )
    .bind(s.info.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!((days - 30.0).abs() < 0.01);
}

#[tokio::test]
async fn a_member_granted_a_data_class_mid_session_expires_twelve_hours_after_creation() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    advance(&f, HOUR);
    f.identity
        .grant_data_class(
            &admin_cx(&f, MAYA, 60),
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "quarterly review",
            None,
        )
        .await
        .unwrap();
    advance(&f, 10 * HOUR);
    assert!(resolves(&f, &s.set_cookie).await);
    advance(&f, 2 * HOUR);
    assert!(!resolves(&f, &s.set_cookie).await);
    // A new session of the same user is a twelve-hour one from the start.
    let s2 = sign_in(&f, TOM).await;
    assert!(attributes(&s2.set_cookie).contains(&"Max-Age=43200".to_owned()));
}

#[tokio::test]
async fn last_seen_is_refreshed_at_most_once_a_minute() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let t0 = f.clock.now();
    advance(&f, 31);
    assert!(resolves(&f, &s.set_cookie).await);
    assert_eq!(last_seen(&f, s.info.id).await, t0, "31 s: not refreshed");
    advance(&f, 30);
    assert!(resolves(&f, &s.set_cookie).await);
    let t61 = f.clock.now();
    assert_eq!(last_seen(&f, s.info.id).await, t61, "61 s: refreshed");
    advance(&f, 31);
    assert!(resolves(&f, &s.set_cookie).await);
    assert_eq!(last_seen(&f, s.info.id).await, t61, "31 s later: not again");
    let idle: Timestamp =
        query_scalar("SELECT idle_expires_at FROM identity.session WHERE id = $1")
            .bind(s.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        idle,
        Timestamp::from_jiff(t61.as_jiff() + jiff::SignedDuration::from_secs(7 * DAY))
    );
}

#[tokio::test]
async fn rotation_revokes_the_presented_session() {
    let f = seeded().await;
    let old = sign_in(&f, TOM).await;
    f.sink.take();
    let old_headers = cookie_headers(&old.set_cookie);
    let new = f
        .identity
        .start_session(StartSession {
            presented: Some(&old_headers),
            ..StartSession::new(TOM, SignInMethod::Dev)
        })
        .await
        .unwrap();
    assert_ne!(new.info.id, old.info.id);
    assert_ne!(new.info.csrf_token, old.info.csrf_token);
    let (reason, revoked): (Option<String>, bool) = sqlx::query_as(
        "SELECT revoked_reason, revoked_at IS NOT NULL FROM identity.session WHERE id = $1",
    )
    .bind(old.info.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(revoked);
    assert_eq!(reason.as_deref(), Some("rotated"));
    // Immediately: the old cookie no longer resolves, the new one does.
    assert!(!resolves(&f, &old.set_cookie).await);
    assert!(resolves(&f, &new.set_cookie).await);
    let events = f.sink.take();
    assert!(events.contains(&IdentityEvent::SessionRevoked {
        user_id: TOM,
        session_id: old.info.id,
        reason: "rotated".to_owned(),
        by: TOM
    }));
    assert!(events.contains(&IdentityEvent::SignedIn {
        user_id: TOM,
        method: SignInMethod::Dev
    }));
}

#[tokio::test]
async fn a_presented_cookie_that_does_not_resolve_is_ignored() {
    let f = seeded().await;
    let mut junk = http::HeaderMap::new();
    junk.insert(
        http::header::COOKIE,
        http::HeaderValue::from_static("wrapt_session=not-a-session"),
    );
    let s = f
        .identity
        .start_session(StartSession {
            presented: Some(&junk),
            ..StartSession::new(TOM, SignInMethod::Dev)
        })
        .await
        .unwrap();
    assert!(resolves(&f, &s.set_cookie).await);
}

#[tokio::test]
async fn sign_out_revokes_clears_and_evicts() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let headers = cookie_headers(&s.set_cookie);
    assert!(resolves(&f, &s.set_cookie).await, "cached");
    f.sink.take();
    let clear = f.identity.sign_out(&headers).await.unwrap();
    assert_eq!(clear, f.identity.clear_session_cookie());
    let reason: Option<String> =
        query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
            .bind(s.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("signed_out"));
    assert_eq!(
        f.sink.take(),
        vec![IdentityEvent::SignedOut {
            user_id: TOM,
            session_id: s.info.id
        }]
    );
    assert!(
        !resolves(&f, &s.set_cookie).await,
        "no waiting for the cache"
    );
    // Signing out without a session still clears the cookie and records nothing.
    let clear = f.identity.sign_out(&http::HeaderMap::new()).await.unwrap();
    assert_eq!(clear, f.identity.clear_session_cookie());
    assert!(f.sink.take().is_empty());
}

#[tokio::test]
async fn revoking_another_users_sessions_needs_step_up_but_ones_own_does_not() {
    let f = seeded().await;
    let tom = sign_in(&f, TOM).await;
    // An admin whose sign-in is 20 minutes old.
    let stale = admin_cx(&f, MAYA, 20 * 60);
    let e = f
        .identity
        .sessions()
        .revoke_all_for_user(&stale, TOM, "support")
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    assert!(resolves(&f, &tom.set_cookie).await);
    // Anyone may end all of their own sessions without step-up.
    let own = f
        .identity
        .sessions()
        .revoke_all_for_user(&stale, MAYA, "own")
        .await
        .unwrap();
    assert_eq!(own, 0);
    // A fresh sign-in passes.
    let n = f
        .identity
        .sessions()
        .revoke_all_for_user(&admin_cx(&f, MAYA, 60), TOM, "support")
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn revoke_all_for_user_ends_every_session_at_once() {
    let f = seeded().await;
    let a = sign_in(&f, TOM).await;
    let b = sign_in(&f, TOM).await;
    let other = sign_in(&f, MAYA).await;
    assert!(resolves(&f, &a.set_cookie).await && resolves(&f, &b.set_cookie).await);
    f.sink.take();
    let n = f
        .identity
        .sessions()
        .revoke_all_for_user(&admin_cx(&f, MAYA, 60), TOM, "support")
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert!(!resolves(&f, &a.set_cookie).await);
    assert!(!resolves(&f, &b.set_cookie).await);
    assert!(resolves(&f, &other.set_cookie).await);
    assert_eq!(f.sink.take().len(), 2);
    // A member may not do it for someone else.
    let e = f
        .identity
        .sessions()
        .revoke_all_for_user(&support::member_cx(&f, TOM), MAYA, "x")
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    // Revoked rows stay for the audit trail.
    let n: i64 = query_scalar("SELECT count(*) FROM identity.session WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn the_session_list_omits_sessions_a_stricter_tier_has_expired() {
    let f = seeded().await;
    let old = sign_in(&f, TOM).await;
    advance(&f, 10 * HOUR);
    let new = sign_in(&f, TOM).await;
    let cx = support::member_cx(&f, TOM);
    let ids =
        |l: Vec<wrapt_identity::SessionSummary>| l.into_iter().map(|s| s.id).collect::<Vec<_>>();
    let both = ids(f.identity.sessions().list_mine(&cx, None).await.unwrap());
    assert!(both.contains(&old.info.id) && both.contains(&new.info.id));
    // Promoted: the 12 h tier now applies, and the old session is 13 h old after this advance.
    f.identity
        .set_role(
            &admin_cx(&f, MAYA, 60),
            TOM,
            wrapt_core::principal::Role::Admin,
        )
        .await
        .unwrap();
    advance(&f, 3 * HOUR);
    assert!(!resolves(&f, &old.set_cookie).await);
    assert!(resolves(&f, &new.set_cookie).await);
    let after = ids(f.identity.sessions().list_mine(&cx, None).await.unwrap());
    assert_eq!(
        after,
        vec![new.info.id],
        "the expired session is not listed"
    );
}

#[tokio::test]
async fn a_pat_principal_cannot_list_or_revoke_browser_sessions() {
    use wrapt_identity::CreatePat;
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    for scopes in [None, Some(vec!["tasks:read".parse().unwrap()])] {
        let made = f
            .identity
            .tokens()
            .create(
                &support::member_cx(&f, TOM),
                CreatePat {
                    name: "cli".to_owned(),
                    scopes,
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        let Authentication::Pat { principal, .. } =
            authenticate(&f.identity, &support::bearer(&made.token))
                .await
                .unwrap()
        else {
            panic!("expected a PAT");
        };
        assert_eq!(principal.kind, PrincipalKind::Pat);
        let cx = wrapt_testkit::ctx_for((*principal).clone(), f.clock.clone());
        let e = f
            .identity
            .sessions()
            .list_mine(&cx, None)
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Forbidden);
        let e = f
            .identity
            .sessions()
            .revoke_mine(&cx, s.info.id)
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Forbidden);
    }
    assert!(resolves(&f, &s.set_cookie).await, "nothing was revoked");
    let cx = support::member_cx(&f, TOM);
    assert_eq!(
        f.identity
            .sessions()
            .list_mine(&cx, None)
            .await
            .unwrap()
            .len(),
        1
    );
    f.identity
        .sessions()
        .revoke_mine(&cx, s.info.id)
        .await
        .unwrap();
    assert!(!resolves(&f, &s.set_cookie).await);
}

// --- the old cookie names (ADR-0113, one release) ---

/// The same cookie pair under a pre-rename name (`workplace` or `harness` generation).
fn legacy_headers_as(set_cookie: &str, generation: &str) -> http::HeaderMap {
    let pair = set_cookie.split(';').next().unwrap();
    let value = pair.split_once('=').unwrap().1;
    let name = if set_cookie.contains("; Secure") {
        format!("__Host-{generation}_session")
    } else {
        format!("{generation}_session")
    };
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::COOKIE,
        http::HeaderValue::from_str(&format!("{name}={value}")).unwrap(),
    );
    headers
}

fn legacy_headers(set_cookie: &str) -> http::HeaderMap {
    legacy_headers_as(set_cookie, "harness")
}

#[tokio::test]
async fn a_sign_in_sets_only_the_new_cookie_and_clears_both_old_ones() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    assert!(s.set_cookie.starts_with(f.identity.session_cookie_name()));
    assert!(s.set_cookie.contains("wrapt_session="));
    assert_eq!(s.clear_legacy_cookies.len(), 2);
    assert!(s.clear_legacy_cookies[0].contains("workplace_session=;"));
    assert!(s.clear_legacy_cookies[1].contains("harness_session=;"));
    for c in &s.clear_legacy_cookies {
        assert!(c.contains("Max-Age=0"));
    }
    assert_eq!(
        s.clear_legacy_cookies,
        f.identity.clear_legacy_session_cookies()
    );
}

#[tokio::test]
async fn the_workplace_cookie_name_resolves_the_session_and_sign_out_ends_it() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let headers = legacy_headers_as(&s.set_cookie, "workplace");
    let clear = f.identity.sign_out(&headers).await.unwrap();
    assert_eq!(clear, f.identity.clear_session_cookie());
    assert!(!resolves(&f, &s.set_cookie).await);
}

#[tokio::test]
async fn the_old_cookie_name_resolves_the_session_and_sign_out_ends_it() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let headers = legacy_headers(&s.set_cookie);
    let clear = f.identity.sign_out(&headers).await.unwrap();
    assert_eq!(clear, f.identity.clear_session_cookie());
    assert!(
        !resolves(&f, &s.set_cookie).await,
        "signing out with the old cookie revoked the session"
    );
}
