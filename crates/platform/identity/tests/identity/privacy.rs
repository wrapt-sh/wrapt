//! The identity privacy functions (SV7 G4): `user_by_email`, find, export and erase (plan D11).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, ZOE, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_core::privacy::{Done, DoneKind, PrivacyFailure};
use wrapt_identity::{CreatePat, SignInMethod, StartSession};

const TOM_EMAIL: &str = "tom@wrapt.example";

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn redact(s: &str) -> Option<String> {
    s.contains(TOM_EMAIL)
        .then(|| s.replace(TOM_EMAIL, "[erased]"))
}

fn patterns() -> Vec<String> {
    vec![format!("%{TOM_EMAIL}%")]
}

fn count_of(done: &[Done], store: &str, kind: DoneKind) -> u64 {
    done.iter()
        .filter(|d| d.store == store && d.kind == kind)
        .map(|d| d.count)
        .sum()
}

/// Tom with a session (IP and agent), a PAT, a group membership, a CLI login and a grant whose
/// reason names him.
async fn give_tom_data(f: &Fixture) -> Uuid {
    let session = f
        .identity
        .start_session(StartSession {
            user_id: TOM,
            method: SignInMethod::Dev,
            auth_time: None,
            presented: None,
            ip: Some("203.0.113.9".parse().unwrap()),
            user_agent: Some("Fictional Browser/1.0"),
            provider_id: None,
        })
        .await
        .unwrap();
    f.identity
        .tokens()
        .create(
            &member_cx(f, TOM),
            CreatePat {
                name: "laptop".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let admin = f.test.admin();
    sqlx::query("UPDATE identity.pat SET last_used_ip = '203.0.113.9' WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .execute(admin)
        .await
        .unwrap();
    let group = Uuid::now_v7();
    sqlx::query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Engineering', 'local')")
        .bind(group)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("INSERT INTO identity.group_member (group_id, user_id) VALUES ($1, $2)")
        .bind(group)
        .bind(TOM.as_uuid())
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO identity.cli_login (code_hash, user_id, session_id, code_challenge, redirect_uri, created_at, expires_at)
         VALUES ('\\x01', $1, $2, 'c', 'http://127.0.0.1:1/cb', now(), now() + interval '1 hour')",
    )
    .bind(TOM.as_uuid())
    .bind(session.info.id)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO identity.desktop_login (code_hash, user_id, session_id, code_challenge, binding_hash, redirect_uri, purpose, return_path, sign_in_method, created_at, expires_at)
         VALUES ('\\x02', $1, $2, 'c', 'b', 'workplace://auth', 'sign_in', '/', 'dev', now(), now() + interval '1 hour')",
    )
    .bind(TOM.as_uuid())
    .bind(session.info.id)
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
         VALUES ($1, 'user', $2, 'revenue', 'Asked for by tom@wrapt.example for the audit', $3, now())",
    )
    .bind(Uuid::now_v7())
    .bind(MAYA.as_uuid())
    .bind(MAYA.as_uuid())
    .execute(admin)
    .await
    .unwrap();
    session.info.id
}

#[tokio::test]
async fn user_by_email_finds_a_user_in_any_case() {
    let f = seeded().await;
    let u = f
        .identity
        .user_by_email("  Tom@Wrapt.Example ")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(u.id, TOM);
    assert!(
        f.identity
            .user_by_email("nobody@wrapt.example")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn erase_pseudonymizes_the_user_and_cleans_connected_rows() {
    let f = seeded().await;
    let session = give_tom_data(&f).await;
    let ids = [TOM.as_uuid()];

    let found = f.identity.privacy_find(&ids, &[]).await.unwrap();
    for store in [
        "identity.user",
        "identity.session",
        "identity.pat",
        "identity.group_member",
        "identity.cli_login",
        "identity.desktop_login",
    ] {
        assert!(
            found.iter().any(|x| x.store == store && x.count == 1),
            "{store}"
        );
    }

    let done = f
        .identity
        .privacy_erase(&ids, &[], &patterns(), &redact)
        .await
        .unwrap();
    assert_eq!(count_of(&done, "identity.user", DoneKind::Pseudonymized), 1);
    assert_eq!(count_of(&done, "identity.cli_login", DoneKind::Deleted), 1);
    assert_eq!(
        count_of(&done, "identity.desktop_login", DoneKind::Deleted),
        1
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.desktop_login")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(
        count_of(&done, "identity.group_member", DoneKind::Deleted),
        1
    );
    assert_eq!(count_of(&done, "identity.grant", DoneKind::Redacted), 1);

    let admin = f.test.admin();
    let (email, name, handle, status, avatar, sub, login): (String, String, String, String, Option<String>, Option<String>, bool) =
        sqlx::query_as("SELECT email, display_name, handle, status, avatar_url, google_sub, last_login_at IS NOT NULL FROM identity.\"user\" WHERE id = $1")
            .bind(TOM.as_uuid()).fetch_one(admin).await.unwrap_or_else(|_| panic!("row"));
    assert_eq!(email, format!("erased+{}@erased.invalid", TOM.as_uuid()));
    assert_eq!(name, "Former member");
    assert!(
        handle.starts_with("@erased-") && handle.len() == 20,
        "{handle}"
    );
    assert_eq!(status, "deactivated");
    assert!(avatar.is_none() && sub.is_none() && !login);

    let (revoked, ip, agent): (bool, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT revoked_at IS NOT NULL, host(ip), user_agent FROM identity.session WHERE id = $1",
    )
    .bind(session)
    .fetch_one(admin)
    .await
    .unwrap();
    assert!(revoked && ip.is_none() && agent.is_none());
    let (pat_name, pat_ip, pat_revoked): (String, Option<String>, bool) = sqlx::query_as(
        "SELECT name, host(last_used_ip), revoked_at IS NOT NULL FROM identity.pat WHERE user_id = $1",
    )
    .bind(TOM.as_uuid())
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(pat_name, "erased");
    assert!(pat_ip.is_none() && pat_revoked);
    let reason: String = sqlx::query_scalar("SELECT reason FROM identity.\"grant\" LIMIT 1")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(reason, "Asked for by [erased] for the audit");

    // Idempotent: nothing left to change.
    let again = f
        .identity
        .privacy_erase(&ids, &[], &patterns(), &redact)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0, "{again:?}");
}

#[tokio::test]
async fn two_erased_users_keep_unique_emails_and_handles() {
    let f = seeded().await;
    sqlx::query("UPDATE identity.\"user\" SET role = 'member' WHERE id = $1")
        .bind(ZOE.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity
        .privacy_erase(&[TOM.as_uuid(), ZOE.as_uuid()], &[], &[], &redact)
        .await
        .unwrap();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT email, handle FROM identity.\"user\" WHERE display_name = 'Former member'",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].0, rows[1].0);
    assert_ne!(rows[0].1, rows[1].1);
}

#[tokio::test]
async fn erase_refuses_the_system_user_and_the_last_active_admin() {
    let f = seeded().await;
    let e = f
        .identity
        .privacy_erase(&[SYSTEM_USER_ID.as_uuid()], &[], &[], &redact)
        .await
        .unwrap_err();
    assert!(matches!(e, PrivacyFailure::Invalid(_)), "{e:?}");

    sqlx::query("UPDATE identity.\"user\" SET role = 'member' WHERE id = $1")
        .bind(ZOE.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let e = f
        .identity
        .privacy_erase(&[MAYA.as_uuid()], &[], &[], &redact)
        .await
        .unwrap_err();
    assert_eq!(e, PrivacyFailure::Invalid("last active admin".to_owned()));
    let status: String = sqlx::query_scalar("SELECT status FROM identity.\"user\" WHERE id = $1")
        .bind(MAYA.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
}

#[tokio::test]
async fn erase_finds_users_by_email_and_export_never_holds_hashes() {
    let f = seeded().await;
    give_tom_data(&f).await;
    let emails = [TOM_EMAIL.to_owned()];
    let sections = f.identity.privacy_export(&[], &emails).await.unwrap();
    let stores: Vec<_> = sections.iter().map(|s| s.store).collect();
    for store in [
        "identity.user",
        "identity.session",
        "identity.pat",
        "identity.group_member",
        "identity.desktop_login",
    ] {
        assert!(stores.contains(&store), "{store}: {stores:?}");
    }
    let text = sections
        .iter()
        .flat_map(|s| s.rows.iter().map(|r| r.data.to_string()))
        .collect::<String>();
    assert!(!text.contains("token_hash") && !text.contains("id_hash"));
    assert!(
        !text.contains("code_hash")
            && !text.contains("ticket_hash")
            && !text.contains("binding_hash")
            && !text.contains("code_challenge")
    );
    assert!(
        sections
            .iter()
            .all(|s| s.rows.iter().all(|r| r.access.is_none()))
    );

    f.identity
        .privacy_erase(&[], &emails, &[], &redact)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM identity.\"user\" WHERE id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "deactivated");
}

fn invites(
    f: &Fixture,
    emails: &[&str],
) -> impl std::future::Future<Output = Vec<wrapt_identity::IssuedInvite>> {
    let identity = f.identity.clone();
    let cx = support::admin_cx(f, MAYA, 60);
    let emails: Vec<String> = emails.iter().map(|e| (*e).to_owned()).collect();
    async move {
        identity
            .create_invites(
                &cx,
                wrapt_identity::CreateInvites {
                    emails,
                    role: wrapt_core::principal::Role::Member,
                    delivery: wrapt_identity::InviteDelivery::Link,
                },
            )
            .await
            .unwrap()
            .into_iter()
            .filter_map(|o| o.issued)
            .collect()
    }
}

#[tokio::test]
async fn erase_pseudonymizes_a_redeemed_invite_and_deletes_unredeemed_ones_of_the_subject() {
    let f = seeded().await;
    // Tom's redeemed invite (he joined by invite), and an open one for an address that has no user.
    let made = invites(&f, &["joiner@wrapt.example", "nouser@wrapt.example"]).await;
    f.identity.redeem_invite(&made[0].token, TOM).await.unwrap();
    sqlx::query("UPDATE identity.invite SET email = $1 WHERE id = $2")
        .bind(TOM_EMAIL)
        .bind(made[0].invite.id)
        .execute(f.test.admin())
        .await
        .unwrap();

    let found = f
        .identity
        .privacy_find(&[TOM.as_uuid()], &[])
        .await
        .unwrap();
    assert!(
        found
            .iter()
            .any(|x| x.store == "identity.invite" && x.count == 1)
    );
    let exported = f
        .identity
        .privacy_export(&[], &["nouser@wrapt.example".to_owned()])
        .await
        .unwrap();
    assert!(
        exported
            .iter()
            .any(|s| s.store == "identity.invite" && s.rows.len() == 1)
    );
    let text = exported
        .iter()
        .flat_map(|s| s.rows.iter().map(|r| r.data.to_string()))
        .collect::<String>();
    assert!(!text.contains("token"));

    let done = f
        .identity
        .privacy_erase(
            &[TOM.as_uuid()],
            &["nouser@wrapt.example".to_owned()],
            &[],
            &redact,
        )
        .await
        .unwrap();
    assert_eq!(
        count_of(&done, "identity.invite", DoneKind::Pseudonymized),
        1
    );
    assert_eq!(count_of(&done, "identity.invite", DoneKind::Deleted), 1);
    let rows: Vec<(String, bool)> =
        sqlx::query_as("SELECT email, redeemed_at IS NOT NULL FROM identity.invite ORDER BY email")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [(format!("erased+{}@erased.invalid", TOM.as_uuid()), true)]
    );
    // Idempotent.
    let again = f
        .identity
        .privacy_erase(
            &[TOM.as_uuid()],
            &["nouser@wrapt.example".to_owned()],
            &[],
            &redact,
        )
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0, "{again:?}");
}

#[tokio::test]
async fn the_invite_sweeper_rule_deletes_unredeemed_invites_30_days_after_closing() {
    let f = seeded().await;
    let cx = support::admin_cx(&f, MAYA, 60);
    let made = invites(
        &f,
        &[
            "old@wrapt.example",
            "revoked@wrapt.example",
            "kept@wrapt.example",
            "joined@wrapt.example",
        ],
    )
    .await;
    f.identity
        .revoke_invite(&cx, made[1].invite.id)
        .await
        .unwrap();
    f.identity.redeem_invite(&made[3].token, TOM).await.unwrap();
    // 32 days: the expired one and the revoked one are past the cutoff of 30 days after closing.
    support::advance(&f, 32 * 86_400);
    let fresh = invites(&f, &["fresh@wrapt.example"]).await;
    let _ = (made.get(2), &fresh);
    let now = wrapt_core::time::Clock::now(&*f.clock);
    let cutoff = wrapt_core::time::Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(30 * 86_400))
            .unwrap(),
    );
    let n = f.identity.privacy_expire_invites(cutoff).await.unwrap();
    // old (expired at +24h, before the cutoff of +2 days), revoked (revoked at 0),
    // kept (same as old); redeemed stays; fresh stays.
    assert_eq!(n, 3);
    let left: Vec<String> = sqlx::query_scalar("SELECT email FROM identity.invite ORDER BY email")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, ["fresh@wrapt.example", "joined@wrapt.example"]);
    assert_eq!(f.identity.privacy_expire_invites(cutoff).await.unwrap(), 0);
}

/// Tom is linked to a generic OIDC provider (OS6b): `identity.user_identity` is found, exported and
/// erased with him. The user row is pseudonymized, not deleted, so the cascade alone proves nothing.
#[tokio::test]
async fn user_identity_is_found_exported_and_erased_with_the_person() {
    let f = seeded().await;
    let provider = f
        .identity
        .create_auth_provider(
            &support::admin_cx(&f, MAYA, 60),
            wrapt_identity::NewAuthProvider::oidc(
                "acme",
                "Acme",
                "https://idp.example",
                "client-1",
            ),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    for (user, subject) in [(TOM, "subject-of-tom"), (MAYA, "subject-of-maya")] {
        sqlx::query(
            "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
             VALUES ($1, $2, $3, now(), now())",
        )
        .bind(provider)
        .bind(subject)
        .bind(user.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let ids = [TOM.as_uuid()];

    let found = f.identity.privacy_find(&ids, &[]).await.unwrap();
    assert!(
        found
            .iter()
            .any(|x| x.store == "identity.user_identity" && x.count == 1),
        "{found:?}"
    );

    let sections = f.identity.privacy_export(&ids, &[]).await.unwrap();
    let section = sections
        .iter()
        .find(|s| s.store == "identity.user_identity")
        .expect("an exported section");
    assert_eq!(section.rows.len(), 1);
    let text = section.rows[0].data.to_string();
    assert!(
        text.contains("subject-of-tom") && text.contains("acme"),
        "{text}"
    );
    assert!(!text.contains("subject-of-maya"));

    let done = f
        .identity
        .privacy_erase(&ids, &[], &[], &redact)
        .await
        .unwrap();
    assert_eq!(
        count_of(&done, "identity.user_identity", DoneKind::Deleted),
        1
    );
    let left: Vec<String> =
        sqlx::query_scalar("SELECT subject FROM identity.user_identity ORDER BY subject")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(left, ["subject-of-maya"], "only Tom's link went");
    // The user row survives, pseudonymized.
    let status: String = sqlx::query_scalar("SELECT status FROM identity.\"user\" WHERE id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "deactivated");
    // Idempotent.
    let again = f
        .identity
        .privacy_erase(&ids, &[], &[], &redact)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0, "{again:?}");
}

#[tokio::test]
async fn passkeys_and_challenges_are_found_exported_without_keys_and_erased_with_the_person() {
    let f = support::passkey::env().await;
    f.sink.take();
    let mut va =
        support::virtual_authenticator::VirtualAuthenticator::new(support::passkey::ORIGIN);
    support::passkey::register(&f, TOM, &mut va).await;
    support::passkey::register(
        &f,
        MAYA,
        &mut support::virtual_authenticator::VirtualAuthenticator::new(support::passkey::ORIGIN),
    )
    .await;
    // A live challenge of Tom's (a registration that was started and never finished).
    f.identity
        .passkeys()
        .start_registration(&member_cx(&f, TOM), None)
        .await
        .unwrap();
    let credential_id: Vec<u8> =
        sqlx::query_scalar("SELECT credential_id FROM identity.passkey WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let ids = [TOM.as_uuid()];

    let found = f.identity.privacy_find(&ids, &[]).await.unwrap();
    for store in ["identity.passkey", "identity.passkey_challenge"] {
        assert!(
            found.iter().any(|x| x.store == store && x.count == 1),
            "{store}: {found:?}"
        );
    }

    let sections = f.identity.privacy_export(&ids, &[]).await.unwrap();
    let section = sections
        .iter()
        .find(|s| s.store == "identity.passkey")
        .expect("an exported section");
    assert_eq!(section.rows.len(), 1);
    let object = section.rows[0].data.as_object().unwrap();
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["created_at", "last_used_at", "name"], "{object:?}");
    let text = section.rows[0].data.to_string();
    let hex: String = credential_id.iter().map(|b| format!("{b:02x}")).collect();
    assert!(!text.contains(&hex), "the credential id is never exported");
    assert!(
        sections
            .iter()
            .all(|s| s.store != "identity.passkey_challenge"),
        "a ceremony state is not exported"
    );

    let done = f
        .identity
        .privacy_erase(&ids, &[], &[], &redact)
        .await
        .unwrap();
    assert_eq!(count_of(&done, "identity.passkey", DoneKind::Deleted), 1);
    assert_eq!(
        count_of(&done, "identity.passkey_challenge", DoneKind::Deleted),
        1
    );
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT user_id FROM identity.passkey")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [MAYA.as_uuid()], "only Tom's passkey went");
    let challenges: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(challenges, 0);
    // Idempotent.
    let again = f
        .identity
        .privacy_erase(&ids, &[], &[], &redact)
        .await
        .unwrap();
    assert_eq!(again.iter().map(|d| d.count).sum::<u64>(), 0, "{again:?}");
}
