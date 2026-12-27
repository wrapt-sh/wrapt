//! Identity's `identity.*` domain events through the composition root's sink (plan D15, K9.3):
//! every row of the mapping table writes exactly one outbox row with the right type, subject and
//! ACL, in identity's own transaction, attributed like its audit row, with nothing but ids and
//! codes in the payload. Needs `WRAPT_TEST_DATABASE_URL`.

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
use wrapt_core::principal::{DataClass, Role, SYSTEM_USER_ID};
use wrapt_core::time::Clock as _;
use wrapt_identity::{
    CreatePat, GrantTarget, IdentityError, SignInMethod, StartSession, UserStatus,
    VerifiedGoogleIdentity,
};
use wrapt_testkit::TestDb;

const GROUP: Uuid = Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_9001);

#[derive(Debug)]
struct Event {
    event_type: String,
    module: String,
    subject_ref: String,
    actor: Value,
    acl: Value,
    payload: Value,
}

async fn events(t: &TestApp, event_type: &str) -> Vec<Event> {
    sqlx::query(
        "SELECT type, module, subject_ref, actor, acl, payload FROM events.outbox \
         WHERE type = $1 ORDER BY occurred_at, id",
    )
    .bind(event_type)
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| Event {
        event_type: r.get("type"),
        module: r.get("module"),
        subject_ref: r.get("subject_ref"),
        actor: r.get("actor"),
        acl: r.get("acl"),
        payload: r.get("payload"),
    })
    .collect()
}

async fn identity_event_count(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type LIKE 'identity.%'")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn audit_actor(t: &TestApp, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT actor FROM audit.entry WHERE action = $1 ORDER BY occurred_at, id")
        .bind(action)
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// Seeds Maya and Tom, then forgets the provisioning events.
async fn seeded() -> TestApp {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    t
}

fn restricted_to(e: &Event, principals: &[Uuid]) {
    assert_eq!(e.acl["visibility"], "restricted", "{e:?}");
    let got: Vec<Uuid> = e.acl["principals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(got, principals, "{e:?}");
}

fn only(mut list: Vec<Event>) -> Event {
    assert_eq!(list.len(), 1, "{list:?}");
    let e = list.remove(0);
    assert_eq!(e.module, "identity");
    assert!(e.event_type.starts_with("identity."), "{e:?}");
    e
}

fn cookie_headers(set_cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let pair = set_cookie.split(';').next().unwrap();
    headers.insert(http::header::COOKIE, HeaderValue::from_str(pair).unwrap());
    headers
}

#[tokio::test]
async fn provisioning_a_user_emits_one_event_restricted_to_them() {
    let t = seeded().await;
    let rows = events(&t, "identity.user.provisioned").await;
    assert_eq!(rows.len(), 2, "Maya and Tom");
    let tom = rows
        .iter()
        .find(|e| e.subject_ref == format!("user:{TOM}"))
        .expect("Tom's event");
    assert_eq!(tom.module, "identity");
    assert_eq!(tom.payload["role"], "member");
    assert_eq!(tom.payload["user_id"], TOM.to_string());
    restricted_to(tom, &[TOM.as_uuid()]);
}

#[tokio::test]
async fn a_role_change_emits_one_event_naming_the_admin() {
    let t = seeded().await;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    t.app
        .platform
        .identity
        .set_role(&admin, TOM, Role::Admin)
        .await
        .unwrap();
    let e = only(events(&t, "identity.user.role_changed").await);
    assert_eq!(e.subject_ref, format!("user:{TOM}"));
    assert_eq!(e.payload["from"], "member");
    assert_eq!(e.payload["to"], "admin");
    assert_eq!(e.payload["by"], MAYA.to_string());
    restricted_to(&e, &[TOM.as_uuid()]);
    assert_eq!(
        e.actor,
        audit_actor(&t, "user.role_changed").await[0],
        "the event and the audit row name the same actor"
    );
    assert_eq!(e.actor["user_id"], MAYA.to_string());
}

#[tokio::test]
async fn deactivating_and_reactivating_emit_their_events_and_revoke_events() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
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

    let off = only(events(&t, "identity.user.deactivated").await);
    assert_eq!(off.subject_ref, format!("user:{TOM}"));
    assert_eq!(off.payload["status"], "deactivated");
    restricted_to(&off, &[TOM.as_uuid()]);
    let sessions = events(&t, "identity.session.revoked").await;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].payload["reason"], "user_deactivated");
    assert_eq!(sessions[0].actor["user_id"], MAYA.to_string());
    let tokens = events(&t, "identity.token.revoked").await;
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].payload["reason"], "user_deactivated");

    identity
        .set_status(&admin, TOM, UserStatus::Active)
        .await
        .unwrap();
    let on = only(events(&t, "identity.user.reactivated").await);
    assert_eq!(on.subject_ref, format!("user:{TOM}"));
    restricted_to(&on, &[TOM.as_uuid()]);
    assert_eq!(events(&t, "identity.user.deactivated").await.len(), 1);
}

#[tokio::test]
async fn a_sign_out_emits_session_revoked_naming_the_user_like_its_audit_row() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let session = identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
    identity
        .sign_out(&cookie_headers(&session.set_cookie))
        .await
        .unwrap();
    let e = only(events(&t, "identity.session.revoked").await);
    assert_eq!(e.subject_ref, format!("user:{TOM}"));
    assert_eq!(e.payload["reason"], "signed_out");
    restricted_to(&e, &[TOM.as_uuid()]);
    assert_eq!(e.actor["type"], "user");
    assert_eq!(e.actor["user_id"], TOM.to_string());
    assert_eq!(e.actor, audit_actor(&t, "session.signed_out").await[0]);
}

#[tokio::test]
async fn a_session_rotation_at_sign_in_names_the_user_signing_in() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let maya = identity
        .start_session(StartSession::new(MAYA, SignInMethod::Dev))
        .await
        .unwrap();
    let presented = cookie_headers(&maya.set_cookie);
    identity
        .start_session(StartSession {
            presented: Some(&presented),
            ..StartSession::new(TOM, SignInMethod::Dev)
        })
        .await
        .unwrap();
    let e = only(events(&t, "identity.session.revoked").await);
    assert_eq!(
        e.subject_ref,
        format!("user:{MAYA}"),
        "Maya's session ended"
    );
    assert_eq!(e.payload["reason"], "rotated");
    assert_eq!(e.actor["user_id"], TOM.to_string());
    assert_eq!(e.actor, audit_actor(&t, "session.revoked").await[0]);
}

#[tokio::test]
async fn signing_in_emits_nothing() {
    let t = seeded().await;
    let before = identity_event_count(&t).await;
    t.app
        .platform
        .identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
    assert_eq!(identity_event_count(&t).await, before);
}

#[tokio::test]
async fn creating_and_revoking_a_token_each_emit_one_event_for_the_owner() {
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
    let e = only(events(&t, "identity.token.created").await);
    assert_eq!(e.subject_ref, format!("user:{TOM}"));
    assert_eq!(e.payload["token_id"], created.id.to_string());
    assert!(!e.payload.to_string().contains(&created.token));
    restricted_to(&e, &[TOM.as_uuid()]);

    identity
        .tokens()
        .revoke_mine(&cx, created.id)
        .await
        .unwrap();
    let e = only(events(&t, "identity.token.revoked").await);
    assert_eq!(e.payload["reason"], "revoked");
    restricted_to(&e, &[TOM.as_uuid()]);
}

#[tokio::test]
async fn a_user_data_class_grant_and_revocation_emit_grant_changed_for_the_user() {
    let t = seeded().await;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let grant = t
        .app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    let granted = only(events(&t, "identity.grant.changed").await);
    assert_eq!(granted.subject_ref, format!("user:{TOM}"));
    assert_eq!(granted.payload["kind"], "data_class");
    assert_eq!(granted.payload["change"], "granted");
    assert_eq!(granted.payload["principal_kind"], "user");
    assert_eq!(granted.payload["data_class"], DataClass::CrmPii.as_str());
    assert_eq!(granted.payload["grant_id"], grant.id.to_string());
    restricted_to(&granted, &[TOM.as_uuid()]);
    assert_eq!(granted.actor["user_id"], MAYA.to_string());
    assert!(!granted.payload.to_string().contains("support"));

    t.app
        .platform
        .identity
        .revoke_grant(&admin, grant.id)
        .await
        .unwrap();
    let all = events(&t, "identity.grant.changed").await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].payload["change"], "revoked");
    assert_eq!(all[1].subject_ref, format!("user:{TOM}"));
    restricted_to(&all[1], &[TOM.as_uuid()]);
}

#[tokio::test]
async fn a_group_data_class_grant_and_revocation_emit_grant_changed_for_the_group() {
    let t = seeded().await;
    sqlx::query(
        "INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Eng', 'local')",
    )
    .bind(GROUP)
    .execute(t.test.admin())
    .await
    .unwrap();
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let grant = t
        .app
        .platform
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::Group(GROUP),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    t.app
        .platform
        .identity
        .revoke_grant(&admin, grant.id)
        .await
        .unwrap();
    let all = events(&t, "identity.grant.changed").await;
    assert_eq!(all.len(), 2);
    for (e, change) in all.iter().zip(["granted", "revoked"]) {
        assert_eq!(e.subject_ref, format!("group:{GROUP}"));
        assert_eq!(e.payload["principal_kind"], "group");
        assert_eq!(e.payload["change"], change);
        restricted_to(e, &[GROUP]);
    }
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

#[tokio::test]
async fn an_agent_grant_issue_and_revoke_emit_grant_changed_and_minting_emits_nothing() {
    let t = seeded().await;
    let grant = issue_grant(&t, "sb-fictional-events-1").await;
    let issued = only(events(&t, "identity.grant.changed").await);
    assert_eq!(issued.subject_ref, format!("user:{TOM}"));
    assert_eq!(issued.payload["kind"], "agent");
    assert_eq!(issued.payload["change"], "granted");
    assert_eq!(issued.payload["grant_id"], grant.id.to_string());
    restricted_to(&issued, &[TOM.as_uuid()]);

    let before = identity_event_count(&t).await;
    let system = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .identity
        .agent_grants()
        .mint_token(&system, grant.id)
        .await
        .unwrap();
    assert_eq!(
        identity_event_count(&t).await,
        before,
        "AgentTokenIssued emits nothing"
    );

    let tom = session_cx(&t, TOM, Role::Member, 60);
    t.app
        .platform
        .identity
        .agent_grants()
        .revoke(&tom, grant.id, "thread stopped, see ops@company.example")
        .await
        .unwrap();
    let all = events(&t, "identity.grant.changed").await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].payload["change"], "revoked");
    assert!(
        !all[1].payload.to_string().contains("company.example"),
        "the caller's reason never reaches the payload"
    );
}

#[tokio::test]
async fn a_freeze_and_an_unfreeze_emit_events_nobody_may_read() {
    let t = seeded().await;
    let maya = session_cx(&t, MAYA, Role::Admin, 60);
    let agents = t.app.platform.identity.agent_grants();
    let frozen = agents.freeze(&maya, "incident").await.unwrap();
    let thawed = agents.unfreeze(&maya, "all clear").await.unwrap();
    let f = only(events(&t, "identity.agents.frozen").await);
    assert_eq!(f.subject_ref, "identity:agents");
    assert_eq!(f.payload["epoch"], frozen.epoch);
    restricted_to(&f, &[]);
    let u = only(events(&t, "identity.agents.unfrozen").await);
    assert_eq!(u.subject_ref, "identity:agents");
    assert_eq!(u.payload["epoch"], thawed.epoch);
    restricted_to(&u, &[]);
    assert_eq!(f.actor["user_id"], MAYA.to_string());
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
async fn a_bootstrap_promotion_names_the_system_like_its_audit_row() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config_with_bootstrap_admins(&test, &["maya@wrapt.example", "tom@wrapt.example"]);
    let t = build_on(test, config, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    t.app
        .platform
        .identity
        .provision_google(&google("sub-tom", "tom@wrapt.example"), None)
        .await
        .unwrap();
    let e = only(events(&t, "identity.user.role_changed").await);
    assert_eq!(e.actor["type"], "system");
    assert_eq!(e.actor["user_id"], SYSTEM_USER_ID.to_string());
    assert_eq!(e.payload["by"], SYSTEM_USER_ID.to_string());
    assert_eq!(e.actor, audit_actor(&t, "user.role_changed").await[0]);
}

#[tokio::test]
async fn no_payload_holds_an_email_or_a_name() {
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    identity.set_role(&admin, TOM, Role::Admin).await.unwrap();
    let invited = identity
        .create_invites(
            &admin,
            wrapt_identity::CreateInvites {
                emails: vec!["zoe@wrapt.example".to_owned()],
                role: Role::Member,
                delivery: wrapt_identity::InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    let hash = wrapt_identity::invite_token_hash(&invited[0].issued.as_ref().unwrap().token);
    identity
        .provision_google(&google("sub-zoe", "zoe@wrapt.example"), Some(&hash))
        .await
        .unwrap();
    let s = identity
        .start_session(StartSession::new(TOM, SignInMethod::Dev))
        .await
        .unwrap();
    identity
        .sign_out(&cookie_headers(&s.set_cookie))
        .await
        .unwrap();
    let payloads: Vec<Value> =
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type LIKE 'identity.%'")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert!(payloads.len() >= 5);
    for p in payloads {
        let text = p.to_string();
        for needle in [
            "wrapt.example",
            "@maya",
            "@tom",
            "Maya",
            "Tom Becker",
            "Fictional Person",
            "zoe",
        ] {
            assert!(!text.contains(needle), "`{needle}` in {text}");
        }
    }
}

#[tokio::test]
async fn without_insert_on_the_audit_trail_the_event_rolls_back_too() {
    let t = seeded().await;
    sqlx::raw_sql("REVOKE INSERT ON audit.entry FROM harness_identity")
        .execute(t.test.admin())
        .await
        .unwrap();
    let before = identity_event_count(&t).await;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let error = t
        .app
        .platform
        .identity
        .set_role(&admin, TOM, Role::Admin)
        .await
        .unwrap_err();
    assert!(matches!(error, IdentityError::Internal(_)), "{error}");
    assert_eq!(identity_event_count(&t).await, before);
    assert!(events(&t, "identity.user.role_changed").await.is_empty());
}

async fn audit_details(t: &TestApp, action: &str) -> Vec<Value> {
    sqlx::query_scalar("SELECT details FROM audit.entry WHERE action = $1 ORDER BY occurred_at, id")
        .bind(action)
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn invite_events_carry_the_email_hash_and_never_the_token_or_the_address() {
    use wrapt_identity::{CreateInvites, InviteDelivery};
    let t = seeded().await;
    let identity = &t.app.platform.identity;
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let create = |email: &str| CreateInvites {
        emails: vec![email.to_owned()],
        role: Role::Member,
        delivery: InviteDelivery::Link,
    };
    let first = identity
        .create_invites(&admin, create("lena@wrapt.example"))
        .await
        .unwrap()
        .remove(0)
        .issued
        .unwrap();
    let created = only(events(&t, "identity.invite.created").await);
    assert_eq!(created.subject_ref, format!("invite:{}", first.invite.id));
    assert_eq!(created.payload["invite_id"], first.invite.id.to_string());
    assert_eq!(created.payload["role"], "member");
    assert_eq!(created.payload["by"], MAYA.to_string());
    let hash = sha256_hex("lena@wrapt.example");
    assert_eq!(created.payload["email_sha256"], hash);
    restricted_to(&created, &[MAYA.as_uuid()]);
    assert_eq!(created.actor["user_id"], MAYA.to_string());
    assert_eq!(created.actor, audit_actor(&t, "invite.created").await[0]);
    let audit = audit_details(&t, "invite.created").await;
    assert_eq!(audit[0]["email_sha256_128"], hash[..32]);

    // Resend, then revoke the resent invite.
    let second = identity
        .resend_invite(&admin, first.invite.id, InviteDelivery::Link)
        .await
        .unwrap();
    let resent = only(events(&t, "identity.invite.resent").await);
    assert_eq!(resent.payload["invite_id"], second.invite.id.to_string());
    assert_eq!(resent.payload["resent_from"], first.invite.id.to_string());
    assert_eq!(resent.payload["email_sha256"], hash);
    assert_eq!(resent.actor, audit_actor(&t, "invite.resent").await[0]);
    identity
        .revoke_invite(&admin, second.invite.id)
        .await
        .unwrap();
    let revoked = only(events(&t, "identity.invite.revoked").await);
    assert_eq!(revoked.payload["reason"], "revoked");
    assert_eq!(revoked.payload["email_sha256"], hash);
    assert_eq!(
        audit_details(&t, "invite.revoked").await[0]["reason"],
        "revoked"
    );

    // Redeemed: visible to the new user and the inviter, attributed to the user.
    let third = identity
        .create_invites(&admin, create("lena@wrapt.example"))
        .await
        .unwrap()
        .remove(0)
        .issued
        .unwrap();
    identity.redeem_invite(&third.token, TOM).await.unwrap();
    let redeemed = only(events(&t, "identity.invite.redeemed").await);
    assert_eq!(redeemed.payload["user_id"], TOM.to_string());
    assert_eq!(redeemed.payload["invited_by"], MAYA.to_string());
    restricted_to(&redeemed, &[TOM.as_uuid(), MAYA.as_uuid()]);
    assert_eq!(redeemed.actor["user_id"], TOM.to_string());
    assert_eq!(redeemed.actor, audit_actor(&t, "invite.redeemed").await[0]);

    // No outbox row, audit row or log line of any invite event holds a token or the address.
    let all = sqlx::query_scalar::<_, String>(
        "SELECT payload::text || actor::text FROM events.outbox WHERE type LIKE 'identity.invite.%'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .concat();
    let audit_all = sqlx::query_scalar::<_, String>(
        "SELECT details::text FROM audit.entry WHERE action LIKE 'invite.%'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
    .concat();
    for token in [&first.token, &second.token, &third.token] {
        assert!(!all.contains(token) && !audit_all.contains(token));
    }
    assert!(!all.contains("lena@") && !audit_all.contains("lena@"));
}

#[tokio::test]
async fn finishing_onboarding_emits_one_event_for_the_user() {
    let t = seeded().await;
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    let cx = session_cx(&t, TOM, Role::Member, 60);
    assert!(t.app.platform.identity.mark_onboarded(&cx).await.unwrap());
    let e = only(events(&t, "identity.user.onboarded").await);
    assert_eq!(e.subject_ref, format!("user:{TOM}"));
    assert_eq!(e.payload["method"], "completed");
    assert_eq!(e.payload["user_id"], TOM.to_string());
    restricted_to(&e, &[TOM.as_uuid()]);
    assert_eq!(e.actor["user_id"], TOM.to_string());
    assert_eq!(e.actor, audit_actor(&t, "user.onboarded").await[0]);
    // A second call changes and emits nothing.
    assert!(!t.app.platform.identity.mark_onboarded(&cx).await.unwrap());
    assert_eq!(events(&t, "identity.user.onboarded").await.len(), 1);
}
