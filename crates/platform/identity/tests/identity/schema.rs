//! The identity schema (ADR-0009, plan D5): tables, checks, the system user and the roles.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgPool, query_as, query_scalar};
use wrapt_core::Ctx;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_db::{Schema, Tx};
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

const U1: &str = "00000000-0000-7000-8000-0000000000a1";
const U2: &str = "00000000-0000-7000-8000-0000000000a2";
const G1: &str = "00000000-0000-7000-8000-0000000000b1";

async fn run(pool: &PgPool, sql: &str) -> Result<(), (String, Option<String>)> {
    sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| {
            let db = e.as_database_error().expect("a database error");
            (
                db.code().expect("a sqlstate").to_string(),
                db.constraint().map(str::to_owned),
            )
        })
}

async fn ok(pool: &PgPool, sql: &str) {
    if let Err(e) = run(pool, sql).await {
        panic!("expected success, got {e:?}: {sql}");
    }
}

async fn code(pool: &PgPool, sql: &str) -> String {
    match run(pool, sql).await {
        Ok(()) => panic!("expected a failure: {sql}"),
        Err((code, _)) => code,
    }
}

fn user(id: &str, email: &str, handle: &str) -> String {
    format!(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES ('{id}', '{email}', '{handle}', 'Fictional', 'member', 'active', now(), now())"
    )
}

fn ctx() -> Ctx {
    system_ctx(manual_clock())
}

#[tokio::test]
async fn the_migration_creates_every_table() {
    let test = TestDb::new().await.unwrap();
    let tables: Vec<String> = query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'identity' AND table_name <> '_sqlx_migrations' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        tables,
        [
            "agent_epoch",
            "agent_grant",
            "agent_token",
            "auth_provider",
            "auth_provider_secret",
            "auth_throttle",
            "cli_login",
            "credential",
            "desktop_login",
            "grant",
            "group",
            "group_member",
            "instance",
            "invite",
            "link_login",
            "magic_link",
            "oidc_login",
            "passkey",
            "passkey_challenge",
            "password_reset",
            "pat",
            "plugin_prefs",
            "provider_check",
            "service_account",
            "service_account_token",
            "session",
            "setup_token",
            "signup_policy",
            "signup_request",
            "ticket",
            "user",
            "user_identity"
        ]
    );
}

#[tokio::test]
async fn the_system_user_row_matches_the_constant() {
    let test = TestDb::new().await.unwrap();
    let (id, email, handle, name, role, status, system): (
        uuid::Uuid,
        String,
        String,
        String,
        String,
        String,
        bool,
    ) = sqlx::query_as(
        "SELECT id, email, handle, display_name, role, status, is_system FROM identity.\"user\" \
         WHERE is_system",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert_eq!(id, SYSTEM_USER_ID.as_uuid());
    assert_eq!(email, "system@harness.example");
    assert_eq!(handle, "@system");
    assert_eq!(name, "Harness");
    assert_eq!((role.as_str(), status.as_str()), ("admin", "active"));
    assert!(system);
    let n: i64 = query_scalar("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn user_checks() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    // Unique email, unique handle.
    assert_eq!(
        code(pool, &user(U2, "maya@wrapt.example", "@other")).await,
        "23505"
    );
    assert_eq!(
        code(pool, &user(U2, "other@wrapt.example", "@maya")).await,
        "23505"
    );
    // Email must be lowercase.
    assert_eq!(
        code(pool, &user(U2, "Maya2@wrapt.example", "@maya2")).await,
        "23514"
    );
    // Handle shape: leading @, a letter or digit, then [a-z0-9._-], at most 39 characters.
    for bad in [
        "maya",
        "@",
        "@-x",
        "@Maya",
        "@a b",
        &format!("@{}", "a".repeat(40)),
    ] {
        assert_eq!(
            code(pool, &user(U2, "x@wrapt.example", bad)).await,
            "23514",
            "{bad}"
        );
    }
    ok(
        pool,
        &user(U2, "x@wrapt.example", &format!("@{}", "a".repeat(39))),
    )
    .await;
    // Role and status are closed sets.
    assert_eq!(
        code(
            pool,
            "UPDATE identity.\"user\" SET role = 'owner' WHERE is_system"
        )
        .await,
        "23514"
    );
    assert_eq!(
        code(
            pool,
            "UPDATE identity.\"user\" SET status = 'gone' WHERE is_system"
        )
        .await,
        "23514"
    );
    // The Google subject is unique.
    ok(
        pool,
        &format!("UPDATE identity.\"user\" SET google_sub = 's1' WHERE id = '{U1}'"),
    )
    .await;
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.\"user\" SET google_sub = 's1' WHERE id = '{U2}'")
        )
        .await,
        "23505"
    );
}

#[tokio::test]
async fn grant_checks() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    let grant = |class: &str, kind: &str, rest: &str| {
        format!(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
             granted_by, granted_at{}) VALUES (gen_random_uuid(), '{kind}', '{U1}', '{class}', 'why', \
             '{U1}', now(){})",
            if rest.is_empty() {
                ""
            } else {
                ", revoked_at, revoked_by"
            },
            if rest.is_empty() {
                String::new()
            } else {
                format!(", {rest}")
            }
        )
    };
    for class in [
        "revenue",
        "crm.pii",
        "recordings.private",
        "analytics.pii",
        "secrets",
    ] {
        ok(pool, &grant(class, "user", "")).await;
    }
    assert_eq!(code(pool, &grant("payroll", "user", "")).await, "23514");
    // A plugin class `<plugin>:<class>` is stored (ADR-0115); a malformed one is not.
    ok(pool, &grant("demo:secrets", "user", "")).await;
    ok(pool, &grant("demo-2:a.b_c-d", "group", "")).await;
    for bad in ["demo:", ":x", "Demo:x", "demo:a:b", "demo:a b", "demo:X"] {
        assert_eq!(code(pool, &grant(bad, "user", "")).await, "23514", "{bad}");
    }
    assert_eq!(code(pool, &grant("revenue", "agent", "")).await, "23514");
    // Revocation sets both columns or neither.
    assert_eq!(
        code(pool, &grant("revenue", "user", "now(), NULL")).await,
        "23514"
    );
    ok(pool, &grant("revenue", "group", &format!("now(), '{U1}'"))).await;
    // Foreign keys: the granting user must exist.
    assert_eq!(
        code(
            pool,
            &format!(
                "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
                 granted_by, granted_at) VALUES (gen_random_uuid(), 'user', '{U1}', 'revenue', 'why', \
                 '{U2}', now())"
            )
        )
        .await,
        "23503"
    );
}

#[tokio::test]
async fn session_pat_and_login_checks() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    let session = |method: &str, hash: &str| {
        format!(
            "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, \
             idle_expires_at, expires_at, csrf_secret, ip, sign_in_method) \
             VALUES (gen_random_uuid(), '\\x{hash}', '{U1}', now(), now(), now(), now(), '\\x00', \
             '127.0.0.1'::inet, '{method}')"
        )
    };
    ok(pool, &session("google", "01")).await;
    ok(pool, &session("dev", "02")).await;
    ok(pool, &session("password", "03")).await; // widened by OS6a
    assert_eq!(code(pool, &session("magic", "04")).await, "23514");
    assert_eq!(code(pool, &session("google", "01")).await, "23505");
    let ip: Option<String> = query_scalar("SELECT host(ip) FROM identity.session LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(ip.as_deref(), Some("127.0.0.1"));

    let pat = |name: &str, hash: &str| {
        format!(
            "INSERT INTO identity.pat (id, user_id, name, token_hash, scopes, created_at, expires_at) \
             VALUES (gen_random_uuid(), '{U1}', '{name}', '\\x{hash}', '{{tasks:read}}', now(), now())"
        )
    };
    ok(pool, &pat("cli", "01")).await;
    assert_eq!(code(pool, &pat("", "02")).await, "23514");
    assert_eq!(code(pool, &pat(&"n".repeat(101), "02")).await, "23514");
    ok(pool, &pat(&"n".repeat(100), "02")).await;
    assert_eq!(code(pool, &pat("again", "01")).await, "23505");

    ok(
        pool,
        "INSERT INTO identity.oidc_login VALUES ('\\x01', '\\x02', 'n', 'v', '/', false, now(), now())",
    )
    .await;
    assert_eq!(
        code(
            pool,
            "INSERT INTO identity.oidc_login VALUES ('\\x01', '\\x02', 'n', 'v', '/', false, now(), now())"
        )
        .await,
        "23505"
    );
}

fn agent_grant(id: &str, binding: &str, sandbox: &str, extra: &str) -> String {
    format!(
        "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, sandbox_id, \
         epoch, created_at, expires_at, created_by{}) \
         VALUES ('{id}', '{U1}', 'TH-1', '{{tasks:read}}', '{binding}', {sandbox}, 1, now(), \
         now() + interval '1 hour', '{{}}'::jsonb{})",
        if extra.is_empty() { "" } else { ", revoked_at" },
        if extra.is_empty() {
            String::new()
        } else {
            format!(", {extra}")
        }
    )
}

#[tokio::test]
async fn the_agent_epoch_row_exists_and_there_is_only_one() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let (epoch, frozen, by, reason): (i64, bool, Option<uuid::Uuid>, String) =
        sqlx::query_as("SELECT epoch, frozen, changed_by, reason FROM identity.agent_epoch")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        (epoch, frozen, by, reason.as_str()),
        (1, false, None, "initial")
    );
    // A second row is refused (the key is the constant `true`), and so are a false key and epoch 0.
    assert_eq!(
        code(
            pool,
            "INSERT INTO identity.agent_epoch VALUES (true, 2, false, now(), NULL, 'x')"
        )
        .await,
        "23505"
    );
    assert_eq!(
        code(
            pool,
            "INSERT INTO identity.agent_epoch VALUES (false, 2, false, now(), NULL, 'x')"
        )
        .await,
        "23514"
    );
    assert_eq!(
        code(pool, "UPDATE identity.agent_epoch SET epoch = 0").await,
        "23514"
    );
}

#[tokio::test]
async fn agent_grant_checks() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    let g = |n: u8| format!("00000000-0000-7000-8000-0000000000c{n}");
    // A sandbox grant needs a sandbox id and a probe grant must not have one.
    assert_eq!(
        code(pool, &agent_grant(&g(1), "sandbox", "NULL", "")).await,
        "23514"
    );
    assert_eq!(
        code(pool, &agent_grant(&g(1), "probe", "'sb-fictional-1'", "")).await,
        "23514"
    );
    assert_eq!(
        code(pool, &agent_grant(&g(1), "service", "'sb-fictional-1'", "")).await,
        "23514"
    );
    ok(pool, &agent_grant(&g(1), "sandbox", "'sb-fictional-1'", "")).await;
    ok(pool, &agent_grant(&g(2), "probe", "NULL", "")).await;
    // One live grant per sandbox; a revoked one frees the sandbox.
    assert_eq!(
        code(pool, &agent_grant(&g(3), "sandbox", "'sb-fictional-1'", "")).await,
        "23505"
    );
    ok(
        pool,
        &agent_grant(&g(3), "sandbox", "'sb-fictional-1'", "now()"),
    )
    .await;
    ok(
        pool,
        &format!(
            "UPDATE identity.agent_grant SET revoked_at = now() WHERE id = '{}'",
            g(1)
        ),
    )
    .await;
    ok(pool, &agent_grant(&g(4), "sandbox", "'sb-fictional-1'", "")).await;
    // The expiry is after the creation.
    assert_eq!(
        code(
            pool,
            &format!(
                "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, \
                 sandbox_id, epoch, created_at, expires_at, created_by) VALUES ('{}', '{U1}', 'TH-2', \
                 '{{}}', 'sandbox', 'sb-fictional-2', 1, now(), now(), '{{}}'::jsonb)",
                g(5)
            )
        )
        .await,
        "23514"
    );
    // The user must exist.
    assert_eq!(
        code(
            pool,
            &format!(
                "INSERT INTO identity.agent_grant (id, on_behalf_of, subject_ref, scopes, binding, \
                 sandbox_id, epoch, created_at, expires_at, created_by) VALUES ('{}', '{U2}', 'TH-2', \
                 '{{}}', 'sandbox', 'sb-fictional-2', 1, now(), now() + interval '1 hour', '{{}}'::jsonb)",
                g(5)
            )
        )
        .await,
        "23503"
    );
    // Defaults: no classes, no toolsets, empty policies, audience api and mcp.
    let (classes, toolsets, policies, audience): (
        Vec<String>,
        Vec<String>,
        serde_json::Value,
        Vec<String>,
    ) = sqlx::query_as(
        "SELECT data_classes, toolsets, policies, audience FROM identity.agent_grant WHERE id = $1",
    )
    .bind(uuid::Uuid::parse_str(&g(2)).unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(classes.is_empty() && toolsets.is_empty());
    assert_eq!(policies, serde_json::json!({}));
    assert_eq!(audience, ["api", "mcp"]);

    // Tokens: unique hash, the grant must exist.
    let token = |grant: &str, hash: &str| {
        format!(
            "INSERT INTO identity.agent_token (id, grant_id, token_hash, created_at, expires_at) \
             VALUES (gen_random_uuid(), '{grant}', '\\x{hash}', now(), now() + interval '30 minutes')"
        )
    };
    ok(pool, &token(&g(2), "01")).await;
    assert_eq!(code(pool, &token(&g(2), "01")).await, "23505");
    assert_eq!(code(pool, &token(&g(9), "02")).await, "23503");
}

#[tokio::test]
async fn group_members_reference_users_and_groups() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    ok(
        pool,
        &format!("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ('{G1}', 'eng', 'Engineering', 'local')"),
    )
    .await;
    assert_eq!(
        code(
            pool,
            "INSERT INTO identity.\"group\" (id, slug, name, source) VALUES (gen_random_uuid(), 'x', 'X', 'ldap')"
        )
        .await,
        "23514"
    );
    ok(
        pool,
        &format!("INSERT INTO identity.group_member VALUES ('{G1}', '{U1}')"),
    )
    .await;
    assert_eq!(
        code(
            pool,
            &format!("INSERT INTO identity.group_member VALUES ('{G1}', '{U1}')")
        )
        .await,
        "23505"
    );
    assert_eq!(
        code(
            pool,
            &format!("INSERT INTO identity.group_member VALUES ('{G1}', '{U2}')")
        )
        .await,
        "23503"
    );
}

#[tokio::test]
async fn the_identity_role_reads_and_writes_its_tables_and_a_module_role_cannot() {
    let test = TestDb::new().await.unwrap();
    let cx = ctx();
    let mut tx = Tx::begin(test.db(), wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(n, 1);
    sqlx::query("UPDATE identity.\"user\" SET timezone = 'Europe/Berlin' WHERE is_system")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in [
        "grant",
        "group",
        "group_member",
        "session",
        "pat",
        "oidc_login",
        "cli_login",
        "desktop_login",
        "service_account",
        "service_account_token",
    ] {
        sqlx::query(AssertSqlSafe(format!(
            "SELECT count(*) FROM identity.\"{table}\""
        )))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    }
    tx.rollback().await.unwrap();

    // The history table is read-only for the schema role.
    let mut tx = Tx::begin(test.db(), wrapt_identity::SCHEMA, &cx)
        .await
        .unwrap();
    let write = sqlx::query("DELETE FROM identity._sqlx_migrations")
        .execute(&mut *tx)
        .await;
    assert!(write.is_err());
    drop(tx);

    // A module role has no privilege on identity tables.
    let mut tx = Tx::begin(test.db(), Schema::new("fx_widgets"), &cx)
        .await
        .unwrap();
    let denied = sqlx::query("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(&mut *tx)
        .await
        .unwrap_err();
    assert_eq!(denied.as_database_error().unwrap().code().unwrap(), "42501");
}

#[test]
fn the_migrator_spec_names_the_crate() {
    let spec = wrapt_identity::migrator_spec();
    assert_eq!(spec.schema().name(), "identity");
}

fn invite(id: &str, email: &str, hash: u8, extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "INSERT INTO identity.invite (id, email, role, token_hash, created_by, created_at, \
         expires_at, delivery{extra_cols}) VALUES ('{id}', '{email}', 'member', \
         decode(repeat('{hash:02x}', 32), 'hex'), '{U1}', now(), now() + interval '24 hours', \
         'link'{extra_vals})"
    )
}

const I1: &str = "00000000-0000-7000-8000-0000000000c1";
const I2: &str = "00000000-0000-7000-8000-0000000000c2";
const I3: &str = "00000000-0000-7000-8000-0000000000c3";

#[tokio::test]
async fn existing_users_are_onboarded_by_the_migration() {
    let test = TestDb::new().await.unwrap();
    // The system user row that exists when the migration runs is onboarded.
    let pending: i64 =
        query_scalar("SELECT count(*) FROM identity.\"user\" WHERE onboarded_at IS NULL")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert_eq!(pending, 0);
    // A user inserted afterwards is gated unless the writer sets the column.
    ok(test.admin(), &user(U1, "maya@wrapt.example", "@maya")).await;
    let at: Option<wrapt_core::time::Timestamp> =
        query_scalar("SELECT onboarded_at FROM identity.\"user\" WHERE id = $1::uuid")
            .bind(U1)
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert!(at.is_none());
    // invited_by is a user id.
    assert_eq!(
        code(
            test.admin(),
            &format!("UPDATE identity.\"user\" SET invited_by = '{U2}' WHERE id = '{U1}'")
        )
        .await,
        "23503"
    );
    ok(
        test.admin(),
        &format!("UPDATE identity.\"user\" SET invited_by = '{U1}' WHERE id = '{U1}'"),
    )
    .await;
}

#[tokio::test]
async fn invite_constraints() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "maya@wrapt.example", "@maya")).await;
    ok(pool, &invite(I1, "lena@wrapt.example", 1, "", "")).await;
    // One open invite per email; the token hash is unique.
    assert_eq!(
        code(pool, &invite(I2, "lena@wrapt.example", 2, "", "")).await,
        "23505"
    );
    assert_eq!(
        code(pool, &invite(I2, "other@wrapt.example", 1, "", "")).await,
        "23505"
    );
    // The email is lowercase and has an @ after the first character; the role is closed.
    assert_eq!(
        code(pool, &invite(I2, "Lena2@wrapt.example", 3, "", "")).await,
        "23514"
    );
    assert_eq!(code(pool, &invite(I2, "nobody", 3, "", "")).await, "23514");
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.invite SET role = 'owner' WHERE id = '{I1}'")
        )
        .await,
        "23514"
    );
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.invite SET delivery = 'sms' WHERE id = '{I1}'")
        )
        .await,
        "23514"
    );
    // A revoked invite needs its reason and a reason needs the revocation.
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.invite SET revoked_at = now() WHERE id = '{I1}'")
        )
        .await,
        "23514"
    );
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.invite SET revoke_reason = 'revoked' WHERE id = '{I1}'")
        )
        .await,
        "23514"
    );
    assert_eq!(
        code(
            pool,
            &format!(
                "UPDATE identity.invite SET revoked_at = now(), revoke_reason = 'deleted' \
                 WHERE id = '{I1}'"
            )
        )
        .await,
        "23514"
    );
    // Redeemed and revoked exclude each other; a redemption names its user.
    assert_eq!(
        code(
            pool,
            &format!("UPDATE identity.invite SET redeemed_at = now() WHERE id = '{I1}'")
        )
        .await,
        "23514"
    );
    ok(
        pool,
        &format!(
            "UPDATE identity.invite SET redeemed_at = now(), redeemed_user_id = '{U1}' \
             WHERE id = '{I1}'"
        ),
    )
    .await;
    assert_eq!(
        code(
            pool,
            &format!(
                "UPDATE identity.invite SET revoked_at = now(), revoke_reason = 'revoked' \
                 WHERE id = '{I1}'"
            )
        )
        .await,
        "23514"
    );
    // A redeemed invite no longer holds the address open.
    ok(pool, &invite(I2, "lena@wrapt.example", 4, "", "")).await;
    ok(
        pool,
        &format!(
            "UPDATE identity.invite SET revoked_at = now(), revoke_reason = 'resent' WHERE id = '{I2}'"
        ),
    )
    .await;
    // Ancestry never blocks deleting the old row.
    ok(
        pool,
        &invite(
            I3,
            "lena@wrapt.example",
            5,
            ", resent_from",
            &format!(", '{I2}'"),
        ),
    )
    .await;
    ok(
        pool,
        &format!("DELETE FROM identity.invite WHERE id = '{I2}'"),
    )
    .await;
    let from: Option<uuid::Uuid> =
        query_scalar("SELECT resent_from FROM identity.invite WHERE id = $1::uuid")
            .bind(I3)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(from.is_none());
}

#[tokio::test]
async fn the_oidc_login_carries_an_invite_hash_and_the_account_chooser_flag() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(
        pool,
        "INSERT INTO identity.oidc_login (state_hash, binding_hash, nonce, pkce_verifier, \
         return_to, step_up, created_at, expires_at) \
         VALUES ('\\x01', '\\x02', 'n', 'v', '/', false, now(), now())",
    )
    .await;
    let (hash, select): (Option<Vec<u8>>, bool) =
        sqlx::query_as("SELECT invite_hash, prompt_select FROM identity.oidc_login")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(hash.is_none());
    assert!(!select);
}

#[tokio::test]
async fn desktop_login_has_its_columns_and_only_hashes() {
    let test = TestDb::new().await.unwrap();
    let columns: Vec<(String, String, String)> = query_as(
        "SELECT column_name::text, data_type::text, is_nullable::text \
         FROM information_schema.columns \
         WHERE table_schema = 'identity' AND table_name = 'desktop_login' ORDER BY column_name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let got: Vec<(&str, &str, &str)> = columns
        .iter()
        .map(|(n, t, null)| (n.as_str(), t.as_str(), null.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("auth_time", "timestamp with time zone", "YES"),
            ("binding_hash", "text", "NO"),
            ("code_challenge", "text", "NO"),
            ("code_hash", "bytea", "NO"),
            ("created_at", "timestamp with time zone", "NO"),
            ("expires_at", "timestamp with time zone", "NO"),
            ("provider_id", "uuid", "YES"),
            ("purpose", "text", "NO"),
            ("redirect_uri", "text", "NO"),
            ("return_path", "text", "NO"),
            ("session_id", "uuid", "NO"),
            ("sign_in_method", "text", "NO"),
            ("ticket_expires_at", "timestamp with time zone", "YES"),
            ("ticket_hash", "bytea", "YES"),
            ("ticket_used_at", "timestamp with time zone", "YES"),
            ("used_at", "timestamp with time zone", "YES"),
            ("user_id", "uuid", "NO"),
        ]
    );
    let indexes: Vec<String> = query_scalar(
        "SELECT indexname::text FROM pg_indexes \
         WHERE schemaname = 'identity' AND tablename = 'desktop_login' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    for wanted in [
        "desktop_login_user_idx",
        "desktop_login_session_idx",
        "desktop_login_ticket_idx",
    ] {
        assert!(indexes.iter().any(|i| i == wanted), "{wanted}: {indexes:?}");
    }
}

const S1: &str = "00000000-0000-7000-8000-0000000000c1";
const D1: &str = "00000000-0000-7000-8000-0000000000d1";

fn session_row(id: &str, hash: u8, method: &str) -> String {
    format!(
        "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, idle_expires_at, \
         expires_at, csrf_secret, sign_in_method) \
         VALUES ('{id}', '\\x{hash:02x}'::bytea, '{U1}', now(), now(), now(), now(), '\\x01'::bytea, '{method}')"
    )
}

fn desktop_row(code: u8, method: &str) -> String {
    format!(
        "INSERT INTO identity.desktop_login (code_hash, user_id, session_id, code_challenge, binding_hash, \
         redirect_uri, purpose, return_path, sign_in_method, created_at, expires_at) \
         VALUES ('\\x{code:02x}'::bytea, '{U1}', '{S1}', 'c', 'b', 'http://127.0.0.1/cb', 'sign_in', '/', \
         '{method}', now(), now())"
    )
}

#[tokio::test]
async fn the_sign_in_method_checks_accept_password_and_refuse_an_unknown_method() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;
    for (i, method) in ["google", "dev", "password", "oidc", "magic_link"]
        .into_iter()
        .enumerate()
    {
        let n = u8::try_from(i).unwrap() + 1;
        ok(
            pool,
            &session_row(
                &format!("00000000-0000-7000-8000-0000000000e{n}"),
                n,
                method,
            ),
        )
        .await;
    }
    assert_eq!(code(pool, &session_row(S1, 9, "magic")).await, "23514");
    assert_eq!(code(pool, &session_row(S1, 9, "")).await, "23514");
    ok(pool, &session_row(S1, 10, "password")).await;
    for (i, method) in ["google", "dev", "password", "oidc", "magic_link"]
        .into_iter()
        .enumerate()
    {
        ok(pool, &desktop_row(u8::try_from(i).unwrap() + 1, method)).await;
    }
    assert_eq!(code(pool, &desktop_row(9, "magic")).await, "23514");
    // Both constraints are validated (the second migration ran) and keep their names.
    let validated: Vec<(String, bool)> = query_as(
        "SELECT conname::text, convalidated FROM pg_constraint \
         WHERE conname IN ('session_sign_in_method_check', 'desktop_login_sign_in_method_check') \
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        validated,
        [
            ("desktop_login_sign_in_method_check".to_owned(), true),
            ("session_sign_in_method_check".to_owned(), true),
        ]
    );
}

#[tokio::test]
async fn credential_throttle_and_reset_tables_have_their_columns_and_checks() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    for (table, want) in [
        (
            "credential",
            vec![
                "created_at",
                "hash",
                "kind",
                "last_used_at",
                "user_id",
                "version",
            ],
        ),
        (
            "auth_throttle",
            vec!["failures", "key_hash", "locked_until", "updated_at"],
        ),
        (
            "password_reset",
            vec![
                "created_at",
                "created_by",
                "expires_at",
                "id",
                "kind",
                "token_hash",
                "used_at",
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
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;
    let cred = |kind: &str| {
        format!(
            "INSERT INTO identity.credential (user_id, kind, hash, created_at) \
             VALUES ('{U1}', '{kind}', 'x', now())"
        )
    };
    assert_eq!(code(pool, &cred("totp")).await, "23514");
    ok(pool, &cred("password")).await;
    assert_eq!(
        code(pool, &cred("password")).await,
        "23505",
        "one per person and kind"
    );
    ok(pool, &cred("passkey")).await;
    let version: i64 = query_scalar("SELECT version FROM identity.credential LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, 1);
    let reset = |id: &str, hash: u8, kind: &str| {
        format!(
            "INSERT INTO identity.password_reset (id, user_id, token_hash, kind, created_at, expires_at) \
             VALUES ('{id}', '{U1}', '\\x{hash:02x}'::bytea, '{kind}', now(), now())"
        )
    };
    ok(pool, &reset(S1, 1, "mail")).await;
    ok(pool, &reset(D1, 2, "admin")).await;
    assert_eq!(code(pool, &reset(U2, 3, "sms")).await, "23514");
    assert_eq!(
        code(
            pool,
            &reset("00000000-0000-7000-8000-0000000000c9", 1, "mail")
        )
        .await,
        "23505",
        "token hashes are unique"
    );
    ok(
        pool,
        "INSERT INTO identity.auth_throttle (key_hash, failures, updated_at) VALUES ('\\x01'::bytea, 1, now())",
    )
    .await;
    assert_eq!(
        code(
            pool,
            "INSERT INTO identity.auth_throttle (key_hash, failures, updated_at) VALUES ('\\x02'::bytea, -1, now())"
        )
        .await,
        "23514"
    );
}

fn magic_row(id: &str, hash: &str, browser: &str, extra: &str) -> String {
    format!(
        "INSERT INTO identity.magic_link (id, user_id, token_hash, browser_hash, created_at, expires_at{extra}) \
         VALUES ('{id}', '{U1}', {hash}, {browser}, now(), now())"
    )
}

fn bytes32(n: u8) -> String {
    format!("decode(repeat('{n:02x}', 32), 'hex')")
}

#[tokio::test]
async fn the_magic_link_table_has_its_columns_checks_and_cascade() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let got: Vec<String> = query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'identity' AND table_name = 'magic_link' ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        got,
        [
            "browser_hash",
            "created_at",
            "expires_at",
            "id",
            "return_path",
            "token_hash",
            "used_at",
            "user_id"
        ]
    );
    ok(pool, &user(U1, "a@wrapt.example", "@a")).await;
    ok(pool, &magic_row(S1, &bytes32(1), &bytes32(2), "")).await;
    assert_eq!(
        code(pool, &magic_row(D1, &bytes32(1), &bytes32(3), "")).await,
        "23505",
        "token hashes are unique"
    );
    assert_eq!(
        code(pool, &magic_row(D1, "'\\x01'::bytea", &bytes32(3), "")).await,
        "23514",
        "a token hash is 32 bytes"
    );
    assert_eq!(
        code(pool, &magic_row(D1, &bytes32(4), "'\\x01'::bytea", "")).await,
        "23514",
        "a browser hash is 32 bytes"
    );
    assert_eq!(
        code(
            pool,
            &magic_row(U2, &bytes32(5), &bytes32(6), "").replace(U1, U2)
        )
        .await,
        "23503",
        "the person must exist"
    );
    let indexes: Vec<String> = query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'identity' AND tablename = 'magic_link'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(
        indexes.iter().any(|i| i.contains("(user_id)")),
        "{indexes:?}"
    );
    // Deleting the person deletes their links.
    ok(
        pool,
        &format!("DELETE FROM identity.\"user\" WHERE id = '{U1}'"),
    )
    .await;
    let left: i64 = query_scalar("SELECT count(*) FROM identity.magic_link")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

fn provider_row(id: &str, slug: &str, kind: &str, extra_cols: &str, extra_vals: &str) -> String {
    format!(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, created_at, updated_at{extra_cols}) \
         VALUES ('{id}', '{slug}', '{kind}', 'Fictional', now(), now(){extra_vals})"
    )
}

#[tokio::test]
async fn the_provider_checks_admit_one_managed_magic_link_row_and_no_other_shape() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &provider_row(G1, "magic_link", "magic_link", "", "")).await;
    assert_eq!(
        code(pool, &provider_row(U1, "magic_link", "magic_link", "", "")).await,
        "23505",
        "one row"
    );
    assert_eq!(
        code(pool, &provider_row(U2, "other", "magic_link", "", "")).await,
        "23514",
        "slug magic_link iff kind magic_link"
    );
    assert_eq!(
        code(
            pool,
            &provider_row(
                D1,
                "magic_link",
                "oidc",
                ", issuer_url, client_id",
                ", 'https://idp.example', 'c'"
            )
        )
        .await,
        "23514"
    );
    // A magic-link row has no issuer, client or preset.
    sqlx::raw_sql("DELETE FROM identity.auth_provider")
        .execute(pool)
        .await
        .unwrap();
    for extra in [
        (", issuer_url", ", 'https://idp.example'"),
        (", client_id", ", 'c'"),
        (", preset", ", 'google'"),
    ] {
        assert_eq!(
            code(
                pool,
                &provider_row(G1, "magic_link", "magic_link", extra.0, extra.1)
            )
            .await,
            "23514",
            "{extra:?}"
        );
    }
    // The dashed slug of an ordinary OIDC provider is still fine and coexists.
    ok(pool, &provider_row(G1, "magic_link", "magic_link", "", "")).await;
    ok(
        pool,
        &provider_row(
            D1,
            "magic-link",
            "oidc",
            ", issuer_url, client_id",
            ", 'https://idp.example', 'c'",
        ),
    )
    .await;
    // Any other underscore slug stays refused by the slug check.
    assert_eq!(
        code(
            pool,
            &provider_row(
                U1,
                "other_one",
                "oidc",
                ", issuer_url, client_id",
                ", 'https://idp.example', 'c'"
            )
        )
        .await,
        "23514"
    );
    // Every check this migration added is validated (the second migration ran).
    let unvalidated: Vec<String> = query_scalar(
        "SELECT conname::text FROM pg_constraint \
         WHERE connamespace = 'identity'::regnamespace AND NOT convalidated ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(unvalidated.is_empty(), "{unvalidated:?}");
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `identity` table.
#[tokio::test]
async fn identity_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 5] = [
        (
            "identity.session",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "identity.pat",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "identity.ticket",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "identity.auth_throttle",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        ("identity.user", &[]),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
