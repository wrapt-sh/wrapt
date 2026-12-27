//! The sign-in provider registry's tables and checks (OS6b, ADR-0120 section 3). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool, query_scalar};
use wrapt_testkit::TestDb;

const U1: &str = "00000000-0000-7000-8000-0000000000a1";
const P1: &str = "00000000-0000-7000-8000-0000000000c1";
const P2: &str = "00000000-0000-7000-8000-0000000000c2";
const P3: &str = "00000000-0000-7000-8000-0000000000c3";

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

fn provider(id: &str, slug: &str, kind: &str, extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, created_at, updated_at{extra_cols}) \
         VALUES ('{id}', '{slug}', '{kind}', 'Fictional', now(), now(){extra_vals})"
    )
}

fn oidc(id: &str, slug: &str) -> String {
    provider(
        id,
        slug,
        "oidc",
        ", issuer_url, client_id",
        ", 'https://idp.example', 'client-1'",
    )
}

#[tokio::test]
async fn a_password_row_has_no_issuer_client_or_preset() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &provider(P1, "password", "password", "", "")).await;
    refused(
        pool,
        &provider(
            P2,
            "pw2",
            "password",
            ", issuer_url",
            ", 'https://idp.example'",
        ),
        "23514",
    )
    .await;
}

#[tokio::test]
async fn a_database_oidc_row_needs_issuer_and_client_and_a_config_row_has_neither() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    refused(pool, &provider(P1, "acme", "oidc", "", ""), "23514").await;
    refused(
        pool,
        &provider(
            P1,
            "acme",
            "oidc",
            ", issuer_url",
            ", 'https://idp.example'",
        ),
        "23514",
    )
    .await;
    ok(pool, &oidc(P1, "acme")).await;
    // A configuration-sourced row takes both from the configuration.
    ok(
        pool,
        &provider(
            P2,
            "google",
            "oidc",
            ", preset, credential_source",
            ", 'google', 'config'",
        ),
    )
    .await;
    refused(
        pool,
        &provider(
            P3,
            "other",
            "oidc",
            ", issuer_url, client_id, credential_source",
            ", 'https://idp.example', 'c', 'config'",
        ),
        "23514",
    )
    .await;
}

#[tokio::test]
async fn slugs_have_a_shape_and_are_unique() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for bad in ["", "-a", "a-", "A", "a_b", "a b", &"x".repeat(41)] {
        refused(pool, &oidc(P1, bad), "23514").await;
    }
    ok(pool, &oidc(P1, "a")).await;
    ok(pool, &oidc(P2, "okta-1")).await;
    refused(pool, &oidc(P3, "okta-1"), "23505").await;
}

#[tokio::test]
async fn reserved_slugs_belong_to_their_presets_and_each_is_unique() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    // `google` only for the Google preset, `password` only for the password kind.
    refused(pool, &oidc(P1, "google"), "23514").await;
    refused(pool, &oidc(P1, "password"), "23514").await;
    refused(
        pool,
        &provider(
            P1,
            "mine",
            "oidc",
            ", preset, issuer_url, client_id",
            ", 'google', 'https://idp.example', 'c'",
        ),
        "23514",
    )
    .await;
    refused(pool, &provider(P1, "pw", "password", "", ""), "23514").await;
    ok(pool, &provider(P1, "password", "password", "", "")).await;
    ok(
        pool,
        &provider(
            P2,
            "google",
            "oidc",
            ", preset, issuer_url, client_id",
            ", 'google', 'https://accounts.example', 'c'",
        ),
    )
    .await;
    // A second row of either is impossible: the slug and the partial indexes agree.
    refused(pool, &provider(P3, "password", "password", "", ""), "23505").await;
}

#[tokio::test]
async fn defaults_and_the_secret_table() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &oidc(P1, "acme")).await;
    let row: (Option<bool>, bool, i64, String, Vec<String>) = sqlx::query_as(
        "SELECT enabled, trusted_for_email, revision, credential_source, scopes \
         FROM identity.auth_provider",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            None,
            false,
            1,
            "database".to_owned(),
            vec![
                "openid".to_owned(),
                "email".to_owned(),
                "profile".to_owned()
            ]
        )
    );
    refused(
        pool,
        &format!(
            "INSERT INTO identity.auth_provider_secret (provider_id, ciphertext, nonce, key_id, updated_at) \
             VALUES ('{P1}', '\\x00', '\\x00', 'k', now())"
        ),
        "23514",
    )
    .await;
    ok(
        pool,
        &format!(
            "INSERT INTO identity.auth_provider_secret (provider_id, ciphertext, nonce, key_id, updated_at) \
             VALUES ('{P1}', '\\x00', '\\x000000000000000000000000', 'k', now())"
        ),
    )
    .await;
    // The secret goes with its provider.
    ok(
        pool,
        &format!("DELETE FROM identity.auth_provider WHERE id = '{P1}'"),
    )
    .await;
    let n: i64 = query_scalar("SELECT count(*) FROM identity.auth_provider_secret")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn user_identity_keys_and_cascades() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(
        pool,
        &format!(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ('{U1}', 'maya@wrapt.example', '@maya', 'Fictional', 'member', 'active', now(), now())"
        ),
    )
    .await;
    ok(pool, &oidc(P1, "acme")).await;
    ok(pool, &oidc(P2, "other")).await;
    let link = |p: &str, sub: &str| {
        format!(
            "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at) \
             VALUES ('{p}', '{sub}', '{U1}', now())"
        )
    };
    ok(pool, &link(P1, "sub-1")).await;
    // One subject links one person per provider; a person has one subject per provider.
    refused(pool, &link(P1, "sub-1"), "23505").await;
    refused(pool, &link(P1, "sub-2"), "23505").await;
    // The same subject at another provider is another identity.
    ok(pool, &link(P2, "sub-1")).await;
    refused(
        pool,
        &format!(
            "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at) \
             VALUES ('{P1}', '', '{U1}', now())"
        ),
        "23514",
    )
    .await;
    refused(
        pool,
        &format!(
            "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at) \
             VALUES ('{P3}', 'x', '{U1}', now())"
        ),
        "23503",
    )
    .await;
    ok(
        pool,
        &format!("DELETE FROM identity.\"user\" WHERE id = '{U1}'"),
    )
    .await;
    let n: i64 = query_scalar("SELECT count(*) FROM identity.user_identity")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn the_sign_in_method_checks_accept_oidc_and_the_provider_columns_exist() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for table in ["session", "desktop_login"] {
        let def: String = query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid = ($1)::regclass \
             AND conname = $2",
        )
        .bind(format!("identity.{table}"))
        .bind(format!("{table}_sign_in_method_check"))
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(
            def.contains("'oidc'") && def.contains("'password'"),
            "{def}"
        );
        let validated: bool = query_scalar(
            "SELECT convalidated FROM pg_constraint WHERE conrelid = ($1)::regclass AND conname = $2",
        )
        .bind(format!("identity.{table}"))
        .bind(format!("{table}_sign_in_method_check"))
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(validated, "{table}: validated by the second migration");
    }
    for table in ["session", "desktop_login", "oidc_login"] {
        let nullable: String = query_scalar(
            "SELECT is_nullable::text FROM information_schema.columns \
             WHERE table_schema = 'identity' AND table_name = $1 AND column_name = 'provider_id'",
        )
        .bind(table)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(nullable, "YES", "{table}.provider_id");
    }
}
