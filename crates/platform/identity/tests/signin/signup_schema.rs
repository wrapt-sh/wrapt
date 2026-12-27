//! The sign-up policy and request tables (OS6d, ADR-0120 sections 4 and 5). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool, query_scalar};
use wrapt_testkit::TestDb;

const U1: &str = "00000000-0000-7000-8000-0000000000a1";
const R1: &str = "00000000-0000-7000-8000-0000000000d1";
const R2: &str = "00000000-0000-7000-8000-0000000000d2";
const R3: &str = "00000000-0000-7000-8000-0000000000d3";

async fn sqlstate(pool: &PgPool, sql: &str) -> Option<String> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .err()
        .map(|e| {
            e.as_database_error()
                .expect("a database error")
                .code()
                .expect("a sqlstate")
                .to_string()
        })
}

async fn ok(pool: &PgPool, sql: &str) {
    if let Some(code) = sqlstate(pool, sql).await {
        panic!("expected success, got {code}: {sql}");
    }
}

async fn refused(pool: &PgPool, sql: &str, code: &str) {
    assert_eq!(sqlstate(pool, sql).await.as_deref(), Some(code), "{sql}");
}

fn policy(extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "INSERT INTO identity.signup_policy (updated_at{extra_cols}) VALUES (now(){extra_vals})"
    )
}

/// An unconfirmed mail request for `hash` (a 32-byte value written as a hex digit).
fn unconfirmed(id: &str, digit: char) -> String {
    format!(
        "INSERT INTO identity.signup_request \
         (id, email_hash, email, source, token_hash, status, requested_at, expires_at) \
         VALUES ('{id}', decode(repeat('{digit}{digit}', 32), 'hex'), 'maya{digit}@mail.example', 'mail', \
                 decode(repeat('{digit}{digit}', 32), 'hex'), 'unconfirmed', now(), now() + interval '1 day')"
    )
}

fn pending(id: &str, digit: char, status: &str) -> String {
    format!(
        "INSERT INTO identity.signup_request \
         (id, email_hash, email, source, status, requested_at, expires_at) \
         VALUES ('{id}', decode(repeat('{digit}{digit}', 32), 'hex'), 'tom{digit}@mail.example', 'oidc', \
                 '{status}', now(), now() + interval '30 days')"
    )
}

#[tokio::test]
async fn the_migration_adds_both_tables_and_inserts_no_policy_row() {
    let test = TestDb::new().await.unwrap();
    let tables: Vec<String> = query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'identity' AND table_name LIKE 'signup_%' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(tables, ["signup_policy", "signup_request"]);
    let rows: i64 = query_scalar("SELECT count(*) FROM identity.signup_policy")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0, "a missing row means invite");
}

#[tokio::test]
async fn the_policy_is_a_singleton_with_checked_values_and_defaults() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &policy("", "")).await;
    let (mode, role, rev, domains): (String, String, i64, Vec<String>) =
        sqlx::query_as("SELECT mode, domain_role, revision, domains FROM identity.signup_policy")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        (mode.as_str(), role.as_str(), rev, domains.len()),
        ("invite", "member", 1, 0)
    );
    refused(pool, &policy("", ""), "23505").await;
    for bad in [
        "UPDATE identity.signup_policy SET mode = 'open'",
        "UPDATE identity.signup_policy SET domain_role = 'admin'",
        "UPDATE identity.signup_policy SET revision = 0",
        "UPDATE identity.signup_policy SET domains = (SELECT array_agg('a' || g || '.example') FROM generate_series(1, 51) g)",
    ] {
        refused(pool, bad, "23514").await;
    }
    ok(
        pool,
        "UPDATE identity.signup_policy SET mode = 'approval', domain_role = 'guest'",
    )
    .await;
}

#[tokio::test]
async fn a_request_has_a_source_a_status_and_a_32_byte_hash() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &unconfirmed(R1, 'a')).await;
    refused(
        pool,
        &unconfirmed(R2, 'b').replace("'mail'", "'sms'"),
        "23514",
    )
    .await;
    refused(
        pool,
        &unconfirmed(R2, 'b').replace("'unconfirmed'", "'waiting'"),
        "23514",
    )
    .await;
    refused(
        pool,
        &unconfirmed(R2, 'b').replace("repeat('bb', 32)", "repeat('bb', 31)"),
        "23514",
    )
    .await;
}

#[tokio::test]
async fn one_live_request_per_address_but_a_decided_one_does_not_block() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &pending(R1, 'c', "pending")).await;
    refused(pool, &unconfirmed(R2, 'c'), "23505").await;
    refused(pool, &pending(R2, 'c', "pending"), "23505").await;
    ok(pool, &pending(R2, 'c', "denied")).await;
    ok(pool, &pending(R3, 'c', "denied")).await;
}

#[tokio::test]
async fn the_row_shape_follows_the_status() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    // An unconfirmed row is a mail row with a token; a pending one has none.
    refused(
        pool,
        &unconfirmed(R1, 'd').replace("'mail'", "'oidc'"),
        "23514",
    )
    .await;
    ok(pool, &pending(R1, 'd', "pending")).await;
    refused(
        pool,
        "UPDATE identity.signup_request SET token_hash = decode(repeat('ee', 32), 'hex')",
        "23514",
    )
    .await;
    // Approval keeps only the user and the decision: the address, its hash and the token go.
    ok(
        pool,
        &format!(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ('{U1}', 'new@mail.example', '@new', 'New Person', 'member', 'active', now(), now())"
        ),
    )
    .await;
    refused(
        pool,
        "UPDATE identity.signup_request SET status = 'approved', decided_at = now()",
        "23514",
    )
    .await;
    refused(
        pool,
        &format!(
            "UPDATE identity.signup_request SET status = 'approved', role = 'member', decided_at = now(), user_id = '{U1}'"
        ),
        "23514",
    )
    .await;
    ok(
        pool,
        &format!(
            "UPDATE identity.signup_request SET status = 'approved', role = 'member', decided_at = now(), \
             user_id = '{U1}', email = NULL, email_hash = NULL"
        ),
    )
    .await;
    // An approved row cannot be given an address back.
    refused(
        pool,
        "UPDATE identity.signup_request SET email = 'x@mail.example'",
        "23514",
    )
    .await;
}
