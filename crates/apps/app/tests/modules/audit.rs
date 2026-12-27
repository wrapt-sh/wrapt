//! Identity's security audit through `AuditSink` (plan B2, D21): every identity write commits
//! with exactly one `audit.entry` row of the right action and actor, and rolls back with it.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::{HeaderMap, HeaderValue};
use serde_json::Value;
use sqlx::Row;
use support::{
    MAYA, TOM, TestApp, app_with, build_on, config_with_bootstrap_admins, grant_platform_roles,
    load_fixture_people, session_cx,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::principal::{Role, SYSTEM_USER_ID};
use wrapt_core::time::Clock as _;
use wrapt_identity::{
    CreatePat, IdentityError, SignInMethod, StartSession, UserStatus, VerifiedGoogleIdentity,
};
use wrapt_testkit::TestDb;

#[derive(Debug)]
struct Entry {
    #[allow(dead_code)]
    action: String,
    actor: Value,
    actor_user_id: Uuid,
    outcome: String,
    category: String,
    details: Value,
}

impl Entry {
    fn actor_type(&self) -> &str {
        self.actor["type"].as_str().unwrap()
    }
}

async fn entries(t: &TestApp, action: &str) -> Vec<Entry> {
    sqlx::query(
        "SELECT action, actor, actor_user_id, outcome, category, details FROM audit.entry \
         WHERE action = $1 ORDER BY occurred_at, id",
    )
    .bind(action)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| Entry {
        action: r.get("action"),
        actor: r.get("actor"),
        actor_user_id: r.get("actor_user_id"),
        outcome: r.get("outcome"),
        category: r.get("category"),
        details: r.get("details"),
    })
    .collect()
}

/// Seeding Maya and Tom is itself audited: one `user.provisioned` row each, by the system, plus one
/// `instance.setup_completed` row, because seeding an admin completes a pending instance (OS6c, D11).
const SEED_ROWS: i64 = 3;

/// The rows written since seeding.
async fn total(t: &TestApp) -> i64 {
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    all - SEED_ROWS
}

async fn seeded() -> TestApp {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let seeded = entries(&t, "user.provisioned").await;
    assert_eq!(seeded.len(), 2);
    assert!(seeded.iter().all(|e| e.actor_type() == "system"));
    assert_eq!(total(&t).await, 0);
    t
}

fn cookie_headers(set_cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let pair = set_cookie.split(';').next().unwrap();
    headers.insert(http::header::COOKIE, HeaderValue::from_str(pair).unwrap());
    headers
}

fn is_security_success(e: &Entry) -> bool {
    e.category == "security" && e.outcome == "success"
}

#[tokio::test]
async fn a_role_change_commits_with_one_row_naming_the_admin() {
    let t = seeded().await;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    t.app
        .platform
        .identity
        .set_role(&admin, TOM, Role::Admin)
        .await
        .unwrap();
    assert_eq!(total(&t).await, 1);
    let rows = entries(&t, "user.role_changed").await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(is_security_success(row));
    assert_eq!(row.actor_type(), "user");
    assert_eq!(row.actor_user_id, MAYA.as_uuid());
    assert_eq!(row.details["user_id"], TOM.to_string());
    assert_eq!(row.details["from"], "member");
    assert_eq!(row.details["to"], "admin");
}

#[tokio::test]
async fn a_sign_in_and_a_sign_out_name_the_user_not_the_system() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let session = identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
    let signed_in = entries(&t, "session.signed_in").await;
    assert_eq!(signed_in.len(), 1);
    assert_eq!(signed_in[0].actor_type(), "user");
    assert_eq!(signed_in[0].actor_user_id, TOM.as_uuid());
    assert_eq!(signed_in[0].details["method"], "dev");

    identity
        .sign_out(&cookie_headers(&session.set_cookie))
        .await
        .unwrap();
    let signed_out = entries(&t, "session.signed_out").await;
    assert_eq!(signed_out.len(), 1);
    assert_eq!(signed_out[0].actor_type(), "user");
    assert_eq!(signed_out[0].actor_user_id, TOM.as_uuid());
    assert_eq!(total(&t).await, 2);
}

#[tokio::test]
async fn rotating_a_presented_session_names_the_user_signing_in() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let maya = identity
        .start_session(StartSession::new(MAYA, SignInMethod::Dev))
        .await
        .unwrap();
    // Maya's cookie is presented while signing in as Tom.
    let presented = cookie_headers(&maya.set_cookie);
    identity
        .start_session(StartSession {
            presented: Some(&presented),
            ..StartSession::new(TOM, SignInMethod::Dev)
        })
        .await
        .unwrap();

    let revoked = entries(&t, "session.revoked").await;
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].actor_type(), "user");
    assert_eq!(revoked[0].actor_user_id, TOM.as_uuid());
    assert_eq!(revoked[0].details["user_id"], MAYA.to_string());
    assert_eq!(revoked[0].details["reason"], "rotated");
    let signed_in = entries(&t, "session.signed_in").await;
    assert_eq!(signed_in.len(), 2);
    assert_eq!(
        signed_in.last().unwrap().actor_user_id,
        TOM.as_uuid(),
        "the sign-in row names Tom"
    );
}

#[tokio::test]
async fn creating_and_revoking_a_token_each_write_one_row_for_the_owner() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let cx = session_cx(&t, TOM, Role::Member, 60);
    let created = identity
        .tokens()
        .create(
            &cx,
            CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let rows = entries(&t, "token.created").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_type(), "user");
    assert_eq!(rows[0].actor_user_id, TOM.as_uuid());
    assert_eq!(rows[0].details["token_id"], created.id.to_string());
    // The row never holds the token.
    assert!(!rows[0].details.to_string().contains(&created.token));

    identity
        .tokens()
        .revoke_mine(&cx, created.id)
        .await
        .unwrap();
    let rows = entries(&t, "token.revoked").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].actor_user_id, TOM.as_uuid());
    assert_eq!(rows[0].details["reason"], "revoked");
    assert_eq!(total(&t).await, 2);
}

#[tokio::test]
async fn a_deactivation_names_the_admin_on_every_row_it_writes() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    for _ in 0..2 {
        identity
            .start_session(StartSession::new(TOM, SignInMethod::Dev))
            .await
            .unwrap();
    }
    let member = session_cx(&t, TOM, Role::Member, 60);
    identity
        .tokens()
        .create(
            &member,
            CreatePat {
                name: "ci".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();

    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    identity
        .set_status(&admin, TOM, UserStatus::Deactivated)
        .await
        .unwrap();

    let status = entries(&t, "user.status_changed").await;
    assert_eq!(status.len(), 1);
    assert_eq!(status[0].actor_user_id, MAYA.as_uuid());
    assert_eq!(status[0].details["to"], "deactivated");

    let revoked = entries(&t, "session.revoked").await;
    assert_eq!(revoked.len(), 2);
    for row in &revoked {
        assert_eq!(row.actor_type(), "user");
        assert_eq!(row.actor_user_id, MAYA.as_uuid());
        assert_eq!(row.details["user_id"], TOM.to_string());
        assert_eq!(row.details["by"], MAYA.to_string());
        assert_eq!(row.details["reason"], "user_deactivated");
    }
    let tokens = entries(&t, "token.revoked").await;
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].actor_user_id, MAYA.as_uuid());
}

fn google(sub: &str, email: &str) -> VerifiedGoogleIdentity {
    VerifiedGoogleIdentity {
        sub: sub.to_owned(),
        email: email.to_owned(),
        email_verified: true,
        hd: Some("wrapt.example".to_owned()),
        name: Some("Fictional Person".to_owned()),
        picture: None,
    }
}

#[tokio::test]
async fn a_bootstrap_promotion_and_a_jit_user_are_recorded_as_the_system() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config_with_bootstrap_admins(
        &test,
        &[
            "maya@wrapt.example",
            "tom@wrapt.example",
            "zoe@wrapt.example",
        ],
    );
    let t = build_on(test, config, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let identity = &t.app.platform.identity;

    // Tom is a seeded member whose email is on the bootstrap list: signing in promotes him.
    identity
        .provision_google(&google("sub-tom", "tom@wrapt.example"), None)
        .await
        .unwrap();
    let promoted = entries(&t, "user.role_changed").await;
    assert_eq!(promoted.len(), 1);
    assert_eq!(promoted[0].actor_type(), "system");
    assert_eq!(promoted[0].actor_user_id, SYSTEM_USER_ID.as_uuid());
    assert_eq!(promoted[0].details["to"], "admin");
    assert_eq!(promoted[0].details["by"], SYSTEM_USER_ID.to_string());

    // A bootstrap admin the platform has never seen is provisioned just in time, by the system
    // (everyone else needs an invite, ADR-0109).
    identity
        .provision_google(&google("sub-zoe", "zoe@wrapt.example"), None)
        .await
        .unwrap();
    let provisioned = entries(&t, "user.provisioned").await;
    assert_eq!(provisioned.len(), 3, "two seeded users and Zoe");
    let zoe = provisioned.last().unwrap();
    assert_eq!(zoe.actor_type(), "system");
    assert_eq!(zoe.details["role"], "admin");
}

#[tokio::test]
async fn a_sign_in_refused_for_want_of_an_invite_is_audited_with_the_email_hash_only() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let error = identity
        .provision_google(&google("sub-new", "newcomer@wrapt.example"), None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        wrapt_identity::IdentityError::SignInRefused(wrapt_identity::Refusal::NotInvited)
    ));
    let rows = entries(&t, "session.sign_in_refused").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "denied");
    assert_eq!(rows[0].category, "security");
    assert_eq!(rows[0].details["reason"], "not_invited");
    let hash = wrapt_identity::email_sha256_hex("newcomer@wrapt.example");
    assert_eq!(rows[0].details["email_sha256_128"], hash[..32]);
    assert!(!rows[0].details.to_string().contains("newcomer"));
}

#[tokio::test]
async fn without_insert_on_the_trail_the_identity_write_rolls_back() {
    let t = seeded().await;
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_identity")
        .execute(t.test.admin())
        .await
        .unwrap();
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let error = t
        .app
        .platform
        .identity
        .set_role(&admin, TOM, Role::Admin)
        .await
        .unwrap_err();
    assert!(matches!(error, IdentityError::Internal(_)), "{error}");

    let role: String = sqlx::query_scalar("SELECT role FROM identity.\"user\" WHERE id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        role, "member",
        "the role change rolled back with the audit write"
    );
    assert_eq!(total(&t).await, 0);
}

#[tokio::test]
async fn an_agent_grant_its_token_and_its_revocation_each_write_one_row() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let tom = session_cx(&t, TOM, Role::Member, 60);
    let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &tom)
        .await
        .unwrap();
    let grant = identity
        .agent_grants()
        .issue(
            &mut tx,
            &tom,
            wrapt_identity::NewAgentGrant {
                tools: None,
                on_behalf_of: TOM,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: serde_json::json!({}),
                binding: wrapt_identity::Binding::Sandbox,
                sandbox_id: Some("sb-fictional-audit-1".to_owned()),
                expires_at: wrapt_core::time::Timestamp::from_jiff(
                    t.clock
                        .now()
                        .as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(3600))
                        .unwrap(),
                ),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    let token = identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap();
    identity
        .agent_grants()
        .revoke(&tom, grant.id, "thread_stopped")
        .await
        .unwrap();

    let issued = entries(&t, "agent.grant_issued").await;
    assert_eq!(issued.len(), 1);
    assert!(is_security_success(&issued[0]));
    assert_eq!(issued[0].actor_user_id, TOM.as_uuid());
    assert_eq!(issued[0].details["subject"], "TH-1");
    let minted = entries(&t, "agent.token_issued").await;
    assert_eq!(minted.len(), 1);
    assert_eq!(minted[0].actor_type(), "system");
    assert!(
        !minted[0].details.to_string().contains(&token.token),
        "the token reached the audit trail"
    );
    let revoked = entries(&t, "agent.grant_revoked").await;
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].actor_user_id, TOM.as_uuid());
    assert_eq!(revoked[0].details["reason"], "thread_stopped");
    assert_eq!(total(&t).await, 3);
}

const PROSE_REASON_TAIL: &str =
    "see ops@company.example and https://wiki.company.example/incident/42";

fn long_reason() -> String {
    let mut reason = String::from("Suspected leak, details: ");
    while reason.chars().count() < 900 - PROSE_REASON_TAIL.len() {
        reason.push_str("lorem ipsum ");
    }
    reason.push_str(PROSE_REASON_TAIL);
    assert!(reason.chars().count() > 800 && reason.chars().count() <= 1000);
    reason
}

async fn issue_grant(t: &TestApp, sandbox: &str) -> wrapt_identity::AgentGrant {
    let tom = session_cx(t, TOM, Role::Member, 60);
    let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_identity::SCHEMA, &tom)
        .await
        .unwrap();
    let grant = t
        .app
        .platform
        .identity
        .agent_grants()
        .issue(
            &mut tx,
            &tom,
            wrapt_identity::NewAgentGrant {
                tools: None,
                on_behalf_of: TOM,
                subject: "TH-1".parse().unwrap(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                resource_limit: None,
                toolsets: vec!["core".to_owned()],
                policies: serde_json::json!({}),
                binding: wrapt_identity::Binding::Sandbox,
                sandbox_id: Some(sandbox.to_owned()),
                expires_at: wrapt_core::time::Timestamp::from_jiff(
                    t.clock
                        .now()
                        .as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(3600))
                        .unwrap(),
                ),
                project_id: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    grant
}

fn assert_no_prose(e: &Entry, reason: &str) {
    let text = e.details.to_string();
    assert!(!text.contains("ops@company.example"), "{text}");
    assert!(!text.contains("https://"), "{text}");
    assert!(e.details.get("reason").is_none(), "{text}");
    assert_eq!(e.details["reason_chars"], reason.chars().count());
    assert_eq!(e.details["reason_sha256_128"].as_str().unwrap().len(), 32);
}

#[tokio::test]
async fn a_long_prose_reason_never_blocks_a_grant_revocation() {
    let t = seeded().await;
    let grant = issue_grant(&t, "sb-fictional-audit-2").await;
    let before = total(&t).await;
    let tom = session_cx(&t, TOM, Role::Member, 60);
    let reason = long_reason();
    t.app
        .platform
        .identity
        .agent_grants()
        .revoke(&tom, grant.id, &reason)
        .await
        .expect("the audit gate must not roll the revocation back");
    let revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM identity.agent_grant WHERE id = $1")
            .bind(grant.id.as_uuid())
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(revoked, "the grant is revoked");
    let rows = entries(&t, "agent.grant_revoked").await;
    assert_eq!(rows.len(), 1);
    assert_no_prose(&rows[0], &reason);
    assert_eq!(total(&t).await, before + 1);
}

#[tokio::test]
async fn a_long_prose_reason_never_blocks_a_freeze_or_an_unfreeze() {
    let t = seeded().await;
    let maya = session_cx(&t, MAYA, Role::Admin, 60);
    let reason = long_reason();
    let agents = t.app.platform.identity.agent_grants();
    let frozen = agents
        .freeze(&maya, &reason)
        .await
        .expect("the audit gate must not roll the freeze back");
    assert!(frozen.frozen, "the freeze took effect");
    let rows = entries(&t, "agents.frozen").await;
    assert_eq!(rows.len(), 1);
    assert_no_prose(&rows[0], &reason);
    let thawed = agents.unfreeze(&maya, &reason).await.unwrap();
    assert!(!thawed.frozen);
    let rows = entries(&t, "agents.unfrozen").await;
    assert_eq!(rows.len(), 1);
    assert_no_prose(&rows[0], &reason);
}

#[tokio::test]
async fn a_code_like_reason_is_kept_verbatim() {
    let t = seeded().await;
    let maya = session_cx(&t, MAYA, Role::Admin, 60);
    t.app
        .platform
        .identity
        .agent_grants()
        .freeze(&maya, "incident-2026.10_a")
        .await
        .unwrap();
    let rows = entries(&t, "agents.frozen").await;
    assert_eq!(rows[0].details["reason"], "incident-2026.10_a");
    assert!(rows[0].details.get("reason_sha256_128").is_none());
}
