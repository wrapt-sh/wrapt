//! Retention of dead sessions, sign-in codes, personal access tokens and agent grants (retention
//! plan D2; keys `identity_session_days`, `identity_cli_login_days`, `identity_pat_days`,
//! `identity_agent_grant_days`). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query;
use support::{Fixture, TOM, fixture, seeds};
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::Clock;
use wrapt_core::time::Timestamp;
use wrapt_testkit::system_ctx;

const DAY: i64 = 86_400;

fn config() -> RetentionConfig {
    RetentionConfig::approved()
}

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

/// The clock plus `days` (negative: in the past).
fn at(f: &Fixture, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(days * DAY))
            .unwrap(),
    )
}

fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// A session that expires `expires` days from now (negative: ago) and was revoked `revoked` days
/// from now, or never.
async fn session(f: &Fixture, n: u128, expires: i64, revoked: Option<i64>) -> Uuid {
    let id = uuid(n);
    query(
        "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, \
           idle_expires_at, expires_at, csrf_secret, ip, user_agent, sign_in_method, revoked_at) \
         VALUES ($1, sha256($1::text::bytea), $2, $3, $3, $4, $4, 'x', '203.0.113.7', 'agent', \
           'google', $5)",
    )
    .bind(id)
    .bind(TOM.as_uuid())
    .bind(at(f, -400))
    .bind(at(f, expires))
    .bind(revoked.map(|d| at(f, d)))
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn cli_login(f: &Fixture, n: u128, session: Uuid, expires: i64) {
    query(
        "INSERT INTO identity.cli_login (code_hash, user_id, session_id, code_challenge, \
           redirect_uri, created_at, expires_at) \
         VALUES (sha256($1::text::bytea), $2, $3, 'c', 'http://127.0.0.1:1/cb', $4, $5)",
    )
    .bind(uuid(n))
    .bind(TOM.as_uuid())
    .bind(session)
    .bind(at(f, -400))
    .bind(at(f, expires))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn desktop_login(f: &Fixture, n: u128, session: Uuid, created: i64) {
    query(
        "INSERT INTO identity.desktop_login (code_hash, user_id, session_id, code_challenge, \
           binding_hash, redirect_uri, purpose, return_path, sign_in_method, created_at, expires_at) \
         VALUES (sha256($1::text::bytea), $2, $3, 'c', 'b', 'http://127.0.0.1:1/cb', 'sign_in', \
           '/', 'google', $4, $4)",
    )
    .bind(uuid(n))
    .bind(TOM.as_uuid())
    .bind(session)
    .bind(at(f, created))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn pat(f: &Fixture, n: u128, expires: i64, revoked: Option<i64>) -> Uuid {
    let id = uuid(n);
    query(
        "INSERT INTO identity.pat (id, user_id, name, token_hash, scopes, created_at, expires_at, \
           revoked_at) VALUES ($1, $2, 'ci', sha256($1::text::bytea), '{}', $3, $4, $5)",
    )
    .bind(id)
    .bind(TOM.as_uuid())
    .bind(at(f, -900))
    .bind(at(f, expires))
    .bind(revoked.map(|d| at(f, d)))
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn grant(f: &Fixture, n: u128, expires: i64, revoked: Option<i64>) -> Uuid {
    let id = uuid(n);
    query(
        "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, epoch, \
           created_at, expires_at, revoked_at, created_by) \
         VALUES ($1, $2, 'TH-1', '{}', 'probe', 1, $3, $4, $5, '{}')",
    )
    .bind(id)
    .bind(TOM.as_uuid())
    .bind(at(f, -400))
    .bind(at(f, expires))
    .bind(revoked.map(|d| at(f, d)))
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn agent_token(f: &Fixture, n: u128, grant: Uuid) {
    query(
        "INSERT INTO identity.agent_token (id, grant_id, token_hash, created_at, expires_at) \
         VALUES ($1, $2, sha256($1::text::bytea), $3, $3)",
    )
    .bind(uuid(n))
    .bind(grant)
    .bind(at(f, -300))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn ids(f: &Fixture, table: &str) -> Vec<Uuid> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM identity.{table} ORDER BY id"
    )))
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn run(f: &Fixture, cfg: &RetentionConfig) -> wrapt_identity::retention::LogsReport {
    let cx = system_ctx(f.clock.clone());
    f.identity.purge_logs(&cx, cfg).await.unwrap()
}

fn all(n: &[u128]) -> Vec<Uuid> {
    n.iter().map(|n| uuid(*n)).collect()
}

#[tokio::test]
async fn sessions_go_30_days_after_they_ended_and_active_ones_stay() {
    let f = seeded().await;
    // Expired 31 days ago, never revoked: goes.
    session(&f, 1, -31, None).await;
    // Expired 31 days ago and revoked 40 days ago: ended 31 days ago, goes.
    session(&f, 2, -31, Some(-40)).await;
    // Revoked 31 days ago though it would not expire for another 20 days: it ended with the
    // revocation, so it goes.
    session(&f, 3, 20, Some(-31)).await;
    // Revoked 10 days ago, still unexpired: ended 10 days ago, stays.
    session(&f, 4, 20, Some(-10)).await;
    // Expired 29 days ago: stays.
    session(&f, 5, -29, None).await;
    // Active: stays.
    session(&f, 6, 5, None).await;
    let report = run(&f, &config()).await;
    assert_eq!(report.sessions.deleted, 3, "{report:?}");
    assert_eq!(ids(&f, "session").await, all(&[4, 5, 6]));
}

#[tokio::test]
async fn cli_logins_go_30_days_after_expiry_before_their_session() {
    let f = seeded().await;
    // Session expired 60 days ago; its code expired 31 days ago: both go, the code first.
    let s1 = session(&f, 1, -60, None).await;
    cli_login(&f, 11, s1, -31).await;
    // Session expired 60 days ago; its code expired 10 days ago: the code stays, so the session
    // stays too (the foreign key; no cascade).
    let s2 = session(&f, 2, -60, None).await;
    cli_login(&f, 12, s2, -10).await;
    // A desktop sign-in row created 5 days ago keeps its session as well.
    let s3 = session(&f, 3, -60, None).await;
    desktop_login(&f, 13, s3, -5).await;
    let report = run(&f, &config()).await;
    assert_eq!(report.cli_logins.deleted, 1, "{report:?}");
    assert_eq!(report.sessions.deleted, 1, "{report:?}");
    assert_eq!(ids(&f, "session").await, all(&[2, 3]));
    let logins: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.cli_login")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(logins, 1);
}

#[tokio::test]
async fn personal_access_tokens_go_180_days_after_they_ended_and_live_ones_stay() {
    let f = seeded().await;
    pat(&f, 1, -181, None).await; // expired, goes
    pat(&f, 2, -181, Some(-200)).await; // goes
    pat(&f, 3, -100, None).await; // stays
    pat(&f, 4, 365, Some(-181)).await; // revoked 181 days ago, not yet expired: goes
    pat(&f, 5, 365, Some(-10)).await; // revoked 10 days ago, not yet expired: stays
    pat(&f, 6, 36_000, None).await; // practically never expires, active: stays
    let report = run(&f, &config()).await;
    assert_eq!(report.pats.deleted, 3, "{report:?}");
    assert_eq!(ids(&f, "pat").await, all(&[3, 5, 6]));
}

#[tokio::test]
async fn agent_grants_go_90_days_after_they_ended_with_their_tokens_first() {
    let f = seeded().await;
    // Ended 91 days ago, with a token: both go.
    let g1 = grant(&f, 1, -91, None).await;
    agent_token(&f, 101, g1).await;
    // Revoked 91 days ago though it expires in the future: ended then, goes with its token.
    let g2 = grant(&f, 2, 30, Some(-91)).await;
    agent_token(&f, 102, g2).await;
    // Ended 10 days ago: stays.
    grant(&f, 3, -10, None).await;
    // Revoked 10 days ago, unexpired: stays.
    grant(&f, 5, 30, Some(-10)).await;
    // Active: stays.
    grant(&f, 4, 30, None).await;
    let report = run(&f, &config()).await;
    assert_eq!(report.agent_grants.deleted, 2, "{report:?}");
    assert_eq!(report.agent_tokens.deleted, 2, "{report:?}");
    assert_eq!(ids(&f, "agent_grant").await, all(&[3, 4, 5]));
    assert!(ids(&f, "agent_token").await.is_empty());
}

#[tokio::test]
async fn a_horizon_of_zero_keeps_the_table() {
    let f = seeded().await;
    let s = session(&f, 1, -400, None).await;
    cli_login(&f, 11, s, -400).await;
    pat(&f, 2, -400, None).await;
    let g = grant(&f, 3, -390, None).await;
    agent_token(&f, 103, g).await;
    let cfg = RetentionConfig {
        identity_session_days: 0,
        identity_cli_login_days: 0,
        identity_pat_days: 0,
        identity_agent_grant_days: 0,
        ..config()
    };
    let report = run(&f, &cfg).await;
    assert!(report.sessions.kept && report.pats.kept && report.agent_grants.kept);
    assert_eq!(ids(&f, "session").await, all(&[1]));
    assert_eq!(ids(&f, "pat").await, all(&[2]));
    assert_eq!(ids(&f, "agent_grant").await, all(&[3]));
    assert_eq!(ids(&f, "agent_token").await, all(&[103]));
}

#[tokio::test]
async fn erased_users_rows_follow_the_same_horizon() {
    // Erasure pseudonymizes a user's session and PAT rows in place (ip and user agent nulled,
    // names replaced) and deletes the CLI codes; it never extends their life. A pseudonymized row
    // goes by the same date as any other.
    let f = seeded().await;
    session(&f, 1, -31, Some(-40)).await;
    query("UPDATE identity.session SET ip = NULL, user_agent = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    pat(&f, 2, -181, None).await;
    query("UPDATE identity.pat SET name = 'erased', last_used_ip = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&f, &config()).await;
    assert!(ids(&f, "session").await.is_empty());
    assert!(ids(&f, "pat").await.is_empty());
}
