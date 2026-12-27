//! Single-user mode (plan 2026-12-17-admin-menu-groups D4 and D5): the `local` preset, a loopback
//! public origin and exactly one active person. The one person holds every data class through
//! permanent `single_user` grants that the system writes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{Row as _, query};
use support::{Fixture, ZOE, admin_cx, another, base_config, fixture, seeds};
use url::Url;
use uuid::Uuid;
use wrapt_core::Clock as _;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, PrincipalKind, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{IdentityEvent, InstancePreset};

fn request_ctx() -> SessionRequest<'static> {
    SessionRequest {
        presented: None,
        ip: None,
        user_agent: None,
    }
}

/// The local owner, as "Just me, on this computer" creates it (the caller proved the request local).
async fn create_owner(f: &Fixture) -> UserId {
    f.identity
        .instance()
        .create_local_owner(&request_ctx())
        .await
        .unwrap()
        .user_id
}

/// One active grant to a person: its class, reason, grantor and expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    class: String,
    reason: String,
    granted_by: Uuid,
    expires_at: Option<Timestamp>,
}

async fn active_grants(f: &Fixture, user: UserId) -> Vec<Held> {
    query(
        "SELECT data_class, reason, granted_by, expires_at FROM identity.\"grant\" \
         WHERE principal_kind = 'user' AND principal_id = $1 AND revoked_at IS NULL \
         ORDER BY data_class",
    )
    .bind(user.as_uuid())
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| Held {
        class: r.get("data_class"),
        reason: r.get("reason"),
        granted_by: r.get("granted_by"),
        expires_at: r.get("expires_at"),
    })
    .collect()
}

async fn all_grant_rows(f: &Fixture) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.\"grant\"")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// Forgets every grant, as on an instance from before this change.
async fn drop_grants(f: &Fixture) {
    query("DELETE FROM identity.\"grant\"")
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn set_preset_row(f: &Fixture, preset: Option<&str>) {
    query("UPDATE identity.instance SET preset = $1")
        .bind(preset)
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn granted_events(f: &Fixture) -> Vec<IdentityEvent> {
    f.sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::DataClassGranted { .. }))
        .collect()
}

fn revoked_events(f: &Fixture) -> Vec<IdentityEvent> {
    f.sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::DataClassRevoked { .. }))
        .collect()
}

async fn classes_of(f: &Fixture, user: UserId) -> DataClassSet {
    f.identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .unwrap()
        .expect("an active person")
        .data_classes
}

fn every_builtin() -> Vec<String> {
    let mut v: Vec<String> = DataClass::ALL
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    v.sort();
    v
}

fn permanent_single_user(class: &str) -> Held {
    Held {
        class: class.to_owned(),
        reason: "single_user".to_owned(),
        granted_by: SYSTEM_USER_ID.as_uuid(),
        expires_at: None,
    }
}

// --- S1 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn creating_the_local_owner_grants_every_class() {
    let f = fixture().await;
    let owner = create_owner(&f).await;

    let held = active_grants(&f, owner).await;
    let expected: Vec<Held> = every_builtin()
        .iter()
        .map(|c| permanent_single_user(c))
        .collect();
    assert_eq!(held, expected);

    let events = granted_events(&f);
    assert_eq!(events.len(), DataClass::ALL.len(), "{events:?}");
    for e in &events {
        let IdentityEvent::DataClassGranted {
            principal_id,
            granted_by,
            reason,
            ..
        } = e
        else {
            unreachable!()
        };
        assert_eq!(*principal_id, owner.as_uuid());
        assert_eq!(*granted_by, SYSTEM_USER_ID);
        assert_eq!(reason, "single_user");
    }
    assert_eq!(classes_of(&f, owner).await, DataClassSet::ALL);
    assert_eq!(
        f.identity.instance().single_user().await.unwrap(),
        Some(owner)
    );
}

// --- S2 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn start_up_fills_missing_grants_once() {
    let f = fixture().await;
    let owner = create_owner(&f).await;
    query("DELETE FROM identity.\"grant\" WHERE data_class <> 'revenue'")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.sink.take();

    let written = f
        .identity
        .instance()
        .ensure_single_user_grants()
        .await
        .unwrap();
    assert_eq!(written, 4);
    assert_eq!(
        active_grants(&f, owner)
            .await
            .into_iter()
            .map(|h| h.class)
            .collect::<Vec<_>>(),
        every_builtin()
    );
    assert_eq!(granted_events(&f).len(), 4);
    assert_eq!(classes_of(&f, owner).await, DataClassSet::ALL);

    // Once more: nothing to do, nothing written, nothing recorded.
    f.sink.take();
    let rows = all_grant_rows(&f).await;
    let written = f
        .identity
        .instance()
        .ensure_single_user_grants()
        .await
        .unwrap();
    assert_eq!(written, 0);
    assert_eq!(all_grant_rows(&f).await, rows);
    assert!(f.sink.events().is_empty(), "{:?}", f.sink.events());
}

// --- S2b -------------------------------------------------------------------------------

#[tokio::test]
async fn an_expiring_grant_is_replaced_by_a_permanent_one() {
    let f = fixture().await;
    let owner = create_owner(&f).await;
    query("DELETE FROM identity.\"grant\" WHERE data_class = 'crm.pii'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let now = f.clock.now();
    let tomorrow = Timestamp::from_jiff(
        now.as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(24))
            .unwrap(),
    );
    let expiring = Uuid::now_v7();
    query(
        "INSERT INTO identity.\"grant\" \
             (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at, expires_at) \
         VALUES ($1, 'user', $2, 'crm.pii', 'until the audit ends', $2, $3, $4)",
    )
    .bind(expiring)
    .bind(owner.as_uuid())
    .bind(now)
    .bind(tomorrow)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.sink.take();

    let written = f
        .identity
        .instance()
        .ensure_single_user_grants()
        .await
        .unwrap();
    assert_eq!(written, 1);

    // The expiring grant is revoked by the system and kept as history.
    let old = query("SELECT revoked_at IS NOT NULL AS revoked, revoked_by FROM identity.\"grant\" WHERE id = $1")
        .bind(expiring)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(old.get::<bool, _>("revoked"));
    assert_eq!(
        old.get::<Option<Uuid>, _>("revoked_by"),
        Some(SYSTEM_USER_ID.as_uuid())
    );
    let revoked = revoked_events(&f);
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    let IdentityEvent::DataClassRevoked {
        grant_id,
        revoked_by,
        ..
    } = &revoked[0]
    else {
        unreachable!()
    };
    assert_eq!(*grant_id, expiring);
    assert_eq!(*revoked_by, SYSTEM_USER_ID);

    // A permanent single_user grant took its place.
    let held = active_grants(&f, owner).await;
    assert!(held.contains(&permanent_single_user("crm.pii")), "{held:?}");
    assert_eq!(held.len(), DataClass::ALL.len(), "{held:?}");

    // Two days on, past the old expiry, the class is still held.
    f.clock.advance(jiff::SignedDuration::from_hours(48));
    assert!(classes_of(&f, owner).await.contains(DataClass::CrmPii));
}

// --- S3 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_second_person_means_no_grants() {
    let f = fixture().await;
    create_owner(&f).await;
    f.identity.seed_users(&seeds()[..1]).await.unwrap();
    drop_grants(&f).await;

    assert_eq!(f.identity.instance().single_user().await.unwrap(), None);
    let written = f
        .identity
        .instance()
        .ensure_single_user_grants()
        .await
        .unwrap();
    assert_eq!(written, 0);
    assert_eq!(all_grant_rows(&f).await, 0);
}

// --- S4 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_server_origin_means_no_grants() {
    let f = fixture().await;
    let owner = create_owner(&f).await;
    drop_grants(&f).await;

    // The same database behind a server's public origin, as after a move.
    let mut config = base_config();
    config.public_origin = Url::parse("https://wrapt.example").unwrap();
    let (server, _sink) = another(&f, config);
    assert_eq!(server.instance().single_user().await.unwrap(), None);
    assert_eq!(
        server.instance().ensure_single_user_grants().await.unwrap(),
        0
    );
    assert_eq!(all_grant_rows(&f).await, 0);

    // On this computer, the same instance is single-user.
    assert_eq!(
        f.identity.instance().single_user().await.unwrap(),
        Some(owner)
    );
}

// --- S5 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_team_preset_on_loopback_is_not_single_user() {
    let f = fixture().await;
    create_owner(&f).await;
    drop_grants(&f).await;
    for preset in [Some("company"), Some("personal"), None] {
        set_preset_row(&f, preset).await;
        assert_eq!(
            f.identity.instance().single_user().await.unwrap(),
            None,
            "{preset:?}"
        );
        assert_eq!(
            f.identity
                .instance()
                .ensure_single_user_grants()
                .await
                .unwrap(),
            0,
            "{preset:?}"
        );
    }
    assert_eq!(all_grant_rows(&f).await, 0);
}

// --- S8 ------------------------------------------------------------------------------------------

#[tokio::test]
async fn set_preset_local_grants_every_class() {
    let f = fixture().await;
    // A first admin, alone, while setup is still pending.
    let zoe: Vec<_> = seeds().into_iter().filter(|s| s.id == ZOE).collect();
    f.identity.seed_users(&zoe).await.unwrap();
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let cx = admin_cx(&f, ZOE, 10);

    f.identity
        .instance()
        .set_preset(&cx, InstancePreset::Company)
        .await
        .unwrap();
    assert_eq!(all_grant_rows(&f).await, 0, "a team preset grants nothing");

    f.identity
        .instance()
        .set_preset(&cx, InstancePreset::Local)
        .await
        .unwrap();
    assert_eq!(
        active_grants(&f, ZOE)
            .await
            .into_iter()
            .map(|h| h.class)
            .collect::<Vec<_>>(),
        every_builtin()
    );
    assert_eq!(classes_of(&f, ZOE).await, DataClassSet::ALL);
}
