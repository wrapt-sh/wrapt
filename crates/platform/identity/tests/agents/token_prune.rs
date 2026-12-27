//! Pruning of old tokens (AG3 plan D7): the sweep deletes agent tokens and service-account tokens
//! that expired more than 24 hours ago and keeps every other row. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{Fixture, MAYA, TOM, admin_cx, advance, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, ResourceLimit};
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock, Ctx, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{Binding, CreateServiceAccount, NewAgentGrant, SCHEMA};
use wrapt_testkit::system_ctx;

const HOUR: i64 = 3_600;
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

fn at(f: &Fixture, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

async fn grant(f: &Fixture, sandbox: &str) -> wrapt_core::id::GrantId {
    let user: UserId = TOM;
    let cx = member_cx(f, user);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let g = f
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &cx,
            NewAgentGrant {
                tools: None,
                on_behalf_of: user,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: Vec::<DataClass>::new(),
                resource_limit: None::<ResourceLimit>,
                toolsets: vec!["core".to_owned()],
                policies: json!({"*": {"mode": "deny"}}),
                binding: Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at: at(f, 7 * DAY),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    g.id
}

async fn agent_tokens(f: &Fixture) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM identity.agent_token ORDER BY created_at, id")
        .fetch_all(f.test.admin())
        .await
        .unwrap()
}

async fn sa_tokens(f: &Fixture) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM identity.service_account_token ORDER BY created_at, id")
        .fetch_all(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn prune_deletes_agent_tokens_expired_over_a_day_ago_and_keeps_the_rest() {
    let f = seeded().await;
    let id = grant(&f, "sb-fictional-1").await;
    let grants = f.identity.agent_grants();
    // Each token lives 30 minutes.
    let old = grants.mint_token(&sys(&f), id).await.unwrap();
    advance(&f, 20 * HOUR);
    let recent = grants.mint_token(&sys(&f), id).await.unwrap();
    advance(&f, 6 * HOUR + 40 * 60);
    // Now: `old` expired 26h10m ago, `recent` expired 6h10m ago.
    let live = grants.mint_token(&sys(&f), id).await.unwrap();
    // A revoked token that has not expired yet stays too.
    let revoked = grants.mint_token(&sys(&f), id).await.unwrap();
    sqlx::query("UPDATE identity.agent_token SET revoked_at = now() WHERE id = $1")
        .bind(revoked.token_id)
        .execute(f.test.admin())
        .await
        .unwrap();

    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!((report.agent_tokens, report.service_account_tokens), (1, 0));
    let left = agent_tokens(&f).await;
    assert!(!left.contains(&old.token_id));
    for kept in [recent.token_id, live.token_id, revoked.token_id] {
        assert!(left.contains(&kept), "{kept} was pruned");
    }

    // Idempotent; and once a day has passed since `recent` expired it goes too.
    let again = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(again.agent_tokens, 0);
    advance(&f, 18 * HOUR);
    let later = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(later.agent_tokens, 1);
    let left = agent_tokens(&f).await;
    assert!(!left.contains(&recent.token_id));
    assert!(left.contains(&live.token_id) && left.contains(&revoked.token_id));
}

#[tokio::test]
async fn prune_covers_service_account_tokens_too_and_never_the_account() {
    let f = seeded().await;
    let accounts = f.identity.service_accounts();
    let mut short = CreateServiceAccount {
        name: "short".to_owned(),
        scopes: vec!["sandbox:admin".parse().unwrap()],
        expires_in_days: Some(1),
    };
    let a = accounts.create(&sys(&f), short.clone()).await.unwrap();
    short.name = "long".to_owned();
    short.expires_in_days = Some(365);
    let b = accounts.create(&sys(&f), short).await.unwrap();

    advance(&f, DAY + 23 * HOUR);
    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.service_account_tokens, 0, "expired 23h ago stays");
    advance(&f, 2 * HOUR);
    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.service_account_tokens, 1);
    assert_eq!(sa_tokens(&f).await, [b.token_id]);
    assert!(!sa_tokens(&f).await.contains(&a.token_id));
    // The account row stays (it is listed and can be revoked).
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.service_account")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn only_the_system_prunes() {
    let f = seeded().await;
    for cx in [member_cx(&f, TOM), admin_cx(&f, MAYA, 0)] {
        let e = f.identity.prune_tokens(&cx).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::Forbidden, "{e}");
    }
}

#[tokio::test]
async fn prune_deletes_old_desktop_logins_without_another_login() {
    let f = seeded().await;
    let session = support::sign_in(&f, TOM).await;
    let insert = |hash: &'static str, age_secs: i64| {
        let f = &f;
        let id = session.info.id;
        async move {
            sqlx::query(
                "INSERT INTO identity.desktop_login
                     (code_hash, user_id, session_id, code_challenge, binding_hash, redirect_uri,
                      purpose, return_path, sign_in_method, created_at, expires_at)
                 VALUES (decode($1, 'hex'), $2, $3, 'c', 'b', 'workplace://auth', 'sign_in', '/',
                         'dev', $4, $4 + interval '60 seconds')",
            )
            .bind(hash)
            .bind(TOM.as_uuid())
            .bind(id)
            .bind(at(f, -age_secs))
            .execute(f.test.admin())
            .await
            .unwrap();
        }
    };
    insert("01", 2 * DAY).await;
    insert("02", DAY + 60).await;
    insert("03", DAY - 60).await;
    insert("04", 30).await;

    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.desktop_logins, 2, "{report:?}");
    let left: Vec<String> = sqlx::query_scalar(
        "SELECT encode(code_hash, 'hex') FROM identity.desktop_login ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(left, ["03", "04"]);
    // Idempotent; and the row that was a minute short of a day goes once the day has passed.
    assert_eq!(
        f.identity
            .prune_tokens(&sys(&f))
            .await
            .unwrap()
            .desktop_logins,
        0
    );
    advance(&f, 120);
    assert_eq!(
        f.identity
            .prune_tokens(&sys(&f))
            .await
            .unwrap()
            .desktop_logins,
        1
    );
}

#[tokio::test]
async fn prune_deletes_expired_passkey_challenges_and_keeps_live_ones() {
    let f = seeded().await;
    let ins = |id: Uuid, expires: Timestamp| {
        let admin = f.test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO identity.passkey_challenge (id, purpose, user_id, state, created_at, expires_at) \
                 VALUES ($1, 'register', $2, '{}'::jsonb, $3, $4)",
            )
            .bind(id)
            .bind(TOM.as_uuid())
            .bind(Timestamp::from_jiff(expires.as_jiff().checked_sub(jiff::SignedDuration::from_secs(300)).unwrap()))
            .bind(expires)
            .execute(&admin)
            .await
            .unwrap();
        }
    };
    let (dead, live) = (Uuid::now_v7(), Uuid::now_v7());
    ins(dead, at(&f, 60)).await;
    ins(live, at(&f, 10 * 60)).await;
    // The challenge expires at +60s; five minutes later it is dead, the other still lives.
    advance(&f, 5 * 60);
    let report = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(report.passkey_challenges, 1);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM identity.passkey_challenge")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![live]);
    // Idempotent.
    let again = f.identity.prune_tokens(&sys(&f)).await.unwrap();
    assert_eq!(again.passkey_challenges, 0);
}
