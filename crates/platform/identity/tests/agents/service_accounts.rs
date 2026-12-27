//! Minimal service accounts (AG3 plan D7, ADR-0009 "PATs, CLI login and service accounts"):
//! creation, listing and revocation by the system or an admin, and the resolution of `hrn_sat_`
//! tokens on the sandbox listener. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, admin_cx, advance, cx_with, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authenticator, Authorization, Credentials};
use wrapt_core::principal::{PrincipalKind, Role, SYSTEM_USER_ID, Scope};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx, ErrorCode, HasErrorCode};
use wrapt_identity::{
    Authentication, CreateServiceAccount, CreatedServiceAccount, IdentityError, IdentityEvent,
    Listener, generate_pat, generate_service_account_token, pat_is_well_formed,
    service_account_token_is_well_formed,
};
use wrapt_testkit::system_ctx;

const DAY: i64 = 86_400;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn sys(f: &Fixture) -> Ctx {
    system_ctx(f.clock.clone())
}

fn scope(s: &str) -> Scope {
    s.parse().unwrap()
}

fn request(name: &str) -> CreateServiceAccount {
    CreateServiceAccount {
        name: name.to_owned(),
        scopes: vec![scope("sandbox:admin")],
        expires_in_days: None,
    }
}

async fn create(f: &Fixture, name: &str) -> CreatedServiceAccount {
    f.identity
        .service_accounts()
        .create(&sys(f), request(name))
        .await
        .unwrap()
}

fn sandbox_creds(token: &str) -> Credentials {
    Credentials {
        listener: Listener::Sandbox,
        session: None,
        authorization: Some(Authorization::Bearer(token.to_owned())),
        client_ip: None,
        sandbox: None,
    }
}

async fn resolve(f: &Fixture, token: &str) -> Result<Authentication, IdentityError> {
    f.identity.resolve(&sandbox_creds(token)).await
}

fn unauthenticated(r: &Result<Authentication, IdentityError>) {
    assert!(
        matches!(r, Err(IdentityError::Unauthenticated)),
        "expected unauthenticated, got {r:?}"
    );
}

async fn sql(f: &Fixture, statement: &str, id: Uuid) {
    sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[test]
fn the_token_format_is_the_pat_format_with_the_sat_prefix() {
    // `generate` is private; a created token is checked below. Here: the shape check only.
    let pat = generate_pat();
    assert!(!service_account_token_is_well_formed(&pat));
    assert!(!service_account_token_is_well_formed(""));
    assert!(!service_account_token_is_well_formed("hrn_sat_"));
    let retagged = pat.replacen("hrn_pat_", "hrn_sat_", 1);
    // The checksum covers the prefix, so a retagged PAT is refused.
    assert!(!service_account_token_is_well_formed(&retagged));
    assert!(pat_is_well_formed(&pat));
}

#[tokio::test]
async fn the_system_creates_lists_and_revokes_and_the_token_is_shown_once() {
    let f = seeded().await;
    let a = create(&f, "egress-tier").await;
    assert!(a.token.starts_with("hrn_sat_"), "{}", a.token);
    assert!(service_account_token_is_well_formed(&a.token));
    assert!(!pat_is_well_formed(&a.token));
    assert_eq!(a.name, "egress-tier");
    assert_eq!(a.scopes, [scope("sandbox:admin")]);
    // Default expiry: one year, the maximum.
    assert_eq!(
        a.expires_at,
        Timestamp::from_jiff(
            f.clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(365 * DAY))
                .unwrap()
        )
    );
    // Debug never shows the token.
    assert!(!format!("{a:?}").contains(&a.token));

    let list = f.identity.service_accounts().list(&sys(&f)).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, a.id);
    assert_eq!(list[0].name, "egress-tier");
    assert_eq!(list[0].scopes, [scope("sandbox:admin")]);
    assert_eq!(list[0].token_expires_at, Some(a.expires_at));
    // The listing never carries a secret, in any form.
    assert!(!format!("{list:?}").contains(&a.token));
    assert!(!format!("{list:?}").contains("hrn_sat_"));

    // The token is stored only as a hash.
    let (rows, plain): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE token_hash = convert_to($1, 'UTF8')) \
         FROM identity.service_account_token",
    )
    .bind(&a.token)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!((rows, plain), (1, 0));
    let created_by: serde_json::Value =
        sqlx::query_scalar("SELECT created_by FROM identity.service_account WHERE id = $1")
            .bind(a.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(created_by["type"], "system");

    f.identity
        .service_accounts()
        .revoke(&sys(&f), a.id)
        .await
        .unwrap();
    assert!(
        f.identity
            .service_accounts()
            .list(&sys(&f))
            .await
            .unwrap()
            .is_empty()
    );
    // Revoking again is a no-op; an unknown id is not found.
    f.identity
        .service_accounts()
        .revoke(&sys(&f), a.id)
        .await
        .unwrap();
    let e = f
        .identity
        .service_accounts()
        .revoke(&sys(&f), Uuid::now_v7())
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn an_admin_with_a_recent_sign_in_may_and_nobody_else() {
    let f = seeded().await;
    let accounts = f.identity.service_accounts();
    let a = accounts
        .create(&admin_cx(&f, MAYA, 0), request("by-admin"))
        .await
        .unwrap();
    let list = accounts.list(&admin_cx(&f, MAYA, 0)).await.unwrap();
    assert_eq!(list.len(), 1);
    accounts.revoke(&admin_cx(&f, MAYA, 0), a.id).await.unwrap();
    let b = create(&f, "kept").await;

    let refused = [
        ("member", member_cx(&f, TOM)),
        (
            "admin PAT",
            cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, None),
        ),
        ("admin without step-up", admin_cx(&f, MAYA, 16 * 60)),
    ];
    for (who, cx) in &refused {
        let e = accounts.create(cx, request("nope")).await.unwrap_err();
        assert_eq!(e.error_code().status(), 403, "{who}: {e}");
        let e = accounts.list(cx).await.unwrap_err();
        assert_eq!(e.error_code().status(), 403, "{who}: {e}");
        let e = accounts.revoke(cx, b.id).await.unwrap_err();
        assert_eq!(e.error_code().status(), 403, "{who}: {e}");
    }
    // Nothing was created or revoked by the refused calls.
    assert_eq!(accounts.list(&sys(&f)).await.unwrap().len(), 1);
    assert!(resolve(&f, &b.token).await.is_ok());
}

#[tokio::test]
async fn creation_validates_name_scopes_expiry_and_uniqueness() {
    let f = seeded().await;
    let accounts = f.identity.service_accounts();
    let invalid = |r: Result<CreatedServiceAccount, IdentityError>, why: &str| {
        let e = r.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{why}: {e}");
    };
    invalid(accounts.create(&sys(&f), request("")).await, "empty name");
    invalid(
        accounts.create(&sys(&f), request("   ")).await,
        "blank name",
    );
    invalid(
        accounts.create(&sys(&f), request(&"n".repeat(101))).await,
        "long name",
    );
    let mut no_scopes = request("a");
    no_scopes.scopes.clear();
    invalid(accounts.create(&sys(&f), no_scopes).await, "no scopes");
    // A service account holds no data class.
    let mut dc = request("a");
    dc.scopes.push(scope("dc:revenue"));
    invalid(accounts.create(&sys(&f), dc).await, "dc scope");
    for days in [0, 366] {
        let mut r = request("a");
        r.expires_in_days = Some(days);
        invalid(accounts.create(&sys(&f), r).await, "expiry");
    }
    let mut r = request("short");
    r.expires_in_days = Some(30);
    let short = accounts.create(&sys(&f), r).await.unwrap();
    assert_eq!(
        short.expires_at,
        Timestamp::from_jiff(
            f.clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(30 * DAY))
                .unwrap()
        )
    );

    // A name is unique among live accounts; a revoked name can be used again.
    let first = create(&f, "egress-tier").await;
    let e = accounts
        .create(&sys(&f), request("egress-tier"))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict, "{e}");
    accounts.revoke(&sys(&f), first.id).await.unwrap();
    let again = create(&f, "egress-tier").await;
    assert_ne!(again.id, first.id);
    assert_ne!(again.token, first.token);
}

#[tokio::test]
async fn a_live_token_resolves_to_a_service_account_principal_with_exactly_its_scopes() {
    let f = seeded().await;
    let mut r = request("egress-tier");
    r.scopes = vec![scope("tasks:read"), scope("notes:read")];
    let a = f
        .identity
        .service_accounts()
        .create(&sys(&f), r)
        .await
        .unwrap();

    let auth = resolve(&f, &a.token).await.unwrap();
    let principal = auth.principal().unwrap();
    assert_eq!(principal.kind, PrincipalKind::ServiceAccount);
    assert_eq!(principal.user_id, SYSTEM_USER_ID);
    assert!(principal.data_classes.is_empty());
    assert!(principal.agent.is_none());
    let scopes: Vec<String> = principal
        .scopes
        .as_ref()
        .unwrap()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(scopes, ["notes:read", "tasks:read"]);
    assert!(matches!(
        auth.actor(),
        Some(Actor::Integration { user_id, ref integration })
            if user_id == SYSTEM_USER_ID && integration == "service_account"
    ));
    assert!(auth.credential_id().is_some());
    assert!(auth.csrf_token().is_none());

    // Through the HTTP adapter: the same principal, the integration actor, a stable fingerprint.
    let authed = Authenticator::authenticate(&f.identity, &sandbox_creds(&a.token))
        .await
        .unwrap();
    assert_eq!(authed.principal.kind, PrincipalKind::ServiceAccount);
    assert!(matches!(
        authed.actor(),
        Actor::Integration { ref integration, .. } if integration == "service_account"
    ));
    let again = Authenticator::authenticate(&f.identity, &sandbox_creds(&a.token))
        .await
        .unwrap();
    assert_eq!(authed.access_fingerprint, again.access_fingerprint);
    assert_eq!(authed.credential_id, again.credential_id);

    // It needs no sandbox id (the egress tier serves every sandbox).
    assert!(resolve(&f, &a.token).await.is_ok());
}

#[tokio::test]
async fn the_token_works_on_the_sandbox_listener_only() {
    let f = seeded().await;
    let a = create(&f, "egress-tier").await;
    for session in [None, Some("x".to_owned())] {
        let mut c = sandbox_creds(&a.token);
        c.listener = Listener::Public;
        c.session = session;
        unauthenticated(&f.identity.resolve(&c).await);
    }
    // A session cookie beside the token on the sandbox listener is refused.
    let mut c = sandbox_creds(&a.token);
    c.session = Some("anything".to_owned());
    unauthenticated(&f.identity.resolve(&c).await);
}

#[tokio::test]
async fn malformed_retagged_revoked_and_expired_tokens_are_unauthenticated() {
    let f = seeded().await;
    let a = create(&f, "egress-tier").await;
    assert!(resolve(&f, &a.token).await.is_ok());

    let mut flipped = a.token.clone().into_bytes();
    let last = flipped.len() - 1;
    flipped[last] = if flipped[last] == b'0' { b'1' } else { b'0' };
    for bad in [
        String::from_utf8(flipped).unwrap(),
        a.token[..a.token.len() - 1].to_owned(),
        format!("{}0", a.token),
        a.token.replacen("hrn_sat_", "hrn_pat_", 1),
        a.token.replacen("hrn_sat_", "hrn_agt_", 1),
        "hrn_sat_".to_owned(),
        "hrn_sat_xxxx".to_owned(),
    ] {
        unauthenticated(&resolve(&f, &bad).await);
    }
    // A well-formed token nobody issued.
    let stranger = generate_service_account_token();
    assert!(service_account_token_is_well_formed(&stranger));
    unauthenticated(&resolve(&f, &stranger).await);

    // A revoked token (the row, not the account).
    let b = create(&f, "second").await;
    assert!(resolve(&f, &b.token).await.is_ok());
    sql(
        &f,
        "UPDATE identity.service_account_token SET revoked_at = now() WHERE id = $1",
        b.token_id,
    )
    .await;
    // The cached resolution lives at most 30 seconds.
    advance(&f, 31);
    unauthenticated(&resolve(&f, &b.token).await);

    // An expired token.
    let mut r = request("short");
    r.expires_in_days = Some(1);
    let c = f
        .identity
        .service_accounts()
        .create(&sys(&f), r)
        .await
        .unwrap();
    assert!(resolve(&f, &c.token).await.is_ok());
    advance(&f, DAY + 1);
    unauthenticated(&resolve(&f, &c.token).await);
    // The first account's token expires with the year.
    assert!(resolve(&f, &a.token).await.is_ok());
    advance(&f, 365 * DAY);
    unauthenticated(&resolve(&f, &a.token).await);
}

#[tokio::test]
async fn revoking_the_account_ends_its_tokens_at_once() {
    let f = seeded().await;
    let a = create(&f, "egress-tier").await;
    // Resolve (and cache) first.
    assert!(resolve(&f, &a.token).await.is_ok());
    f.identity
        .service_accounts()
        .revoke(&sys(&f), a.id)
        .await
        .unwrap();
    unauthenticated(&resolve(&f, &a.token).await);
    let (account, token): (bool, bool) = sqlx::query_as(
        "SELECT (SELECT revoked_at IS NOT NULL FROM identity.service_account WHERE id = $1), \
                (SELECT revoked_at IS NOT NULL FROM identity.service_account_token WHERE account_id = $1)",
    )
    .bind(a.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(account && token);

    // The same holds when only the account row is revoked (defence in depth).
    let b = create(&f, "second").await;
    sql(
        &f,
        "UPDATE identity.service_account SET revoked_at = now() WHERE id = $1",
        b.id,
    )
    .await;
    advance(&f, 31);
    unauthenticated(&resolve(&f, &b.token).await);
}

#[tokio::test]
async fn create_and_revoke_record_events_without_secrets() {
    let f = seeded().await;
    let a = create(&f, "egress-tier").await;
    f.identity
        .service_accounts()
        .revoke(&sys(&f), a.id)
        .await
        .unwrap();
    let events = f.sink.take();
    assert!(
        matches!(
            events.as_slice(),
            [
                IdentityEvent::ServiceAccountCreated { account_id, token_id, scopes, .. },
                IdentityEvent::ServiceAccountRevoked { account_id: revoked, .. },
            ] if *account_id == a.id && *token_id == a.token_id
                && *revoked == a.id && scopes == &[scope("sandbox:admin")]
        ),
        "{events:?}"
    );
    assert!(!format!("{events:?}").contains(&a.token));
    // A refused call records nothing.
    let e = f
        .identity
        .service_accounts()
        .create(&member_cx(&f, TOM), request("x"))
        .await;
    assert!(e.is_err());
    assert!(f.sink.take().is_empty());
}

#[tokio::test]
async fn a_sandbox_scope_must_be_the_accounts_only_scope() {
    let f = seeded().await;
    let accounts = f.identity.service_accounts();
    for other in ["tasks:read", "sandbox:read"] {
        let mut r = request("mixed");
        r.scopes = vec![scope("sandbox:admin"), scope(other)];
        let e = accounts.create(&sys(&f), r).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{other}: {e}");
        assert!(e.to_string().contains("sandbox"), "{e}");
    }
    // Alone it is fine, and so is any non-sandbox combination.
    accounts.create(&sys(&f), request("alone")).await.unwrap();
    let mut r = request("plain");
    r.scopes = vec![scope("tasks:read"), scope("notes:read")];
    accounts.create(&sys(&f), r).await.unwrap();
}

#[tokio::test]
async fn the_name_of_a_live_token_is_found_for_the_system_only() {
    let f = seeded().await;
    let created = create(&f, "control-plane").await;
    let other = create(&f, "egress-tier").await;
    let accounts = f.identity.service_accounts();
    let token_id = f
        .identity
        .resolve(&sandbox_creds(&created.token))
        .await
        .unwrap()
        .credential_id()
        .unwrap();
    // What a request carries as its credential id is the token's id.
    assert_eq!(token_id, created.token_id);
    let cp = created.token_id;
    let eg = other.token_id;
    assert_eq!(
        accounts
            .name_of_token(&sys(&f), cp)
            .await
            .unwrap()
            .as_deref(),
        Some("control-plane")
    );
    assert_eq!(
        accounts
            .name_of_token(&sys(&f), eg)
            .await
            .unwrap()
            .as_deref(),
        Some("egress-tier")
    );
    assert_eq!(
        accounts
            .name_of_token(&sys(&f), Uuid::now_v7())
            .await
            .unwrap(),
        None
    );
    // Not the system: refused.
    let e = accounts
        .name_of_token(&admin_cx(&f, MAYA, 0), cp)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    // A revoked account or an expired token has no name.
    accounts.revoke(&sys(&f), created.id).await.unwrap();
    assert_eq!(accounts.name_of_token(&sys(&f), cp).await.unwrap(), None);
    advance(&f, 366 * DAY);
    assert_eq!(accounts.name_of_token(&sys(&f), eg).await.unwrap(), None);
}

#[tokio::test]
async fn issue_replacing_issues_a_new_token_and_revokes_the_earlier_ones() {
    let f = seeded().await;
    let first = create(&f, "local-runner").await;
    let other = create(&f, "egress-tier").await;
    let accounts = f.identity.service_accounts();
    resolve(&f, &first.token).await.unwrap();

    let second = accounts.issue_replacing(&sys(&f), first.id).await.unwrap();
    assert_eq!(second.id, first.id);
    assert_eq!(second.name, "local-runner");
    assert_ne!(second.token_id, first.token_id);
    assert!(service_account_token_is_well_formed(&second.token));
    assert!(!format!("{second:?}").contains(&second.token));
    // The earlier token stops working, the new one works, and the name follows the new token.
    unauthenticated(&resolve(&f, &first.token).await);
    resolve(&f, &second.token).await.unwrap();
    assert_eq!(
        accounts
            .name_of_token(&sys(&f), first.token_id)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        accounts
            .name_of_token(&sys(&f), second.token_id)
            .await
            .unwrap()
            .as_deref(),
        Some("local-runner")
    );
    // A third issue replaces the second.
    let third = accounts.issue_replacing(&sys(&f), first.id).await.unwrap();
    unauthenticated(&resolve(&f, &second.token).await);
    resolve(&f, &third.token).await.unwrap();
    // Another account's token is untouched.
    resolve(&f, &other.token).await.unwrap();
    // Exactly one live token is left for the account.
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.service_account_token WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(first.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 1);
}

#[tokio::test]
async fn issue_replacing_refuses_unknown_revoked_and_non_system_callers() {
    let f = seeded().await;
    let account = create(&f, "local-runner").await;
    let accounts = f.identity.service_accounts();
    // Unknown id.
    let e = accounts
        .issue_replacing(&sys(&f), Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    // Not the system, even an admin with a recent sign-in.
    let e = accounts
        .issue_replacing(&admin_cx(&f, MAYA, 0), account.id)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    resolve(&f, &account.token).await.unwrap();
    // A revoked account gets no token.
    accounts.revoke(&sys(&f), account.id).await.unwrap();
    let e = accounts
        .issue_replacing(&sys(&f), account.id)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
}

#[tokio::test]
async fn the_account_of_a_live_token_carries_its_id_and_name() {
    let f = seeded().await;
    let created = create(&f, "local-runner").await;
    let accounts = f.identity.service_accounts();
    let found = accounts
        .account_of_token(&sys(&f), created.token_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, (created.id, "local-runner".to_owned()));
    assert_eq!(
        accounts
            .account_of_token(&sys(&f), Uuid::now_v7())
            .await
            .unwrap(),
        None
    );
    let e = accounts
        .account_of_token(&admin_cx(&f, MAYA, 0), created.token_id)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn revoke_tokens_ends_every_token_and_keeps_the_account_for_the_next_issue() {
    let f = seeded().await;
    let account = create(&f, "local-runner").await;
    let other = create(&f, "egress-tier").await;
    let accounts = f.identity.service_accounts();
    resolve(&f, &account.token).await.unwrap();
    accounts.revoke_tokens(&sys(&f), account.id).await.unwrap();
    unauthenticated(&resolve(&f, &account.token).await);
    // Another account is untouched, and the revoked one can be issued a token again.
    resolve(&f, &other.token).await.unwrap();
    let again = accounts
        .issue_replacing(&sys(&f), account.id)
        .await
        .unwrap();
    resolve(&f, &again.token).await.unwrap();
    // Revoking when nothing is live is a no-op.
    accounts.revoke_tokens(&sys(&f), account.id).await.unwrap();
    accounts.revoke_tokens(&sys(&f), account.id).await.unwrap();
    unauthenticated(&resolve(&f, &again.token).await);
}

#[tokio::test]
async fn revoke_tokens_refuses_unknown_accounts_and_non_system_callers() {
    let f = seeded().await;
    let account = create(&f, "local-runner").await;
    let accounts = f.identity.service_accounts();
    let e = accounts
        .revoke_tokens(&sys(&f), Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    let e = accounts
        .revoke_tokens(&admin_cx(&f, MAYA, 0), account.id)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    resolve(&f, &account.token).await.unwrap();
}

#[tokio::test]
async fn a_service_account_refuses_any_directory_scope() {
    let f = seeded().await;
    let accounts = f.identity.service_accounts();
    for s in ["directory:read", "directory:write", "directory:admin"] {
        let mut r = request("dir");
        r.scopes = vec![scope("tasks:read"), scope(s)];
        let e = accounts.create(&sys(&f), r).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed, "{s}: {e}");
        assert!(e.to_string().contains("directory"), "{e}");
    }
}
