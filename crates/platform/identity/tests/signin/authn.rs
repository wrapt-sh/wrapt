//! Credential resolution (plan D10): order, listeners and the cache. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::{HeaderMap, HeaderValue};
use support::{
    Fixture, MAYA, TOM, admin_cx, advance, authenticate, base_config, bearer, big_db, build,
    cookie_headers, fixture, member_cx, seeds, sign_in,
};
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authorization, Credentials};
use wrapt_core::principal::{DataClass, PrincipalKind, Role};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{
    Authentication, CreatePat, CredentialRequest, GrantTarget, Listener, UserStatus, generate_pat,
};

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn merged(a: &HeaderMap, b: &HeaderMap) -> HeaderMap {
    let mut h = a.clone();
    for (k, v) in b {
        h.append(k.clone(), v.clone());
    }
    h
}

async fn pat_for(f: &Fixture, user: wrapt_core::id::UserId) -> String {
    f.identity
        .tokens()
        .create(
            &member_cx(f, user),
            CreatePat {
                name: "t".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

fn code(r: Result<Authentication, wrapt_identity::IdentityError>) -> ErrorCode {
    r.unwrap_err().error_code()
}

#[tokio::test]
async fn no_credentials_is_anonymous() {
    let f = seeded().await;
    let a = authenticate(&f.identity, &HeaderMap::new()).await.unwrap();
    assert!(matches!(a, Authentication::Anonymous));
    assert!(a.principal().is_none());
    assert!(a.actor().is_none());
}

#[tokio::test]
async fn a_session_cookie_resolves_to_a_session_principal() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let a = authenticate(&f.identity, &cookie_headers(&s.set_cookie))
        .await
        .unwrap();
    let p = a.principal().unwrap();
    assert_eq!(
        (p.user_id, p.role, p.kind),
        (TOM, Role::Member, PrincipalKind::Session)
    );
    assert_eq!(a.actor(), Some(Actor::User { user_id: TOM }));
    let Authentication::Session { session, .. } = &a else {
        panic!("session")
    };
    assert_eq!(session.id, s.info.id);
}

#[tokio::test]
async fn cookie_is_found_among_other_cookies_and_headers() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let pair = s.set_cookie.split(';').next().unwrap().to_owned();
    let mut h = HeaderMap::new();
    h.append("cookie", HeaderValue::from_static("a=1; b=2"));
    h.append(
        "cookie",
        HeaderValue::from_str(&format!("c=3; {pair}; d=4")).unwrap(),
    );
    assert!(
        authenticate(&f.identity, &h)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    // A cookie of a similar name does not count.
    let mut h = HeaderMap::new();
    h.append(
        "cookie",
        HeaderValue::from_str(&format!("x{pair}")).unwrap(),
    );
    assert!(matches!(
        authenticate(&f.identity, &h).await.unwrap(),
        Authentication::Anonymous
    ));
}

#[tokio::test]
async fn a_cookie_that_does_not_resolve_is_ignored() {
    let f = seeded().await;
    for value in [
        "wrapt_session=",
        "wrapt_session=short",
        "wrapt_session=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        "wrapt_session=%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%",
    ] {
        let mut h = HeaderMap::new();
        h.insert("cookie", HeaderValue::from_static(value));
        assert!(
            matches!(
                authenticate(&f.identity, &h).await.unwrap(),
                Authentication::Anonymous
            ),
            "{value}"
        );
    }
    // A stale cookie falls through to a valid Bearer token rather than failing.
    let token = pat_for(&f, TOM).await;
    let mut h = bearer(&token);
    h.insert("cookie", HeaderValue::from_static("wrapt_session=short"));
    assert!(matches!(
        authenticate(&f.identity, &h).await.unwrap(),
        Authentication::Pat { .. }
    ));
}

#[tokio::test]
async fn a_resolving_cookie_wins_over_bearer() {
    let f = seeded().await;
    let s = sign_in(&f, MAYA).await;
    let token = pat_for(&f, TOM).await;
    let h = merged(&cookie_headers(&s.set_cookie), &bearer(&token));
    let a = authenticate(&f.identity, &h).await.unwrap();
    assert!(matches!(a, Authentication::Session { .. }));
    assert_eq!(a.principal().unwrap().user_id, MAYA);
}

#[tokio::test]
async fn bearer_resolves_a_pat_and_the_scheme_is_case_insensitive() {
    let f = seeded().await;
    let token = pat_for(&f, TOM).await;
    for scheme in ["Bearer", "bearer", "BEARER"] {
        let mut h = HeaderMap::new();
        h.insert(
            "authorization",
            HeaderValue::from_str(&format!("{scheme} {token}")).unwrap(),
        );
        let a = authenticate(&f.identity, &h).await.unwrap();
        let Authentication::Pat { principal, .. } = &a else {
            panic!("pat")
        };
        assert_eq!(principal.user_id, TOM);
        assert_eq!(a.actor(), Some(Actor::User { user_id: TOM }));
    }
}

#[tokio::test]
async fn an_invalid_bearer_is_unauthenticated_never_anonymous() {
    let f = seeded().await;
    let valid_shape = generate_pat();
    let values = vec![
        format!("Bearer {valid_shape}"),
        "Bearer ".to_owned(),
        "Bearer".to_owned(),
        "Bearer garbage".to_owned(),
        "Basic dXNlcjpwYXNz".to_owned(),
        format!("Bearer hrn_sat_{}", &valid_shape[8..]),
        format!("Bearer hrn_agt_{}", &valid_shape[8..]),
        "Bearer hrn_sat_abc".to_owned(),
        "Bearer hrn_agt_abc".to_owned(),
        "Bearer eyJhbGciOiJSUzI1NiJ9.e30.sig".to_owned(),
        format!("Token {valid_shape}"),
    ];
    for v in values {
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_str(&v).unwrap());
        assert_eq!(
            code(authenticate(&f.identity, &h).await),
            ErrorCode::Unauthenticated,
            "{v}"
        );
    }
}

#[tokio::test]
async fn the_sandbox_listener_refuses_human_credentials() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let sandbox = |h: &HeaderMap| {
        let identity = f.identity.clone();
        let h = h.clone();
        async move {
            identity
                .authenticate(&CredentialRequest {
                    headers: &h,
                    listener: Listener::Sandbox,
                    peer_ip: None,
                })
                .await
        }
    };
    assert!(matches!(
        sandbox(&HeaderMap::new()).await.unwrap(),
        Authentication::Anonymous
    ));
    let mut junk = HeaderMap::new();
    junk.insert("cookie", HeaderValue::from_static("wrapt_session=whatever"));
    for h in [
        cookie_headers(&s.set_cookie),
        bearer(&token),
        bearer("hrn_agt_anything"),
        junk,
    ] {
        assert_eq!(code(sandbox(&h).await), ErrorCode::Unauthenticated);
    }
}

#[tokio::test]
async fn a_cache_hit_avoids_the_database_and_expires_after_thirty_seconds() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 2);
    let pool = db.pool().clone();
    let f = build(test, db, base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let cookie = cookie_headers(&s.set_cookie);
    let bearer_h = bearer(&token);
    assert!(
        authenticate(&f.identity, &cookie)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    assert!(
        authenticate(&f.identity, &bearer_h)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    pool.close().await;
    // Hits: no connection is needed.
    advance(&f, 29);
    assert!(
        authenticate(&f.identity, &cookie)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    assert!(
        authenticate(&f.identity, &bearer_h)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    // After 30 s of the injected clock the entry is stale and the lookup needs the database.
    advance(&f, 1);
    let e = authenticate(&f.identity, &cookie).await.unwrap_err();
    assert_ne!(e.error_code(), ErrorCode::Unauthenticated, "{e}");
    let e = authenticate(&f.identity, &bearer_h).await.unwrap_err();
    assert_ne!(e.error_code(), ErrorCode::Unauthenticated, "{e}");
}

#[tokio::test]
async fn a_cached_principal_is_refreshed_after_the_ttl() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let h = cookie_headers(&s.set_cookie);
    let role = || async {
        authenticate(&f.identity, &h)
            .await
            .unwrap()
            .principal()
            .unwrap()
            .role
    };
    assert_eq!(role().await, Role::Member);
    // Changed behind identity's back (another process): seen after the TTL.
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    advance(&f, 10);
    assert_eq!(role().await, Role::Member);
    advance(&f, 21);
    assert_eq!(role().await, Role::Guest);
}

#[tokio::test]
async fn deactivating_a_user_fails_their_credentials_at_once() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let (c, b) = (cookie_headers(&s.set_cookie), bearer(&token));
    assert!(
        authenticate(&f.identity, &c)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    assert!(
        authenticate(&f.identity, &b)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    f.identity
        .set_status(&admin_cx(&f, MAYA, 60), TOM, UserStatus::Deactivated)
        .await
        .unwrap();
    assert!(matches!(
        authenticate(&f.identity, &c).await.unwrap(),
        Authentication::Anonymous
    ));
    assert_eq!(
        code(authenticate(&f.identity, &b).await),
        ErrorCode::Unauthenticated
    );
}

#[tokio::test]
async fn a_status_changed_behind_the_cache_fails_after_the_ttl() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let h = cookie_headers(&s.set_cookie);
    assert!(
        authenticate(&f.identity, &h)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    advance(&f, 31);
    assert!(matches!(
        authenticate(&f.identity, &h).await.unwrap(),
        Authentication::Anonymous
    ));
}

#[tokio::test]
async fn role_and_grant_changes_show_at_once_in_this_process() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let (c, b) = (cookie_headers(&s.set_cookie), bearer(&token));
    authenticate(&f.identity, &c).await.unwrap();
    authenticate(&f.identity, &b).await.unwrap();
    let admin = admin_cx(&f, MAYA, 60);

    f.identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "r",
            None,
        )
        .await
        .unwrap();
    let p = authenticate(&f.identity, &c).await.unwrap();
    assert_eq!(
        p.principal().unwrap().data_classes.wire_names(),
        vec!["revenue"]
    );
    let grant: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM identity.\"grant\" WHERE principal_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    f.identity.revoke_grant(&admin, grant).await.unwrap();
    let p = authenticate(&f.identity, &c).await.unwrap();
    assert!(p.principal().unwrap().data_classes.is_empty());

    f.identity.set_role(&admin, TOM, Role::Guest).await.unwrap();
    for h in [&c, &b] {
        let a = authenticate(&f.identity, h).await.unwrap();
        assert_eq!(a.principal().unwrap().role, Role::Guest);
    }
}

#[tokio::test]
async fn revoking_a_session_evicts_it_at_once_and_leaves_the_others_valid() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let other = sign_in(&f, TOM).await;
    let c = cookie_headers(&s.set_cookie);
    let o = cookie_headers(&other.set_cookie);
    authenticate(&f.identity, &c).await.unwrap();
    authenticate(&f.identity, &o).await.unwrap();
    f.identity
        .sessions()
        .revoke_mine(&member_cx(&f, TOM), s.info.id)
        .await
        .unwrap();
    assert!(matches!(
        authenticate(&f.identity, &c).await.unwrap(),
        Authentication::Anonymous
    ));
    assert!(
        authenticate(&f.identity, &o)
            .await
            .unwrap()
            .principal()
            .is_some()
    );
}

#[tokio::test]
async fn a_pat_principal_cannot_pass_step_up() {
    let f = seeded().await;
    let token = pat_for(&f, MAYA).await;
    let a = authenticate(&f.identity, &bearer(&token)).await.unwrap();
    let p = a.principal().unwrap();
    assert!(wrapt_authz::require_step_up(p, wrapt_core::Clock::now(f.clock.as_ref())).is_err());
}

/// What a resolution produced, comparable across the two entry points.
fn outcome(r: Result<Authentication, wrapt_identity::IdentityError>) -> String {
    match r {
        Ok(a) => format!("{a:?}"),
        Err(e) => format!("error {:?}", e.error_code()),
    }
}

/// The cookie value of a `name=value` pair.
fn cookie_value(headers: &HeaderMap) -> Option<String> {
    let v = headers.get(http::header::COOKIE)?.to_str().ok()?;
    Some(v.split_once('=')?.1.to_owned())
}

#[tokio::test]
async fn resolve_agrees_with_authenticate_for_every_case_of_this_file() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let cookie = cookie_headers(&s.set_cookie);
    let mut junk = HeaderMap::new();
    junk.insert("cookie", HeaderValue::from_static("wrapt_session=whatever"));
    let basic = {
        let mut h = HeaderMap::new();
        h.insert(
            "authorization",
            HeaderValue::from_static("Basic dXNlcjpwYXNz"),
        );
        h
    };
    let lower = {
        let mut h = HeaderMap::new();
        h.insert(
            "authorization",
            HeaderValue::from_str(&format!("bearer {token}")).unwrap(),
        );
        h
    };
    let empty_auth = {
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_static(""));
        h
    };
    let cookie_and_bearer = merged(&cookie, &bearer(&token));
    let junk_and_bearer = merged(&junk, &bearer(&token));
    let cases: Vec<(&str, HeaderMap, Listener)> = vec![
        ("none", HeaderMap::new(), Listener::Public),
        ("cookie", cookie.clone(), Listener::Public),
        ("junk cookie", junk.clone(), Listener::Public),
        (
            "cookie and bearer",
            cookie_and_bearer.clone(),
            Listener::Public,
        ),
        ("junk cookie and bearer", junk_and_bearer, Listener::Public),
        ("bearer", bearer(&token), Listener::Public),
        ("lowercase bearer", lower, Listener::Public),
        ("bad bearer", bearer("hrn_pat_nonsense"), Listener::Public),
        ("agent bearer", bearer("hrn_agt_anything"), Listener::Public),
        ("basic", basic, Listener::Public),
        ("empty authorization", empty_auth, Listener::Public),
        ("sandbox none", HeaderMap::new(), Listener::Sandbox),
        ("sandbox cookie", cookie, Listener::Sandbox),
        ("sandbox junk cookie", junk, Listener::Sandbox),
        ("sandbox bearer", bearer(&token), Listener::Sandbox),
        ("sandbox both", cookie_and_bearer, Listener::Sandbox),
    ];
    for (name, headers, listener) in cases {
        let via_headers = f
            .identity
            .authenticate(&CredentialRequest {
                headers: &headers,
                listener,
                peer_ip: None,
            })
            .await;
        let creds = Credentials {
            listener,
            session: cookie_value(&headers),
            authorization: headers.get("authorization").map(|v| {
                v.to_str()
                    .map_or(Authorization::Other, Authorization::parse)
            }),
            client_ip: None,
            sandbox: None,
        };
        let via_resolve = f.identity.resolve(&creds).await;
        assert_eq!(outcome(via_headers), outcome(via_resolve), "{name}");
    }
}

#[tokio::test]
async fn a_change_made_behind_the_cache_shows_at_once_after_a_public_eviction() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let h = cookie_headers(&s.set_cookie);
    let role = |a: Authentication| a.principal().unwrap().role;
    assert_eq!(
        role(authenticate(&f.identity, &h).await.unwrap()),
        Role::Member
    );
    // Another process changed the role: this process still serves the cached principal.
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        role(authenticate(&f.identity, &h).await.unwrap()),
        Role::Member,
        "within the cache's thirty seconds the stale principal is served"
    );

    // Evicting another user changes nothing; evicting this one refreshes at once.
    f.identity.evict_cached_user(MAYA);
    assert_eq!(
        role(authenticate(&f.identity, &h).await.unwrap()),
        Role::Member
    );
    f.identity.evict_cached_user(TOM);
    assert_eq!(
        role(authenticate(&f.identity, &h).await.unwrap()),
        Role::Guest
    );
}

#[tokio::test]
async fn evicting_everything_refreshes_every_cached_principal() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat_for(&f, TOM).await;
    let (c, b) = (cookie_headers(&s.set_cookie), bearer(&token));
    authenticate(&f.identity, &c).await.unwrap();
    authenticate(&f.identity, &b).await.unwrap();
    sqlx::query("UPDATE identity.\"user\" SET role = 'guest' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.evict_cached_all();
    for h in [&c, &b] {
        let a = authenticate(&f.identity, h).await.unwrap();
        assert_eq!(a.principal().unwrap().role, Role::Guest);
    }
}
