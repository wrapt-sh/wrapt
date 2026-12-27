//! JIT provisioning, bootstrap admins, seeds and reads (plan D7). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sqlx::{query, query_scalar};
use support::{
    Fixture, MAYA, TOM, another, base_config, big_db, build, fixture, fixture_with, google,
    invite_hash_for, provision_invited, seeds,
};
use tokio::sync::Barrier;
use wrapt_core::Clock;
use wrapt_core::principal::{Role, SYSTEM_USER_ID};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{
    FIXTURE_PEOPLE, IdentityError, IdentityEvent, Refusal, SeedUser, UserStatus,
    VerifiedGoogleIdentity,
};

async fn user_count(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"user\"")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn refusal(e: IdentityError) -> Refusal {
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    match e {
        IdentityError::SignInRefused(r) => r,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn first_sign_in_creates_an_active_member() {
    let f = fixture().await;
    let user = provision_invited(&f, &google("sub-1", "newcomer@wrapt.example"))
        .await
        .unwrap();
    assert_eq!(user.role, Role::Member);
    assert_eq!(user.status, UserStatus::Active);
    assert_eq!(user.email, "newcomer@wrapt.example");
    assert_eq!(user.handle, "@newcomer");
    assert_eq!(user.display_name, "Fictional Person");
    assert_eq!(
        user.avatar_url.as_deref(),
        Some("https://avatars.example/p.png")
    );
    assert_eq!(user.google_sub.as_deref(), Some("sub-1"));
    assert!(!user.is_system);
    assert_eq!(user.timezone, "UTC");
    assert_eq!(user.last_login_at, Some(f.clock.now()));
    assert_eq!(user.created_at, f.clock.now());
    let events = f.sink.events();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0],
        IdentityEvent::UserProvisioned {
            user_id: user.id,
            role: Role::Member
        }
    );
    assert!(
        matches!(events[1], IdentityEvent::InviteRedeemed { user_id, .. } if user_id == user.id)
    );
    // The row can be read back.
    assert_eq!(f.identity.user(user.id).await.unwrap(), Some(user));
}

#[tokio::test]
async fn a_returning_user_is_found_by_subject_and_last_login_moves() {
    let f = fixture().await;
    let first = provision_invited(&f, &google("sub-1", "newcomer@wrapt.example"))
        .await
        .unwrap();
    f.clock.advance(jiff::SignedDuration::from_secs(3600));
    let again = f
        .identity
        .provision_google(&google("sub-1", "newcomer@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(again.last_login_at, Some(f.clock.now()));
    assert_eq!(again.created_at, first.created_at);
    assert_eq!(user_count(&f).await, 2); // the system user and this one
    assert_eq!(f.sink.events().len(), 2); // the provisioning and the redemption
}

#[tokio::test]
async fn a_bootstrap_admin_is_created_as_admin() {
    let f = fixture().await;
    let user = f
        .identity
        .provision_google(&google("sub-boss", "Boss@Wrapt.Example"), None)
        .await
        .unwrap();
    assert_eq!(user.role, Role::Admin);
    assert_eq!(user.email, "boss@wrapt.example");
    assert_eq!(
        f.sink.events(),
        [IdentityEvent::UserProvisioned {
            user_id: user.id,
            role: Role::Admin
        }]
    );
}

#[tokio::test]
async fn an_existing_member_on_the_bootstrap_list_is_promoted_and_never_demoted() {
    let f = fixture().await;
    // An admin or a seed created the member before the list named them.
    f.identity
        .seed_users(&[SeedUser {
            id: TOM,
            email: "boss@wrapt.example",
            handle: "@boss",
            display_name: "Boss",
            role: Role::Member,
        }])
        .await
        .unwrap();
    f.sink.take();
    let user = f
        .identity
        .provision_google(&google("sub-boss", "boss@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(user.id, TOM);
    assert_eq!(user.role, Role::Admin);
    assert_eq!(
        f.sink.events(),
        [IdentityEvent::UserRoleChanged {
            user_id: TOM,
            from: Role::Member,
            to: Role::Admin,
            by: SYSTEM_USER_ID
        }]
    );

    // Removed from the list: still an admin, and no event.
    let mut config = base_config();
    config.bootstrap_admins.clear();
    let (identity, sink) = another(&f, config);
    let user = identity
        .provision_google(&google("sub-boss", "boss@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(user.role, Role::Admin);
    assert!(sink.events().is_empty());
}

#[tokio::test]
async fn refusals_leave_no_trace() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    let before = user_count(&f).await;

    let mut unverified = google("s1", "new1@wrapt.example");
    unverified.email_verified = false;
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&unverified, None)
                .await
                .unwrap_err()
        ),
        Refusal::EmailNotVerified
    );

    // A bootstrap admin must come from a configured Workspace domain.
    let mut foreign = google("s2", "boss@wrapt.example");
    foreign.hd = Some("elsewhere.example".to_owned());
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&foreign, None)
                .await
                .unwrap_err()
        ),
        Refusal::WrongDomain
    );

    // A consumer account has no `hd` at all, even with a matching-looking email.
    let mut no_hd = google("s3", "boss@wrapt.example");
    no_hd.hd = None;
    assert_eq!(
        refusal(f.identity.provision_google(&no_hd, None).await.unwrap_err()),
        Refusal::WrongDomain
    );

    // Nobody else gets in without an invite.
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&google("s5", "new5@wrapt.example"), None)
                .await
                .unwrap_err()
        ),
        Refusal::NotInvited
    );

    // The platform's own user cannot sign in, whatever Google says.
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&google("s4", "system@harness.example"), None)
                .await
                .unwrap_err()
        ),
        Refusal::SystemUser
    );

    // Another Google account holds this email.
    f.identity
        .provision_google(&google("sub-tom", "tom@wrapt.example"), None)
        .await
        .unwrap();
    f.sink.take();
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&google("sub-other", "tom@wrapt.example"), None)
                .await
                .unwrap_err()
        ),
        Refusal::SubjectMismatch
    );

    assert_eq!(user_count(&f).await, before);
    assert!(f.sink.events().is_empty());
    let subs: i64 =
        query_scalar("SELECT count(*) FROM identity.\"user\" WHERE google_sub = 'sub-other'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(subs, 0);
}

#[tokio::test]
async fn suspended_and_deactivated_users_are_refused() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let tom = google("sub-tom", "tom@wrapt.example");
    f.identity.provision_google(&tom, None).await.unwrap();
    for (status, expected) in [
        ("suspended", Refusal::Suspended),
        ("deactivated", Refusal::Deactivated),
    ] {
        query("UPDATE identity.\"user\" SET status = $1 WHERE id = $2")
            .bind(status)
            .bind(TOM.as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
        // By subject.
        assert_eq!(
            refusal(f.identity.provision_google(&tom, None).await.unwrap_err()),
            expected
        );
        // By email, for a user whose subject is not linked yet.
        query("UPDATE identity.\"user\" SET google_sub = NULL WHERE email = 'tom@wrapt.example'")
            .execute(f.test.admin())
            .await
            .unwrap();
        assert_eq!(
            refusal(f.identity.provision_google(&tom, None).await.unwrap_err()),
            expected
        );
        let sub: Option<String> = query_scalar(
            "SELECT google_sub FROM identity.\"user\" WHERE email = 'tom@wrapt.example'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(sub, None, "a refused sign-in links nothing");
        query(
            "UPDATE identity.\"user\" SET google_sub = 'sub-tom' WHERE email = 'tom@wrapt.example'",
        )
        .execute(f.test.admin())
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_seeded_user_is_found_by_lowercased_email_and_gets_the_subject_linked() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    let user = f
        .identity
        .provision_google(&google("sub-maya", "  Maya@WRAPT.example "), None)
        .await
        .unwrap();
    assert_eq!(user.id, MAYA);
    assert_eq!(user.email, "maya@wrapt.example");
    assert_eq!(user.google_sub.as_deref(), Some("sub-maya"));
    assert_eq!(user.role, Role::Admin);
    assert_eq!(user.handle, "@maya");
    assert_eq!(user.display_name, "Maya Lind"); // the stored profile wins
    assert!(f.sink.events().is_empty());
    // The link sticks: the next sign-in finds the user by subject.
    let again = f
        .identity
        .provision_google(&google("sub-maya", "maya@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(again.id, MAYA);
}

#[tokio::test]
async fn handles_come_from_the_local_part_with_numbered_collisions() {
    let mut config = base_config();
    config.workspace_domains = vec![
        "wrapt.example".to_owned(),
        "other.example".to_owned(),
        "third.example".to_owned(),
    ];
    let f = fixture_with(config, vec![]).await;
    let mut signed = Vec::new();
    for (i, domain) in ["wrapt.example", "other.example", "third.example"]
        .iter()
        .enumerate()
    {
        let mut g = google(&format!("sub-{i}"), &format!("Sam.Lee+news@{domain}"));
        g.hd = Some((*domain).to_owned());
        signed.push(provision_invited(&f, &g).await.unwrap().handle);
    }
    assert_eq!(signed, ["@sam.leenews", "@sam.leenews-2", "@sam.leenews-3"]);

    // A name with no usable characters falls back to "user"; a long one is cut to the limit.
    let odd = provision_invited(&f, &google("sub-odd", "+++@wrapt.example"))
        .await
        .unwrap();
    assert_eq!(odd.handle, "@user");
    let long = provision_invited(
        &f,
        &google("sub-long", &format!("{}@wrapt.example", "x".repeat(60))),
    )
    .await
    .unwrap();
    assert_eq!(long.handle, format!("@{}", "x".repeat(39)));
}

#[tokio::test]
async fn a_missing_display_name_falls_back_to_the_local_part() {
    let f = fixture().await;
    let mut g = google("s", "nameless@wrapt.example");
    g.name = None;
    g.picture = None;
    let user = provision_invited(&f, &g).await.unwrap();
    assert_eq!(user.display_name, "nameless");
    assert_eq!(user.avatar_url, None);
}

#[tokio::test]
async fn concurrent_first_sign_ins_create_one_user() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 12);
    let f = build(test, db, base_config(), vec![]);
    let n = 8;
    let barrier = Arc::new(Barrier::new(n));
    let hash = invite_hash_for(&f, "racer@wrapt.example").await;
    let mut tasks = Vec::new();
    for _ in 0..n {
        let identity = f.identity.clone();
        let barrier = barrier.clone();
        let hash = hash.clone();
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            identity
                .provision_google(&google("sub-race", "racer@wrapt.example"), Some(&hash))
                .await
        }));
    }
    let mut ids = Vec::new();
    for t in tasks {
        ids.push(t.await.unwrap().unwrap().id);
    }
    ids.dedup();
    assert_eq!(ids.len(), 1, "every sign-in sees the same user");
    assert_eq!(user_count(&f).await, 2);
    let provisioned = f
        .sink
        .events()
        .iter()
        .filter(|e| matches!(e, IdentityEvent::UserProvisioned { .. }))
        .count();
    assert_eq!(provisioned, 1);
}

#[tokio::test]
async fn concurrent_sign_ins_with_one_local_part_get_distinct_handles() {
    let mut config = base_config();
    let domains: Vec<String> = (0..6).map(|i| format!("d{i}.example")).collect();
    config.workspace_domains = domains.clone();
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 12);
    let f = build(test, db, config, vec![]);
    let barrier = Arc::new(Barrier::new(domains.len()));
    let mut tasks = Vec::new();
    for (i, domain) in domains.iter().enumerate() {
        let identity = f.identity.clone();
        let barrier = barrier.clone();
        let domain = domain.clone();
        let hash = invite_hash_for(&f, &format!("sam@{domain}")).await;
        tasks.push(tokio::spawn(async move {
            let mut g: VerifiedGoogleIdentity =
                google(&format!("sub-{i}"), &format!("sam@{domain}"));
            g.hd = Some(domain);
            barrier.wait().await;
            identity.provision_google(&g, Some(&hash)).await
        }));
    }
    let mut handles = Vec::new();
    for t in tasks {
        handles.push(t.await.unwrap().unwrap().handle);
    }
    handles.sort();
    handles.dedup();
    assert_eq!(handles.len(), domains.len());
    assert!(handles.contains(&"@sam".to_owned()));
}

#[tokio::test]
async fn seeds_are_idempotent_and_bring_rows_up_to_date() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    // Three `UserProvisioned` and the `InstanceSetupCompleted` of the first seeded admin (OS6c D11).
    assert_eq!(f.sink.take().len(), 4);
    f.identity.seed_users(&seeds()).await.unwrap();
    assert!(
        f.sink.events().is_empty(),
        "no events for rows that existed"
    );
    assert_eq!(user_count(&f).await, 4);

    // A changed seed updates the row, and re-activates it.
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let mut changed = seeds();
    changed[1].display_name = "Thomas Becker";
    changed[1].role = Role::Guest;
    f.identity.seed_users(&changed).await.unwrap();
    let tom = f.identity.user(TOM).await.unwrap().unwrap();
    assert_eq!(tom.display_name, "Thomas Becker");
    assert_eq!(tom.role, Role::Guest);
    assert_eq!(tom.status, UserStatus::Active);
}

#[tokio::test]
async fn seeds_are_validated_and_cannot_touch_the_system_user() {
    let f = fixture().await;
    let seed = |email: &'static str, handle: &'static str| SeedUser {
        id: TOM,
        email,
        handle,
        display_name: "T",
        role: Role::Member,
    };
    for bad in [
        seed("Tom@wrapt.example", "@tom"),
        seed("no-at-sign", "@tom"),
        seed("tom@wrapt.example", "tom"),
        seed("tom@wrapt.example", "@Tom"),
    ] {
        let e = f.identity.seed_users(&[bad]).await.unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    }
    let e = f
        .identity
        .seed_users(&[SeedUser {
            id: SYSTEM_USER_ID,
            email: "other@wrapt.example",
            handle: "@other",
            display_name: "Other",
            role: Role::Guest,
        }])
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
    let system = f.identity.user(SYSTEM_USER_ID).await.unwrap().unwrap();
    assert_eq!(system.email, "system@harness.example");
    assert_eq!(system.role, Role::Admin);

    // A handle another user holds is a conflict, and the batch is all or nothing.
    f.identity.seed_users(&seeds()).await.unwrap();
    let e = f
        .identity
        .seed_users(&[SeedUser {
            id: wrapt_core::id::UserId::new(),
            email: "new@wrapt.example",
            handle: "@maya",
            display_name: "New",
            role: Role::Member,
        }])
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn fixture_people_are_maya_the_admin_and_tom_the_member() {
    let f = fixture().await;
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    assert_eq!(user_count(&f).await, 3);
    let maya = f
        .identity
        .user(FIXTURE_PEOPLE[0].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            maya.email.as_str(),
            maya.handle.as_str(),
            maya.display_name.as_str()
        ),
        ("maya@wrapt.example", "@maya", "Maya Lind")
    );
    assert_eq!(maya.role, Role::Admin);
    let tom = f
        .identity
        .user(FIXTURE_PEOPLE[1].id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            tom.email.as_str(),
            tom.handle.as_str(),
            tom.display_name.as_str()
        ),
        ("tom@wrapt.example", "@tom", "Tom Becker")
    );
    assert_eq!(tom.role, Role::Member);
    assert_eq!(tom.status, UserStatus::Active);
    for person in FIXTURE_PEOPLE.iter() {
        assert_eq!(person.id.as_uuid().get_version_num(), 7);
        assert!(person.email.ends_with(".example"));
    }
}

#[tokio::test]
async fn reading_an_unknown_user_gives_none_and_the_system_user_is_readable() {
    let f = fixture().await;
    assert_eq!(
        f.identity
            .user(wrapt_core::id::UserId::new())
            .await
            .unwrap(),
        None
    );
    let system = f.identity.user(SYSTEM_USER_ID).await.unwrap().unwrap();
    assert!(system.is_system);
    assert_eq!(system.handle, "@system");
}

#[tokio::test]
async fn trailing_handle_punctuation_is_trimmed_before_collision_numbering() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let user = provision_invited(&f, &google("sub-tom-trailing", "tom_@wrapt.example"))
        .await
        .unwrap();
    assert_eq!(user.handle, "@tom-2");
}

#[tokio::test]
async fn seeds_refuse_trailing_handle_punctuation_without_writing() {
    let f = fixture().await;
    for handle in ["@tom_", "@tom.", "@tom-"] {
        let mut users = seeds();
        users[1].handle = handle;
        assert!(matches!(
            f.identity.seed_users(&users).await,
            Err(IdentityError::Invalid(_))
        ));
        assert_eq!(user_count(&f).await, 1);
        assert!(f.sink.events().is_empty());
    }
}

mod directory_tests {
    use std::collections::BTreeSet;

    use uuid::Uuid;
    use wrapt_core::Ctx;
    use wrapt_core::id::{GrantId, UserId};
    use wrapt_core::principal::{AgentScope, PrincipalKind};
    use wrapt_identity::{
        DIRECTORY_BATCH_MAX, DIRECTORY_PAGE_MAX, DIRECTORY_QUERY_MAX, DirectoryEntry, DirectoryKey,
        DirectoryLookupKey, DirectoryPage, DirectoryQuery,
    };
    use wrapt_testkit::ctx_for;

    use super::*;
    use support::{ZOE, admin_cx, member_cx};

    const fn id(n: u128) -> UserId {
        UserId::from_uuid(Uuid::from_u128(
            0x0192_dddd_0000_7000_8000_0000_0000_0000 + n,
        ))
    }

    async fn seed(f: &Fixture, n: u128, handle: &str, name: &str, role: Role) {
        f.identity
            .seed_users(&[SeedUser {
                id: id(n),
                email: &format!("person{n}@wrapt.example"),
                handle,
                display_name: name,
                role,
            }])
            .await
            .unwrap();
    }

    async fn search(
        f: &Fixture,
        cx: &Ctx,
        q: Option<&str>,
        include_inactive: bool,
        after: Option<DirectoryKey>,
        limit: u32,
    ) -> DirectoryPage {
        f.identity
            .directory_search(
                cx,
                DirectoryQuery {
                    q,
                    include_inactive,
                    after,
                    limit,
                },
            )
            .await
            .unwrap()
    }

    fn ids(entries: &[DirectoryEntry]) -> Vec<UserId> {
        entries.iter().map(|entry| entry.id).collect()
    }

    fn assert_ids(entries: &[DirectoryEntry], expected: &[UserId]) {
        assert_eq!(
            ids(entries).into_iter().collect::<BTreeSet<_>>(),
            expected.iter().copied().collect()
        );
        assert_eq!(entries.len(), expected.len(), "each user occurs once");
    }

    async fn remaining(
        f: &Fixture,
        cx: &Ctx,
        q: Option<&str>,
        mut after: Option<DirectoryKey>,
    ) -> Vec<DirectoryEntry> {
        let mut entries = Vec::new();
        for _ in 0..20 {
            let page = search(f, cx, q, false, after, 3).await;
            entries.extend(page.entries);
            after = page.next;
            if after.is_none() {
                return entries;
            }
        }
        panic!("pagination did not terminate");
    }

    #[tokio::test]
    async fn directory_visibility_matrix_uses_principal_groups_and_ignores_scopes() {
        let f = fixture().await;
        f.identity.seed_users(&seeds()[..2]).await.unwrap();
        for (n, handle, name, role) in [
            (1, "@ines", "Ines Moreau", Role::Member),
            (2, "@omar", "Omar Vale", Role::Member),
            (3, "@lena", "Lena Reed", Role::Member),
            (4, "@gus", "Gus Gray", Role::Guest),
            (5, "@gia", "Gia Stone", Role::Guest),
        ] {
            seed(&f, n, handle, name, role).await;
        }
        for (user, status) in [(id(2), "suspended"), (id(3), "deactivated")] {
            query("UPDATE identity.\"user\" SET status = $1 WHERE id = $2")
                .bind(status)
                .bind(user.as_uuid())
                .execute(f.test.admin())
                .await
                .unwrap();
        }
        let group = Uuid::new_v4();
        query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'g1', 'G1', 'local')")
            .bind(group)
            .execute(f.test.admin())
            .await
            .unwrap();
        for user in [id(4), id(1), SYSTEM_USER_ID] {
            query("INSERT INTO identity.group_member (group_id, user_id) VALUES ($1, $2)")
                .bind(group)
                .bind(user.as_uuid())
                .execute(f.test.admin())
                .await
                .unwrap();
        }
        f.sink.take();

        let active = vec![MAYA, TOM, id(1), id(4), id(5)];
        let everyone = vec![MAYA, TOM, id(1), id(2), id(3), id(4), id(5)];
        let mut callers = Vec::new();
        for (label, user, kind) in [
            ("admin", MAYA, PrincipalKind::Session),
            ("member", TOM, PrincipalKind::Session),
            ("PAT", TOM, PrincipalKind::Pat),
            ("agent", TOM, PrincipalKind::Agent),
            ("group guest", id(4), PrincipalKind::Session),
            ("lone guest", id(5), PrincipalKind::Session),
        ] {
            let mut principal = f.identity.principal_for(user, kind).await.unwrap().unwrap();
            if matches!(kind, PrincipalKind::Pat | PrincipalKind::Agent) {
                principal =
                    principal.with_scopes(["tasks:read".parse().unwrap()].into_iter().collect());
            }
            if kind == PrincipalKind::Agent {
                principal = principal.with_agent(AgentScope::new(
                    GrantId::new(),
                    "TH-9".parse().unwrap(),
                    f.clock.now(),
                ));
            }
            let (visible_active, visible_all) = if user == id(4) {
                (vec![id(4), id(1)], vec![id(4), id(1)])
            } else if user == id(5) {
                (vec![id(5)], vec![id(5)])
            } else {
                (active.clone(), everyone.clone())
            };
            callers.push((
                label,
                ctx_for(principal, f.clock.clone()),
                visible_active,
                visible_all,
            ));
        }
        callers.push((
            "system",
            Ctx::system("directory-test", f.clock.clone()),
            active,
            everyone.clone(),
        ));
        let keys: Vec<_> = everyone
            .iter()
            .copied()
            .chain([SYSTEM_USER_ID, id(99)])
            .map(DirectoryLookupKey::Id)
            .collect();
        let handles = [
            "@maya", "@tom", "@ines", "@omar", "@lena", "@gus", "@gia", "@system",
        ];
        let handle_keys: Vec<_> = handles
            .into_iter()
            .map(DirectoryLookupKey::Handle)
            .collect();
        for (label, cx, visible_active, visible_all) in callers {
            let page = search(&f, &cx, None, false, None, 50).await;
            assert_ids(&page.entries, &visible_active);
            assert!(page.entries.iter().all(|entry| entry.active), "{label}");
            let all = search(&f, &cx, None, true, None, 50).await;
            assert_ids(&all.entries, &visible_all);
            assert!(
                search(&f, &cx, Some("system"), true, None, 50)
                    .await
                    .entries
                    .is_empty()
            );
            let mut by_id = visible_all.clone();
            by_id.push(SYSTEM_USER_ID);
            assert_ids(
                &f.identity.directory_lookup(&cx, &keys).await.unwrap(),
                &by_id,
            );
            assert_ids(
                &f.identity
                    .directory_lookup(&cx, &handle_keys)
                    .await
                    .unwrap(),
                &visible_all,
            );
            for user in [TOM, id(2), SYSTEM_USER_ID, id(99)] {
                let result = f
                    .identity
                    .directory_get(&cx, DirectoryLookupKey::Id(user))
                    .await;
                if by_id.contains(&user) {
                    let entry = result.unwrap();
                    assert_eq!(entry.id, user, "{label}");
                    assert_eq!(entry.active, user != id(2), "{label}");
                    if user == SYSTEM_USER_ID {
                        assert_eq!(entry.display_name, "Harness");
                    }
                } else {
                    assert!(
                        matches!(result, Err(IdentityError::NotFound)),
                        "{label}: {result:?}"
                    );
                }
            }
            for handle in ["system", "@SYSTEM"] {
                assert!(matches!(
                    f.identity
                        .directory_get(&cx, DirectoryLookupKey::Handle(handle))
                        .await,
                    Err(IdentityError::NotFound)
                ));
            }
            for (user, handle) in [(TOM, "@TOM"), (id(2), "omar")] {
                let result = f
                    .identity
                    .directory_get(&cx, DirectoryLookupKey::Handle(handle))
                    .await;
                if visible_all.contains(&user) {
                    let entry = result.unwrap();
                    assert_eq!(entry.id, user);
                    assert_eq!(entry.active, user != id(2));
                } else {
                    assert!(matches!(result, Err(IdentityError::NotFound)));
                }
            }
        }
        assert!(
            f.sink.events().is_empty(),
            "directory reads emit no domain events"
        );
    }

    async fn search_fixture() -> Fixture {
        let f = fixture().await;
        f.identity.seed_users(&seeds()[..2]).await.unwrap();
        for (n, handle, name) in [
            (1, "@mayra", "Mayra Hoffmann"),
            (2, "@jose.a", "José Álvarez"),
            (3, "@ines", "Ines Moreau"),
            (4, "@ines.b", "Bea Stone"),
            (5, "@iwolf", "Inessa Wolf"),
            (6, "@ruiz", "Amaya Ruiz"),
        ] {
            seed(&f, n, handle, name, Role::Member).await;
        }
        f
    }

    #[tokio::test]
    async fn directory_search_normalises_words_accents_and_literal_like_characters() {
        let f = search_fixture().await;
        let cx = member_cx(&f, TOM);
        for (q, expected) in [
            ("ma", vec![MAYA, id(1)]),
            ("  @MA  ", vec![MAYA, id(1)]),
            ("lind", vec![MAYA]),
            ("beck", vec![TOM]),
            ("jose", vec![id(2)]),
            ("alva", vec![id(2)]),
            ("JOSÉ", vec![id(2)]),
            ("ÁLVA", vec![id(2)]),
            ("ho", vec![id(1)]),
            ("of", vec![]),
            ("%", vec![]),
            ("_", vec![]),
            ("\\", vec![]),
        ] {
            let page = search(&f, &cx, Some(q), false, None, 50).await;
            let found = ids(&page.entries);
            let trimmed = q.trim();
            if expected.is_empty()
                || trimmed.strip_prefix('@').unwrap_or(trimmed).chars().count() < 3
            {
                assert_eq!(found, expected, "query {q:?}");
            } else {
                // Longer queries can also match other names by trigram. The independent
                // rule test below checks the complete set and all four buckets.
                assert!(found.starts_with(&expected), "query {q:?}: {found:?}");
            }
            assert!(page.next.is_none());
        }
        let browse = search(&f, &cx, None, false, None, 50).await;
        for q in ["", "    ", "@", "  @  "] {
            assert_eq!(search(&f, &cx, Some(q), false, None, 50).await, browse);
        }
        let ines = search(&f, &cx, Some("ines"), false, None, 50).await;
        assert_eq!(&ids(&ines.entries)[..3], &[id(3), id(4), id(5)]);
        let typo = search(&f, &cx, Some("hofman"), false, None, 1).await;
        assert_eq!(ids(&typo.entries), [id(1)]);
        let typo_bucket = search(
            &f,
            &cx,
            Some("hofman"),
            false,
            Some(DirectoryKey {
                bucket: 3,
                sort_name: String::new(),
                id: SYSTEM_USER_ID,
            }),
            50,
        )
        .await;
        assert_eq!(ids(&typo_bucket.entries), [id(1)]);
    }

    #[tokio::test]
    async fn directory_search_orders_every_match_by_bucket_folded_name_and_id() {
        let f = search_fixture().await;
        let cx = admin_cx(&f, MAYA, 0);
        for q in [
            "", "ma", "@MA", "lind", "beck", "jose", "alva", "ho", "of", "ines", "hofman", "m",
            "i", "%", "_", "\\",
        ] {
            let normal = q
                .trim()
                .strip_prefix('@')
                .unwrap_or(q.trim())
                .to_lowercase();
            // PostgreSQL supplies the extension's actual score; Rust independently applies
            // the four matching rules and the ordering over the whole fixture.
            let candidates: Vec<(Uuid, String, String, f32, String)> = sqlx::query_as(
                r#"SELECT id,
                          lower(public.unaccent('public.unaccent'::regdictionary, substring(handle from 2))),
                          lower(public.unaccent('public.unaccent'::regdictionary, display_name)),
                          public.word_similarity(public.unaccent('public.unaccent'::regdictionary, $1),
                              lower(public.unaccent('public.unaccent'::regdictionary, display_name))),
                          public.unaccent('public.unaccent'::regdictionary, $1)
                   FROM identity."user" WHERE NOT is_system"#,
            )
            .bind(&normal)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
            let mut expected = Vec::new();
            for (user, handle, name, similarity, folded_q) in candidates {
                let bucket = if normal.is_empty() || handle == folded_q {
                    0
                } else if handle.starts_with(&folded_q) {
                    1
                } else if name.split(' ').any(|word| word.starts_with(&folded_q)) {
                    2
                } else if normal.chars().count() >= 3 && similarity >= 0.4 {
                    3
                } else {
                    continue;
                };
                expected.push((bucket, name, UserId::from_uuid(user)));
            }
            expected.sort();
            let full = search(&f, &cx, Some(q), false, None, 50).await;
            assert_eq!(
                ids(&full.entries),
                expected.iter().map(|key| key.2).collect::<Vec<_>>(),
                "{q:?}"
            );
            // Page across bucket boundaries as well as name/id boundaries.
            let mut after = None;
            for (i, (bucket, sort_name, user)) in expected.iter().enumerate() {
                let page = search(&f, &cx, Some(q), false, after, 1).await;
                assert_eq!(ids(&page.entries), [*user], "{q:?}");
                let key = DirectoryKey {
                    bucket: *bucket,
                    sort_name: sort_name.clone(),
                    id: *user,
                };
                assert_eq!(page.next, (i + 1 < expected.len()).then_some(key));
                after = page.next;
            }
        }
    }

    #[tokio::test]
    async fn directory_query_and_page_limits_are_validated_after_normalising() {
        let f = search_fixture().await;
        let cx = member_cx(&f, TOM);
        assert_eq!(DIRECTORY_PAGE_MAX, 50);
        assert_eq!(DIRECTORY_QUERY_MAX, 64);
        for limit in [0, 51, u32::MAX] {
            assert!(matches!(
                f.identity
                    .directory_search(
                        &cx,
                        DirectoryQuery {
                            q: None,
                            include_inactive: false,
                            after: None,
                            limit,
                        }
                    )
                    .await,
                Err(IdentityError::Invalid(_))
            ));
        }
        for q in ["a".repeat(65), "é".repeat(65)] {
            assert!(matches!(
                f.identity
                    .directory_search(
                        &cx,
                        DirectoryQuery {
                            q: Some(&q),
                            include_inactive: false,
                            after: None,
                            limit: 50,
                        }
                    )
                    .await,
                Err(IdentityError::Invalid(_))
            ));
        }
        for q in [
            "a".repeat(64),
            "é".repeat(64),
            format!("  @{}  ", "a".repeat(64)),
        ] {
            search(&f, &cx, Some(&q), false, None, 50).await;
        }
    }

    async fn pagination_fixture() -> Fixture {
        let f = fixture().await;
        for (n, name) in [
            "Person Alba",
            "Person Bora",
            "Person Cora",
            "Person Cora",
            "Person Edda",
            "Person Fara",
            "Person Gora",
        ]
        .into_iter()
        .enumerate()
        {
            let n = u128::try_from(n).unwrap() + 1;
            seed(&f, n, &format!("@dir{n}"), name, Role::Member).await;
        }
        f
    }

    #[tokio::test]
    async fn directory_pages_visit_every_user_once_with_and_without_search() {
        for q in [None, Some("person")] {
            let f = pagination_fixture().await;
            let cx = member_cx(&f, id(1));
            let full = search(&f, &cx, q, false, None, 50).await;
            assert_eq!(ids(&full.entries), (1..=7).map(id).collect::<Vec<_>>());
            let first = search(&f, &cx, q, false, None, 3).await;
            let second = search(&f, &cx, q, false, first.next.clone(), 3).await;
            let third = search(&f, &cx, q, false, second.next.clone(), 3).await;
            assert_eq!(
                (
                    first.entries.len(),
                    second.entries.len(),
                    third.entries.len()
                ),
                (3, 3, 1)
            );
            assert!(first.next.is_some() && second.next.is_some() && third.next.is_none());
            let entries: Vec<_> = [first.entries, second.entries, third.entries].concat();
            assert_eq!(entries, full.entries);
            assert_ids(&entries, &(1..=7).map(id).collect::<Vec<_>>());
            let exact_end = search(&f, &cx, q, false, None, 7).await;
            assert!(
                exact_end.next.is_none(),
                "a full final page has no next cursor"
            );
        }
    }

    #[tokio::test]
    async fn directory_pages_handle_insertions_on_both_sides_of_the_cursor() {
        for q in [None, Some("person")] {
            let f = pagination_fixture().await;
            let cx = member_cx(&f, id(1));
            let first = search(&f, &cx, q, false, None, 3).await;
            seed(&f, 8, "@before", "Person Aardvark", Role::Member).await;
            seed(&f, 9, "@after", "Person Delta", Role::Member).await;
            let mut entries = first.entries;
            entries.extend(remaining(&f, &cx, q, first.next).await);
            assert_ids(&entries, &(1..=7).chain([9]).map(id).collect::<Vec<_>>());
            assert!(!ids(&entries).contains(&id(8)));
        }
    }

    #[tokio::test]
    async fn directory_pages_document_rename_movements_across_the_cursor() {
        for q in [None, Some("person")] {
            let f = pagination_fixture().await;
            let cx = member_cx(&f, id(1));
            let first = search(&f, &cx, q, false, None, 3).await;
            for (user, name) in [(id(1), "Person Zora"), (id(6), "Person Aster")] {
                query("UPDATE identity.\"user\" SET display_name = $2 WHERE id = $1")
                    .bind(user.as_uuid())
                    .bind(name)
                    .execute(f.test.admin())
                    .await
                    .unwrap();
            }
            let mut entries = first.entries;
            entries.extend(remaining(&f, &cx, q, first.next).await);
            let seen = ids(&entries);
            assert_eq!(seen.iter().filter(|user| **user == id(1)).count(), 2);
            assert!(!seen.contains(&id(6)));
            for user in [id(2), id(3), id(4), id(5), id(7)] {
                assert_eq!(seen.iter().filter(|seen| **seen == user).count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn directory_pages_omit_newly_inactive_users_unless_included() {
        for q in [None, Some("person")] {
            let f = pagination_fixture().await;
            let cx = member_cx(&f, id(1));
            let first = search(&f, &cx, q, false, None, 3).await;
            query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
                .bind(id(6).as_uuid())
                .execute(f.test.admin())
                .await
                .unwrap();
            let mut entries = first.entries;
            entries.extend(remaining(&f, &cx, q, first.next.clone()).await);
            assert_ids(&entries, &[id(1), id(2), id(3), id(4), id(5), id(7)]);
            let included = search(&f, &cx, q, true, first.next, 50).await;
            assert_eq!(ids(&included.entries), [id(4), id(5), id(6), id(7)]);
            assert!(
                !included
                    .entries
                    .iter()
                    .find(|entry| entry.id == id(6))
                    .unwrap()
                    .active
            );
        }
    }

    #[tokio::test]
    async fn directory_batch_deduplicates_and_orders_ids_before_handles() {
        let f = fixture().await;
        f.identity.seed_users(&seeds()).await.unwrap();
        query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
            .bind(ZOE.as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
        let cx = member_cx(&f, TOM);
        let entries = f
            .identity
            .directory_lookup(
                &cx,
                &[
                    DirectoryLookupKey::Handle("@TOM"),
                    DirectoryLookupKey::Id(MAYA),
                    DirectoryLookupKey::Id(MAYA),
                    DirectoryLookupKey::Handle("@maya"),
                    DirectoryLookupKey::Id(id(99)),
                    DirectoryLookupKey::Id(TOM),
                    DirectoryLookupKey::Handle("tom"),
                    DirectoryLookupKey::Handle("zoe"),
                    DirectoryLookupKey::Handle("@ZOE"),
                    DirectoryLookupKey::Handle("@unknown"),
                ],
            )
            .await
            .unwrap();
        assert_eq!(ids(&entries), [MAYA, TOM, ZOE]);
        assert_eq!(
            entries.iter().map(|entry| entry.active).collect::<Vec<_>>(),
            [true, true, false]
        );
        assert!(
            f.identity
                .directory_lookup(&cx, &[])
                .await
                .unwrap()
                .is_empty()
        );
        let duplicate_keys: Vec<_> = (0..200)
            .map(|i| DirectoryLookupKey::Handle(if i % 2 == 0 { "@TOM" } else { "tom" }))
            .collect();
        assert_eq!(
            ids(&f
                .identity
                .directory_lookup(&cx, &duplicate_keys)
                .await
                .unwrap()),
            [TOM]
        );
    }

    #[tokio::test]
    async fn directory_batch_validates_distinct_keys_and_handle_grammar() {
        let f = fixture().await;
        let cx = member_cx(&f, TOM);
        assert_eq!(DIRECTORY_BATCH_MAX, 100);
        let mut keys: Vec<_> = (1..=100).map(|n| DirectoryLookupKey::Id(id(n))).collect();
        assert!(
            f.identity
                .directory_lookup(&cx, &keys)
                .await
                .unwrap()
                .is_empty()
        );
        keys.push(DirectoryLookupKey::Handle("unknown"));
        assert!(matches!(
            f.identity.directory_lookup(&cx, &keys).await,
            Err(IdentityError::Invalid(_))
        ));
        let handles: Vec<_> = (0..101).map(|i| format!("@unknown{i}")).collect();
        let keys: Vec<_> = handles
            .iter()
            .map(|handle| DirectoryLookupKey::Handle(handle))
            .collect();
        assert!(matches!(
            f.identity.directory_lookup(&cx, &keys).await,
            Err(IdentityError::Invalid(_))
        ));
        for bad in [
            "",
            "@",
            "@@tom",
            "tom smith",
            "tom,ines",
            "-tom",
            "jósé",
            &"a".repeat(40),
        ] {
            assert!(
                matches!(
                    f.identity
                        .directory_get(&cx, DirectoryLookupKey::Handle(bad))
                        .await,
                    Err(IdentityError::Invalid(_))
                ),
                "{bad:?}"
            );
            assert!(
                matches!(
                    f.identity
                        .directory_lookup(&cx, &[DirectoryLookupKey::Handle(bad)])
                        .await,
                    Err(IdentityError::Invalid(_))
                ),
                "{bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn directory_get_and_batch_keep_legacy_handles_and_nullable_avatars() {
        let f = fixture().await;
        f.identity.seed_users(&seeds()).await.unwrap();
        let cx = member_cx(&f, TOM);
        query("UPDATE identity.\"user\" SET handle = '@tom_', avatar_url = 'https://avatars.example/tom.png', status = 'deactivated' WHERE id = $1")
            .bind(TOM.as_uuid()).execute(f.test.admin()).await.unwrap();
        let expected = DirectoryEntry {
            id: TOM,
            handle: "@tom_".to_owned(),
            display_name: "Tom Becker".to_owned(),
            avatar_url: Some("https://avatars.example/tom.png".to_owned()),
            active: false,
        };
        assert_eq!(
            f.identity
                .directory_get(&cx, DirectoryLookupKey::Id(TOM))
                .await
                .unwrap(),
            expected
        );
        assert_eq!(
            f.identity
                .directory_get(&cx, DirectoryLookupKey::Handle(" @TOM_ "))
                .await
                .unwrap(),
            expected
        );
        assert_eq!(
            f.identity
                .directory_lookup(&cx, &[DirectoryLookupKey::Handle("tom_")])
                .await
                .unwrap(),
            [expected]
        );
        assert_eq!(
            f.identity
                .directory_get(&cx, DirectoryLookupKey::Id(MAYA))
                .await
                .unwrap()
                .avatar_url,
            None
        );
    }
}
