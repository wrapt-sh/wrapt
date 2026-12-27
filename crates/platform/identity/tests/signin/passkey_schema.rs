//! The passkey tables and checks (OS6h plan T1, ADR-0120 section 3): `identity.passkey`,
//! `identity.passkey_challenge`, the widened `sign_in_method` checks and the `passkey` provider kind,
//! and the reader-first compatibility of the registry (plan P9). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, PgPool, query_scalar};
use support::{MAYA, fixture};
use wrapt_identity::ProviderKind;
use wrapt_testkit::TestDb;

const U1: &str = "00000000-0000-7000-8000-0000000000a1";
const U2: &str = "00000000-0000-7000-8000-0000000000a2";
const S1: &str = "00000000-0000-7000-8000-0000000000b1";
const P1: &str = "00000000-0000-7000-8000-0000000000c1";
const P2: &str = "00000000-0000-7000-8000-0000000000c2";
const K1: &str = "00000000-0000-7000-8000-0000000000d1";
const K2: &str = "00000000-0000-7000-8000-0000000000d2";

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

fn user(id: &str, email: &str, handle: &str) -> String {
    format!(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES ('{id}', '{email}', '{handle}', 'Fictional', 'member', 'active', now(), now())"
    )
}

fn passkey(id: &str, user: &str, name: &str, cred: &str) -> String {
    format!(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
         VALUES ('{id}', '{user}', '{name}', '\\x{cred}'::bytea, '{{}}'::jsonb, now())"
    )
}

fn challenge(id: &str, purpose: &str, user: Option<&str>) -> String {
    let user = user.map_or_else(|| "NULL".to_owned(), |u| format!("'{u}'"));
    format!(
        "INSERT INTO identity.passkey_challenge (id, purpose, user_id, state, created_at, expires_at) \
         VALUES ('{id}', '{purpose}', {user}, '{{}}'::jsonb, now(), now() + interval '5 minutes')"
    )
}

fn provider(id: &str, slug: &str, kind: &str, extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, created_at, updated_at{extra_cols}) \
         VALUES ('{id}', '{slug}', '{kind}', 'Fictional', now(), now(){extra_vals})"
    )
}

#[tokio::test]
async fn the_tables_have_the_columns_the_service_needs() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for (table, want) in [
        (
            "passkey",
            vec![
                "created_at",
                "credential",
                "credential_id",
                "id",
                "last_used_at",
                "name",
                "user_id",
            ],
        ),
        (
            "passkey_challenge",
            vec![
                "client_hash",
                "created_at",
                "expires_at",
                "id",
                "purpose",
                "state",
                "user_id",
            ],
        ),
    ] {
        let got: Vec<String> = query_scalar(
            "SELECT column_name::text FROM information_schema.columns \
             WHERE table_schema = 'identity' AND table_name = $1 ORDER BY 1",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(got, want, "{table}");
    }
}

#[tokio::test]
async fn a_passkey_has_a_bounded_name_and_a_unique_credential_id_and_goes_with_the_person() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;
    ok(pool, &user(U2, "b@wrapt.example", "@b")).await;

    refused(pool, &passkey(K1, U1, "", "01"), "23514").await;
    refused(pool, &passkey(K1, U1, &"x".repeat(61), "01"), "23514").await;
    ok(pool, &passkey(K1, U1, &"x".repeat(60), "01")).await;
    // The credential id is unique across people, not only per person.
    refused(pool, &passkey(K2, U2, "Phone", "01"), "23505").await;
    ok(pool, &passkey(K2, U1, "Phone", "02")).await;
    // An unknown person has no passkeys.
    refused(
        pool,
        &passkey(P1, "00000000-0000-7000-8000-0000000000ff", "Key", "03"),
        "23503",
    )
    .await;

    // Deleting the person deletes their passkeys.
    sqlx::query("DELETE FROM identity.\"user\" WHERE id = $1::uuid")
        .bind(U1)
        .execute(pool)
        .await
        .unwrap();
    let left: i64 = query_scalar("SELECT count(*) FROM identity.passkey")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_challenge_has_a_purpose_and_an_owner_that_agree() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;

    ok(pool, &challenge(K1, "register", Some(U1))).await;
    ok(pool, &challenge(K2, "step_up", Some(U1))).await;
    ok(pool, &challenge(P1, "authenticate", None)).await;
    // Sign-in is anonymous; registration and step-up belong to a person.
    refused(pool, &challenge(P2, "authenticate", Some(U1)), "23514").await;
    refused(pool, &challenge(P2, "register", None), "23514").await;
    refused(pool, &challenge(P2, "recover", Some(U1)), "23514").await;
    refused(
        pool,
        &format!(
            "INSERT INTO identity.passkey_challenge (id, purpose, state, created_at, expires_at) \
             VALUES ('{P2}', 'authenticate', '{{}}'::jsonb, now(), now() - interval '1 minute')"
        ),
        "23514",
    )
    .await;
    // The owner's deletion takes the challenge with it.
    sqlx::query("DELETE FROM identity.\"user\" WHERE id = $1::uuid")
        .bind(U1)
        .execute(pool)
        .await
        .unwrap();
    let left: i64 = query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 1, "only the anonymous challenge is left");
}

#[tokio::test]
async fn the_sign_in_method_checks_accept_passkey_and_the_old_values_and_refuse_others() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;
    let session = |id: &str, method: &str, hash: u8| {
        format!(
            "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at, \
             expires_at, csrf_secret, sign_in_method) \
             VALUES ('{id}', '\\x{hash:02x}'::bytea, '{U1}', now(), now(), now(), now(), '\\x01'::bytea, '{method}')"
        )
    };
    for (i, method) in ["google", "dev", "password", "oidc", "magic_link", "passkey"]
        .into_iter()
        .enumerate()
    {
        let id = format!("00000000-0000-7000-8000-00000000e0{i:02x}");
        ok(pool, &session(&id, method, u8::try_from(i).unwrap())).await;
    }
    refused(pool, &session(K1, "magic", 0x40), "23514").await;

    ok(pool, &session(S1, "passkey", 0x50)).await;
    let desktop = |code: u8, method: &str| {
        format!(
            "INSERT INTO identity.desktop_login (code_hash, user_id, session_id, code_challenge, binding_hash, \
             redirect_uri, purpose, return_path, sign_in_method, created_at, expires_at) \
             VALUES ('\\x{code:02x}'::bytea, '{U1}', '{S1}', 'c', 'b', 'http://127.0.0.1/cb', 'sign_in', '/', \
             '{method}', now(), now())"
        )
    };
    for (i, method) in ["google", "dev", "password", "oidc", "magic_link", "passkey"]
        .into_iter()
        .enumerate()
    {
        ok(pool, &desktop(u8::try_from(i).unwrap(), method)).await;
    }
    refused(pool, &desktop(0x40, "magic"), "23514").await;
    // Both checks were validated by the second migration.
    let unvalidated: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint WHERE NOT convalidated AND connamespace = 'identity'::regnamespace",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(unvalidated, 0);
}

#[tokio::test]
async fn the_provider_kind_accepts_passkey_with_the_slug_passkey_only_and_one_row() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    // Another kind is still refused.
    refused(pool, &provider(P1, "x", "magic", "", ""), "23514").await;
    // The passkey kind has the slug `passkey`; the other direction is open (see the next test).
    refused(pool, &provider(P1, "pk", "passkey", "", ""), "23514").await;
    // A passkey row has no issuer, client or preset.
    refused(
        pool,
        &provider(
            P1,
            "passkey",
            "passkey",
            ", issuer_url",
            ", 'https://idp.example'",
        ),
        "23514",
    )
    .await;
    refused(
        pool,
        &provider(P1, "passkey", "passkey", ", client_id", ", 'client-1'"),
        "23514",
    )
    .await;
    refused(
        pool,
        &provider(P1, "passkey", "passkey", ", preset", ", 'google'"),
        "23514",
    )
    .await;
    ok(pool, &provider(P1, "passkey", "passkey", "", "")).await;
    // At most one: the slug is unique and so is the kind.
    refused(pool, &provider(P2, "passkey", "passkey", "", ""), "23505").await;
    // The other kinds are unaffected.
    ok(pool, &provider(P2, "password", "password", "", "")).await;
    // OS6i's kind survives this migration's rewrite of the check, with its own slug.
    ok(pool, &provider(K1, "magic_link", "magic_link", "", "")).await;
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
async fn an_existing_oidc_provider_may_hold_the_slug_passkey() {
    // Valid before this release, so the migration may not reject it retroactively.
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &oidc(P1, "passkey")).await;
    // The passkey row itself then cannot be created: the slug is taken.
    refused(pool, &provider(P2, "passkey", "passkey", "", ""), "23505").await;
}

/// The provider-kind decoder of the release before this one (`ProviderKind::from_stored` at the
/// branch point): `password` and `oidc` only. Frozen here on purpose.
fn previous_from_stored(name: &str) -> Result<&'static str, String> {
    match name {
        "password" => Ok("password"),
        "oidc" => Ok("oidc"),
        other => Err(format!("unknown provider kind in the database: {other}")),
    }
}

async fn previous_loader(pool: &PgPool) -> Result<Vec<&'static str>, String> {
    let kinds: Vec<String> = query_scalar("SELECT kind FROM identity.auth_provider ORDER BY slug")
        .fetch_all(pool)
        .await
        .unwrap();
    kinds.iter().map(|k| previous_from_stored(k)).collect()
}

#[tokio::test]
async fn the_previous_decoder_rejects_a_left_over_passkey_row_which_is_why_disable_deletes_it() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &provider(P2, "password", "password", "", "")).await;
    assert_eq!(previous_loader(pool).await.unwrap(), vec!["password"]);

    ok(pool, &provider(P1, "passkey", "passkey", "", "")).await;
    let err = previous_loader(pool).await.unwrap_err();
    assert!(err.contains("unknown provider kind"), "{err}");

    // Enabled, then disabled (the row deleted): the previous decoder loads cleanly again.
    sqlx::query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(previous_loader(pool).await.unwrap(), vec!["password"]);
}

#[tokio::test]
async fn this_release_reads_a_passkey_provider_row() {
    // Reader first (ADR-0003): the new decoder knows the kind before any writer exists.
    let f = fixture().await;
    let _ = MAYA;
    ok(f.test.admin(), &provider(P1, "passkey", "passkey", "", "")).await;
    let providers = f.identity.effective_providers().await.unwrap();
    let row = providers
        .iter()
        .find(|p| p.kind == ProviderKind::Passkey)
        .expect("the passkey row is read");
    assert_eq!(row.slug, "passkey");
    assert!(!row.enabled, "off until an admin enables it");
    assert_eq!(ProviderKind::Passkey.as_str(), "passkey");
}

#[tokio::test]
async fn enabled_then_disabled_through_the_service_loads_cleanly_with_the_previous_decoder() {
    // The second half of the N-1 test (P9): the real writers, not hand-written SQL.
    let f = support::passkey::env().await;
    let pool = f.test.admin();
    sqlx::query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(pool)
        .await
        .unwrap();
    let cx = support::admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(&cx, wrapt_identity::NewAuthProvider::passkey())
        .await
        .unwrap();
    // While enabled, an older release would refuse the row: that is why the flag stages it.
    assert!(previous_loader(pool).await.is_err());
    // Turning the last way in off is refused (OS6g-2), so keep password sign-in on.
    support::magic::keep_a_way_in(&f).await;
    f.identity
        .set_auth_provider_enabled(&cx, created.id.unwrap(), false, None)
        .await
        .unwrap();
    // Disabled: the row is gone and the previous decoder reads the table.
    let kinds = previous_loader(pool).await.unwrap();
    assert!(!kinds.contains(&"passkey"), "{kinds:?}");
}
