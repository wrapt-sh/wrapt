//! Spaces and roles through the service (plan D3, D17): who may create which kind, the private
//! space on first list, settings, archive, members and the last-admin rule, the effective role
//! per kind, the membership provider, the access notification and the space events.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use serde_json::json;
use sqlx::postgres::PgListener;
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::HasErrorCode;
use wrapt_core::Version;
use wrapt_core::principal::PrincipalKind;
use wrapt_notes_api::{
    AddMember, AgentPolicy, CreateSpace, MemberPatch, NotesError, Space, SpaceKind, SpacePatch,
    SpaceRole,
};

use crate::support::{ADMIN, Fx, GUEST, user};

const OWNER: u128 = 2;
const MEMBER: u128 = 3;
const OTHER: u128 = 4;

fn new_space(name: &str, kind: SpaceKind) -> CreateSpace {
    CreateSpace {
        name: name.to_owned(),
        icon: None,
        kind,
        default_role: None,
        default_agent_policy: None,
        project: None,
    }
}

async fn make(fx: &Fx, by: u128, name: &str, kind: SpaceKind) -> Space {
    let cx = fx.cx_of(by).await;
    fx.service
        .create_space(&cx, new_space(name, kind))
        .await
        .unwrap()
}

async fn add(fx: &Fx, space: &Space, by: u128, target: u128, role: SpaceRole) {
    let cx = fx.cx_of(by).await;
    fx.service
        .add_member(
            &cx,
            space.id,
            AddMember {
                user_id: user(target),
                role,
            },
        )
        .await
        .unwrap();
}

async fn role_of(fx: &Fx, space: &Space, n: u128) -> Option<SpaceRole> {
    let cx = fx.cx_of(n).await;
    fx.service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == space.id)
        .and_then(|s| s.my_role)
}

fn version(n: i64) -> Version {
    serde_json::from_value(json!(n)).unwrap()
}

// ---- the private space ----

#[tokio::test]
async fn every_person_gets_a_private_space_on_first_list_and_only_one() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let first = fx.service.list_spaces(&cx).await.unwrap();
    assert_eq!(first.len(), 1);
    let private = &first[0];
    assert_eq!(private.kind, SpaceKind::Private);
    assert_eq!(private.owner_id, Some(user(OWNER)));
    assert_eq!(private.my_role, Some(SpaceRole::Admin));
    assert_eq!(
        private.reference,
        format!("notes_space:{}", private.id.as_uuid())
    );

    let again = fx.service.list_spaces(&cx).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].id, private.id);

    // Another person has their own, and cannot see this one.
    let other = fx.cx_of(OTHER).await;
    let theirs = fx.service.list_spaces(&other).await.unwrap();
    assert_eq!(theirs.len(), 1);
    assert_ne!(theirs[0].id, private.id);
    assert_eq!(fx.events_of("notes.space.created").await.len(), 2);
}

#[tokio::test]
async fn concurrent_first_lists_create_one_private_space() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let (a, b, c) = tokio::join!(
        fx.service.list_spaces(&cx),
        fx.service.list_spaces(&cx),
        fx.service.list_spaces(&cx)
    );
    for list in [a, b, c] {
        assert_eq!(list.unwrap().len(), 1);
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space WHERE kind = 'private'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(fx.events_of("notes.space.created").await.len(), 1);
}

#[tokio::test]
async fn guests_and_agents_do_not_create_private_spaces_by_listing() {
    let fx = Fx::new().await;
    let guest = fx.cx_of(GUEST).await;
    assert!(fx.service.list_spaces(&guest).await.unwrap().is_empty());
    // An agent reads on behalf of its person; reading does not write.
    let agent = fx.agent_cx(OWNER);
    assert!(fx.service.list_spaces(&agent).await.unwrap().is_empty());
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

// ---- creating ----

#[tokio::test]
async fn admins_create_workspace_spaces_and_members_create_restricted_ones() {
    let fx = Fx::new().await;
    let product = make(&fx, ADMIN, "Product", SpaceKind::Workspace).await;
    assert_eq!(product.kind, SpaceKind::Workspace);
    assert_eq!(product.default_role, SpaceRole::Editor);
    assert_eq!(product.default_agent_policy, AgentPolicy::Direct);
    assert_eq!(product.my_role, Some(SpaceRole::Admin));
    assert_eq!(product.version.get(), 1);

    let member = fx.cx_of(OWNER).await;
    let err = fx
        .service
        .create_space(&member, new_space("Company", SpaceKind::Workspace))
        .await
        .unwrap_err();
    assert_eq!(err, NotesError::Forbidden);

    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    assert_eq!(team.kind, SpaceKind::Restricted);
    assert_eq!(team.my_role, Some(SpaceRole::Admin));
    let members = fx.service.list_members(&member, team.id).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].user_id, user(OWNER));
    assert_eq!(members[0].role, SpaceRole::Admin);

    // An org admin may create a restricted space too and becomes its admin.
    let secret = make(&fx, ADMIN, "Board", SpaceKind::Restricted).await;
    assert_eq!(secret.my_role, Some(SpaceRole::Admin));
}

#[tokio::test]
async fn guests_create_nothing_and_a_private_space_is_never_created_by_hand() {
    let fx = Fx::new().await;
    let guest = fx.cx_of(GUEST).await;
    for kind in [SpaceKind::Workspace, SpaceKind::Restricted] {
        let err = fx
            .service
            .create_space(&guest, new_space("Nope", kind))
            .await
            .unwrap_err();
        assert_eq!(err, NotesError::Forbidden, "{kind:?}");
    }
    let member = fx.cx_of(OWNER).await;
    let err = fx
        .service
        .create_space(&member, new_space("Mine", SpaceKind::Private))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NotesError::Invalid(e) if e[0].pointer == "/kind"),
        "{err:?}"
    );
}

#[tokio::test]
async fn space_input_is_validated_with_field_pointers() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(ADMIN).await;
    for (input, pointer) in [
        (new_space("   ", SpaceKind::Workspace), "/name"),
        (new_space(&"x".repeat(101), SpaceKind::Workspace), "/name"),
        (
            CreateSpace {
                icon: Some(String::new()),
                ..new_space("Icon", SpaceKind::Workspace)
            },
            "/icon",
        ),
        (
            CreateSpace {
                default_role: Some(SpaceRole::Admin),
                ..new_space("Role", SpaceKind::Workspace)
            },
            "/default_role",
        ),
    ] {
        let err = fx.service.create_space(&cx, input).await.unwrap_err();
        match err {
            NotesError::Invalid(errors) => assert_eq!(errors[0].pointer, pointer),
            other => panic!("{other:?}"),
        }
    }
    // The name is trimmed.
    let ok = fx
        .service
        .create_space(&cx, new_space("  Docs  ", SpaceKind::Workspace))
        .await
        .unwrap();
    assert_eq!(ok.name, "Docs");
}

// ---- who sees what: the effective role ----

#[tokio::test]
async fn the_effective_role_follows_kind_member_rows_and_the_default() {
    let fx = Fx::new().await;
    let open = make(&fx, ADMIN, "Open", SpaceKind::Workspace).await;
    let closed = make(&fx, OWNER, "Closed", SpaceKind::Restricted).await;
    add(&fx, &closed, OWNER, MEMBER, SpaceRole::Commenter).await;
    // A row can lower the workspace default for one person.
    add(&fx, &open, ADMIN, OTHER, SpaceRole::Viewer).await;
    let own = fx
        .service
        .list_spaces(&fx.cx_of(OWNER).await)
        .await
        .unwrap();
    let private = own
        .iter()
        .find(|s| s.kind == SpaceKind::Private)
        .unwrap()
        .clone();

    // Workspace: org admin is admin, a member holds the default, a row overrides, a guest none.
    assert_eq!(role_of(&fx, &open, ADMIN).await, Some(SpaceRole::Admin));
    assert_eq!(role_of(&fx, &open, MEMBER).await, Some(SpaceRole::Editor));
    assert_eq!(role_of(&fx, &open, OTHER).await, Some(SpaceRole::Viewer));
    assert_eq!(role_of(&fx, &open, GUEST).await, None);
    // Restricted: only member rows, even for the org admin.
    assert_eq!(role_of(&fx, &closed, OWNER).await, Some(SpaceRole::Admin));
    assert_eq!(
        role_of(&fx, &closed, MEMBER).await,
        Some(SpaceRole::Commenter)
    );
    assert_eq!(role_of(&fx, &closed, ADMIN).await, None);
    assert_eq!(role_of(&fx, &closed, OTHER).await, None);
    // Private: the owner alone, org admins included.
    assert_eq!(role_of(&fx, &private, OWNER).await, Some(SpaceRole::Admin));
    assert_eq!(role_of(&fx, &private, ADMIN).await, None);
    assert_eq!(role_of(&fx, &private, MEMBER).await, None);
}

#[tokio::test]
async fn the_workspace_default_role_applies_to_members_without_a_row() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(ADMIN).await;
    let space = fx
        .service
        .create_space(
            &cx,
            CreateSpace {
                default_role: Some(SpaceRole::Viewer),
                ..new_space("Read only", SpaceKind::Workspace)
            },
        )
        .await
        .unwrap();
    assert_eq!(role_of(&fx, &space, MEMBER).await, Some(SpaceRole::Viewer));
    let updated = fx
        .service
        .update_space(
            &cx,
            space.id,
            SpacePatch {
                default_role: Some(SpaceRole::Commenter),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated.default_role, SpaceRole::Commenter);
    assert_eq!(
        role_of(&fx, &space, MEMBER).await,
        Some(SpaceRole::Commenter)
    );
}

#[tokio::test]
async fn other_peoples_restricted_and_private_spaces_are_not_found() {
    let fx = Fx::new().await;
    let closed = make(&fx, OWNER, "Closed", SpaceKind::Restricted).await;
    let outsider = fx.cx_of(OTHER).await;
    assert_eq!(
        fx.service
            .list_members(&outsider, closed.id)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        fx.service
            .update_space(&outsider, closed.id, SpacePatch::default(), None)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        fx.service
            .archive_space(&outsider, closed.id, None)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        fx.service
            .add_member(
                &outsider,
                closed.id,
                AddMember {
                    user_id: user(OTHER),
                    role: SpaceRole::Admin
                }
            )
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // An unknown id looks the same.
    assert_eq!(
        fx.service
            .list_members(&outsider, wrapt_notes_api::SpaceId::new())
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
}

// ---- settings and archive ----

#[tokio::test]
async fn only_space_admins_change_settings_and_nothing_changes_for_a_no_op() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    add(&fx, &team, OWNER, MEMBER, SpaceRole::Editor).await;
    let editor = fx.cx_of(MEMBER).await;
    let rename = SpacePatch {
        name: Some("Renamed".into()),
        ..SpacePatch::default()
    };
    assert_eq!(
        fx.service
            .update_space(&editor, team.id, rename.clone(), None)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );

    let admin = fx.cx_of(OWNER).await;
    let before = fx.events_of("notes.space.updated").await.len();
    let current = fx.service.list_spaces(&admin).await.unwrap();
    let current = current.iter().find(|s| s.id == team.id).unwrap();
    // The member add bumped the version.
    assert_eq!(current.version.get(), 2);
    let updated = fx
        .service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                name: Some("Renamed".into()),
                icon: Some(Some("📘".into())),
                default_agent_policy: Some(AgentPolicy::Review),
                ..SpacePatch::default()
            },
            Some(current.version),
        )
        .await
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(updated.icon.as_deref(), Some("📘"));
    assert_eq!(updated.default_agent_policy, AgentPolicy::Review);
    assert_eq!(updated.version.get(), 3);

    // The same patch again changes nothing: no version bump, no event.
    let same = fx
        .service
        .update_space(&admin, team.id, rename, None)
        .await
        .unwrap();
    assert_eq!(same.version.get(), 3);
    assert_eq!(fx.events_of("notes.space.updated").await.len(), before + 1);

    // The icon clears with null.
    let cleared = fx
        .service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                icon: Some(None),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(cleared.icon, None);
    assert_eq!(cleared.version.get(), 4);
}

#[tokio::test]
async fn a_stale_version_is_refused_and_changes_nothing() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let admin = fx.cx_of(OWNER).await;
    let err = fx
        .service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                name: Some("Stale".into()),
                ..SpacePatch::default()
            },
            Some(version(7)),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        NotesError::VersionConflict {
            current: version(1)
        }
    );
    assert_eq!(err.error_code(), ErrorCode::VersionConflict);
    let err = fx
        .service
        .archive_space(&admin, team.id, Some(version(7)))
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::VersionConflict { .. }));
    let name: String = sqlx::query_scalar("SELECT name FROM notes.space WHERE id = $1")
        .bind(team.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Team");
}

#[tokio::test]
async fn org_admins_administer_workspace_spaces_without_a_row() {
    let fx = Fx::new().await;
    let space = make(&fx, ADMIN, "Product", SpaceKind::Workspace).await;
    // Another org admin is not the creator and has no row.
    sqlx::query("UPDATE identity.\"user\" SET role = 'admin' WHERE id = $1")
        .bind(user(MEMBER).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let second_admin = fx.cx_of(MEMBER).await;
    let renamed = fx
        .service
        .update_space(
            &second_admin,
            space.id,
            SpacePatch {
                name: Some("Product team".into()),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "Product team");
    assert_eq!(renamed.my_role, Some(SpaceRole::Admin));
    // An ordinary member of a workspace space is an editor, not an admin.
    let editor = fx.cx_of(OTHER).await;
    assert_eq!(
        fx.service
            .update_space(&editor, space.id, SpacePatch::default(), None)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
}

#[tokio::test]
async fn archiving_needs_an_empty_space_and_hides_it() {
    let fx = Fx::new().await;
    let space = make(&fx, ADMIN, "Old", SpaceKind::Workspace).await;
    let admin = fx.cx_of(ADMIN).await;
    let note = fx.raw_note(space.id.as_uuid(), 1).await;

    let err = fx
        .service
        .archive_space(&admin, space.id, None)
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    // A trashed page still counts.
    sqlx::query("UPDATE notes.note SET deleted_at = now(), trash_batch = $2 WHERE id = $1")
        .bind(note)
        .bind(Uuid::now_v7())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let err = fx
        .service
        .archive_space(&admin, space.id, None)
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    assert!(fx.events_of("notes.space.archived").await.is_empty());

    sqlx::query("DELETE FROM notes.note WHERE id = $1")
        .bind(note)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let archived = fx
        .service
        .archive_space(&admin, space.id, None)
        .await
        .unwrap();
    assert!(archived.archived_at.is_some());
    assert_eq!(archived.version.get(), 2);
    assert!(
        fx.service
            .list_spaces(&admin)
            .await
            .unwrap()
            .iter()
            .all(|s| s.id != space.id)
    );
    // A second archive finds nothing, and so does a member list.
    assert_eq!(
        fx.service
            .archive_space(&admin, space.id, None)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(fx.events_of("notes.space.archived").await.len(), 1);
}

#[tokio::test]
async fn a_private_space_cannot_be_archived_or_take_members() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let private = fx.service.list_spaces(&cx).await.unwrap().remove(0);
    let err = fx
        .service
        .archive_space(&cx, private.id, None)
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    let err = fx
        .service
        .add_member(
            &cx,
            private.id,
            AddMember {
                user_id: user(MEMBER),
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, NotesError::Invalid(e) if e[0].pointer == "/user_id"),
        "{err:?}"
    );
    assert!(
        fx.service
            .list_members(&cx, private.id)
            .await
            .unwrap()
            .is_empty()
    );
    // The owner may still rename it.
    let renamed = fx
        .service
        .update_space(
            &cx,
            private.id,
            SpacePatch {
                name: Some("Scratch".into()),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "Scratch");
}

// ---- members ----

#[tokio::test]
async fn members_are_added_changed_and_removed_by_space_admins() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let admin = fx.cx_of(OWNER).await;

    let added = fx
        .service
        .add_member(
            &admin,
            team.id,
            AddMember {
                user_id: user(MEMBER),
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (added.user_id, added.role),
        (user(MEMBER), SpaceRole::Viewer)
    );
    assert_eq!(added.created_by, user(OWNER));
    let again = fx
        .service
        .add_member(
            &admin,
            team.id,
            AddMember {
                user_id: user(MEMBER),
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(again, NotesError::Conflict(_)), "{again:?}");

    // A viewer lists the members but changes nothing.
    let viewer = fx.cx_of(MEMBER).await;
    assert_eq!(
        fx.service
            .list_members(&viewer, team.id)
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        fx.service
            .add_member(
                &viewer,
                team.id,
                AddMember {
                    user_id: user(OTHER),
                    role: SpaceRole::Viewer
                }
            )
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .update_member(
                &viewer,
                team.id,
                user(MEMBER),
                MemberPatch {
                    role: SpaceRole::Admin
                }
            )
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .remove_member(&viewer, team.id, user(OWNER))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );

    let changed = fx
        .service
        .update_member(
            &admin,
            team.id,
            user(MEMBER),
            MemberPatch {
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap();
    assert_eq!(changed.role, SpaceRole::Editor);
    assert_eq!(role_of(&fx, &team, MEMBER).await, Some(SpaceRole::Editor));

    fx.service
        .remove_member(&admin, team.id, user(MEMBER))
        .await
        .unwrap();
    assert_eq!(role_of(&fx, &team, MEMBER).await, None);
    // Removing someone who is not a member is not found.
    assert_eq!(
        fx.service
            .remove_member(&admin, team.id, user(MEMBER))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        fx.service
            .update_member(
                &admin,
                team.id,
                user(OTHER),
                MemberPatch {
                    role: SpaceRole::Viewer
                }
            )
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
}

#[tokio::test]
async fn guests_unknown_users_and_system_users_cannot_be_members() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let admin = fx.cx_of(OWNER).await;
    for target in [user(GUEST).as_uuid(), Uuid::now_v7()] {
        let err = fx
            .service
            .add_member(
                &admin,
                team.id,
                AddMember {
                    user_id: wrapt_core::id::UserId::from_uuid(target),
                    role: SpaceRole::Viewer,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, NotesError::Invalid(e) if e[0].pointer == "/user_id"),
            "{err:?}"
        );
        assert_eq!(err.error_code(), ErrorCode::ValidationFailed);
    }
    assert_eq!(
        fx.service
            .list_members(&admin, team.id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_restricted_space_keeps_at_least_one_admin() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let admin = fx.cx_of(OWNER).await;
    let before = fx.events_of("notes.space.member_removed").await.len();

    // The only admin can neither demote nor remove themself.
    let err = fx
        .service
        .update_member(
            &admin,
            team.id,
            user(OWNER),
            MemberPatch {
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    assert_eq!(err.error_code(), ErrorCode::Conflict);
    let err = fx
        .service
        .remove_member(&admin, team.id, user(OWNER))
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    assert_eq!(
        fx.events_of("notes.space.member_removed").await.len(),
        before
    );
    assert_eq!(
        fx.service
            .list_members(&admin, team.id)
            .await
            .unwrap()
            .len(),
        1
    );

    // With a second admin either may go; the last one still may not.
    add(&fx, &team, OWNER, MEMBER, SpaceRole::Admin).await;
    fx.service
        .update_member(
            &admin,
            team.id,
            user(OWNER),
            MemberPatch {
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap();
    let second = fx.cx_of(MEMBER).await;
    let err = fx
        .service
        .remove_member(&second, team.id, user(MEMBER))
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)), "{err:?}");
    fx.service
        .remove_member(&second, team.id, user(OWNER))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_last_admin_rule_holds_under_concurrent_demotions() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    add(&fx, &team, OWNER, MEMBER, SpaceRole::Admin).await;
    let first = fx.cx_of(OWNER).await;
    let second = fx.cx_of(MEMBER).await;
    let (a, b) = tokio::join!(
        fx.service.update_member(
            &first,
            team.id,
            user(MEMBER),
            MemberPatch {
                role: SpaceRole::Viewer
            }
        ),
        fx.service.update_member(
            &second,
            team.id,
            user(OWNER),
            MemberPatch {
                role: SpaceRole::Viewer
            }
        ),
    );
    // Exactly one wins; the space keeps an admin.
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "{a:?} {b:?}"
    );
    let admins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.space_member WHERE space_id = $1 AND role = 'admin'",
    )
    .bind(team.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(admins, 1);
}

#[tokio::test]
async fn workspace_spaces_need_no_member_admin() {
    let fx = Fx::new().await;
    let space = make(&fx, ADMIN, "Product", SpaceKind::Workspace).await;
    let admin = fx.cx_of(ADMIN).await;
    add(&fx, &space, ADMIN, OWNER, SpaceRole::Admin).await;
    // The org admins still administer it, so the last member admin may be demoted.
    fx.service
        .update_member(
            &admin,
            space.id,
            user(OWNER),
            MemberPatch {
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap();
}

// ---- the membership provider ----

#[tokio::test]
async fn the_provider_reports_the_restricted_spaces_a_user_belongs_to() {
    let fx = Fx::new().await;
    let provider = wrapt_notes::membership_provider(fx.test.db().clone());
    let sets = |n: u128| {
        let provider = provider.clone();
        async move { provider.sets_for(user(n)).await.unwrap() }
    };
    let closed = make(&fx, OWNER, "Closed", SpaceKind::Restricted).await;
    let second = make(&fx, ADMIN, "Board", SpaceKind::Restricted).await;
    let open = make(&fx, ADMIN, "Open", SpaceKind::Workspace).await;
    add(&fx, &open, ADMIN, MEMBER, SpaceRole::Viewer).await;
    add(&fx, &closed, OWNER, MEMBER, SpaceRole::Viewer).await;
    add(&fx, &second, ADMIN, MEMBER, SpaceRole::Editor).await;
    // A private space is not a set: its pages list the owner.
    fx.service
        .list_spaces(&fx.cx_of(MEMBER).await)
        .await
        .unwrap();

    let mut expected = vec![closed.id.as_uuid(), second.id.as_uuid()];
    expected.sort();
    assert_eq!(sets(MEMBER).await, expected);
    assert_eq!(sets(OWNER).await, vec![closed.id.as_uuid()]);
    assert!(sets(OTHER).await.is_empty());

    // Identity folds the sets into the principal, so restricted pages are visible to members.
    let principal = fx
        .identity
        .principal_for(user(MEMBER), PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    for id in &expected {
        assert!(principal.principal_ids.contains(id));
    }
    assert!(!principal.principal_ids.contains(&open.id.as_uuid()));

    // Removal and archive drop the set.
    let admin = fx.cx_of(OWNER).await;
    fx.service
        .remove_member(&admin, closed.id, user(MEMBER))
        .await
        .unwrap();
    assert_eq!(sets(MEMBER).await, vec![second.id.as_uuid()]);
    let board_admin = fx.cx_of(ADMIN).await;
    fx.service
        .archive_space(&board_admin, second.id, None)
        .await
        .unwrap();
    assert!(sets(MEMBER).await.is_empty());
}

// ---- the access notification ----

async fn listener(fx: &Fx) -> PgListener {
    let mut listener = PgListener::connect_with(fx.test.admin()).await.unwrap();
    listener.listen("notes_access").await.unwrap();
    listener
}

async fn next(listener: &mut PgListener) -> Option<String> {
    tokio::time::timeout(Duration::from_millis(700), listener.recv())
        .await
        .ok()
        .map(|n| n.unwrap().payload().to_owned())
}

#[tokio::test]
async fn access_changes_notify_the_leader_with_the_space_id_on_commit_only() {
    let fx = Fx::new().await;
    let mut listen = listener(&fx).await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    // Creating a space changes no session's access.
    assert_eq!(next(&mut listen).await, None);
    let id = team.id.as_uuid().to_string();
    let admin = fx.cx_of(OWNER).await;

    fx.service
        .add_member(
            &admin,
            team.id,
            AddMember {
                user_id: user(MEMBER),
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await.as_deref(), Some(id.as_str()));
    fx.service
        .update_member(
            &admin,
            team.id,
            user(MEMBER),
            MemberPatch {
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await.as_deref(), Some(id.as_str()));
    fx.service
        .remove_member(&admin, team.id, user(MEMBER))
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await.as_deref(), Some(id.as_str()));

    // A name change is no access change; a default-role change is.
    fx.service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                name: Some("T".into()),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await, None);
    fx.service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                default_role: Some(SpaceRole::Viewer),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await.as_deref(), Some(id.as_str()));
    fx.service
        .archive_space(&admin, team.id, None)
        .await
        .unwrap();
    assert_eq!(next(&mut listen).await.as_deref(), Some(id.as_str()));

    // A refused change rolls back and notifies nobody.
    let other = make(&fx, OWNER, "Other", SpaceKind::Restricted).await;
    let err = fx
        .service
        .remove_member(&admin, other.id, user(OWNER))
        .await
        .unwrap_err();
    assert!(matches!(err, NotesError::Conflict(_)));
    assert_eq!(next(&mut listen).await, None);
}

// ---- events ----

#[tokio::test]
async fn space_events_carry_the_space_ref_the_payload_and_the_spaces_acl() {
    let fx = Fx::new().await;
    let open = make(&fx, ADMIN, "Product", SpaceKind::Workspace).await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let private = fx
        .service
        .list_spaces(&fx.cx_of(MEMBER).await)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == SpaceKind::Private)
        .unwrap();
    let admin = fx.cx_of(OWNER).await;
    fx.service
        .add_member(
            &admin,
            team.id,
            AddMember {
                user_id: user(MEMBER),
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap();
    fx.service
        .update_member(
            &admin,
            team.id,
            user(MEMBER),
            MemberPatch {
                role: SpaceRole::Editor,
            },
        )
        .await
        .unwrap();
    fx.service
        .update_space(
            &admin,
            team.id,
            SpacePatch {
                name: Some("Crew".into()),
                ..SpacePatch::default()
            },
            None,
        )
        .await
        .unwrap();
    fx.service
        .remove_member(&admin, team.id, user(MEMBER))
        .await
        .unwrap();
    fx.service
        .archive_space(&admin, team.id, None)
        .await
        .unwrap();

    let space_ref = |s: &Space| format!("notes_space:{}", s.id.as_uuid());
    let created = fx.events_of("notes.space.created").await;
    assert_eq!(created.len(), 3);
    let by_ref = |s: &Space| {
        created
            .iter()
            .find(|e| e["subject_ref"] == space_ref(s))
            .unwrap()
    };

    // Workspace: organisation-wide.
    let e = by_ref(&open);
    assert_eq!(e["acl"]["visibility"], "org");
    assert_eq!(e["acl"]["principals"], json!([]));
    assert_eq!(
        e["payload"],
        json!({"name": "Product", "kind": "workspace", "default_role": "editor", "default_agent_policy": "direct"})
    );
    assert_eq!(e["subject_id"], json!(open.id.as_uuid()));
    assert_eq!(e["subject_version"], 1);
    assert_eq!(
        e["facets"],
        json!({"space_id": open.id.as_uuid(), "space_kind": "workspace"})
    );
    assert_eq!(e["module"], "notes");
    // Restricted: the membership set.
    let e = by_ref(&team);
    assert_eq!(e["acl"]["visibility"], "restricted");
    assert_eq!(e["acl"]["principals"], json!([team.id.as_uuid()]));
    // Private: the owner.
    let e = by_ref(&private);
    assert_eq!(e["acl"]["visibility"], "restricted");
    assert_eq!(e["acl"]["principals"], json!([user(MEMBER).as_uuid()]));

    let team_ref = space_ref(&team);
    async fn for_team(fx: &Fx, team_ref: &str, kind: &str) -> Vec<serde_json::Value> {
        fx.events_of(kind)
            .await
            .into_iter()
            .filter(|e| e["subject_ref"] == team_ref)
            .collect()
    }
    let added = for_team(&fx, &team_ref, "notes.space.member_added").await;
    assert_eq!(added.len(), 1);
    assert_eq!(
        added[0]["payload"],
        json!({"user_id": user(MEMBER).as_uuid(), "role": "viewer"})
    );
    assert_eq!(added[0]["acl"]["principals"], json!([team.id.as_uuid()]));
    assert_eq!(added[0]["subject_version"], 2);
    let changed = for_team(&fx, &team_ref, "notes.space.member_role_changed").await;
    assert_eq!(
        changed[0]["payload"],
        json!({"user_id": user(MEMBER).as_uuid(), "from": "viewer", "to": "editor"})
    );
    assert_eq!(changed[0]["subject_version"], 3);
    let updated = for_team(&fx, &team_ref, "notes.space.updated").await;
    assert_eq!(
        updated[0]["payload"],
        json!({"changes": {"name": {"from": "Team", "to": "Crew"}}})
    );
    assert_eq!(updated[0]["subject_version"], 4);
    let removed = for_team(&fx, &team_ref, "notes.space.member_removed").await;
    assert_eq!(
        removed[0]["payload"],
        json!({"user_id": user(MEMBER).as_uuid(), "role": "editor"})
    );
    let archived = for_team(&fx, &team_ref, "notes.space.archived").await;
    assert_eq!(archived[0]["payload"], json!({}));
    assert_eq!(archived[0]["subject_version"], 6);
    // The actor is the person who made the change.
    assert_eq!(
        archived[0]["actor"]["user_id"],
        json!(user(OWNER).as_uuid())
    );
}

#[tokio::test]
async fn a_refused_write_leaves_no_event_and_no_row() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let admin = fx.cx_of(OWNER).await;
    let events = |fx: &Fx| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM events.outbox WHERE module = 'notes'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let before = events(&fx).await;
    let _ = fx
        .service
        .update_member(
            &admin,
            team.id,
            user(OWNER),
            MemberPatch {
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    let _ = fx
        .service
        .add_member(
            &admin,
            team.id,
            AddMember {
                user_id: user(GUEST),
                role: SpaceRole::Viewer,
            },
        )
        .await
        .unwrap_err();
    let _ = fx
        .service
        .create_space(&admin, new_space("   ", SpaceKind::Restricted))
        .await
        .unwrap_err();
    assert_eq!(events(&fx).await, before);
    let spaces: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(spaces, 1);
}

// ---- agents and the kill switch ----

#[tokio::test]
async fn agents_are_refused_every_mutation_with_the_agents_detail() {
    let fx = Fx::new().await;
    let team = make(&fx, ADMIN, "Team", SpaceKind::Restricted).await;
    let agent = fx.agent_cx(ADMIN);
    let denied = |e: NotesError| {
        assert_eq!(e, NotesError::NotForAgents);
        assert_eq!(e.error_code(), ErrorCode::Forbidden);
        assert_eq!(e.to_string(), "not available to agents yet");
    };
    denied(
        fx.service
            .create_space(&agent, new_space("By agent", SpaceKind::Workspace))
            .await
            .unwrap_err(),
    );
    denied(
        fx.service
            .update_space(&agent, team.id, SpacePatch::default(), Some(version(1)))
            .await
            .unwrap_err(),
    );
    denied(
        fx.service
            .archive_space(&agent, team.id, Some(version(1)))
            .await
            .unwrap_err(),
    );
    denied(
        fx.service
            .add_member(
                &agent,
                team.id,
                AddMember {
                    user_id: user(MEMBER),
                    role: SpaceRole::Viewer,
                },
            )
            .await
            .unwrap_err(),
    );
    denied(
        fx.service
            .update_member(
                &agent,
                team.id,
                user(ADMIN),
                MemberPatch {
                    role: SpaceRole::Editor,
                },
            )
            .await
            .unwrap_err(),
    );
    denied(
        fx.service
            .remove_member(&agent, team.id, user(ADMIN))
            .await
            .unwrap_err(),
    );
    // The page mutations (their groups are not built) answer the same to agents.
    denied(fx.service.trash(&agent, "N-1").await.unwrap_err());
    denied(fx.service.restore(&agent, "N-1").await.unwrap_err());
    // Nothing changed.
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.space_member")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn the_kill_switch_answers_disabled_before_anything_else() {
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    fx.gate(false).await;
    let cx = fx.cx_of(OWNER).await;
    let agent = fx.agent_cx(OWNER);
    let disabled = NotesError::Disabled;
    assert_eq!(disabled.error_code(), ErrorCode::ServiceUnavailable);
    for cx in [&cx, &agent] {
        assert_eq!(fx.service.list_spaces(cx).await.unwrap_err(), disabled);
        assert_eq!(
            fx.service
                .create_space(cx, new_space("Nope", SpaceKind::Restricted))
                .await
                .unwrap_err(),
            disabled
        );
        assert_eq!(
            fx.service
                .update_space(cx, team.id, SpacePatch::default(), None)
                .await
                .unwrap_err(),
            disabled
        );
        assert_eq!(
            fx.service
                .archive_space(cx, team.id, None)
                .await
                .unwrap_err(),
            disabled
        );
        assert_eq!(
            fx.service.list_members(cx, team.id).await.unwrap_err(),
            disabled
        );
        assert_eq!(
            fx.service
                .add_member(
                    cx,
                    team.id,
                    AddMember {
                        user_id: user(MEMBER),
                        role: SpaceRole::Viewer
                    }
                )
                .await
                .unwrap_err(),
            disabled
        );
        assert_eq!(fx.service.get(cx, "N-1").await.unwrap_err(), disabled);
        assert_eq!(fx.service.trash(cx, "N-1").await.unwrap_err(), disabled);
    }
    fx.gate(true).await;
    assert_eq!(fx.service.list_spaces(&cx).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_token_without_the_notes_scope_sees_and_does_nothing() {
    use wrapt_core::principal::{Scope, ScopeSet};
    let fx = Fx::new().await;
    let team = make(&fx, OWNER, "Team", SpaceKind::Restricted).await;
    let scoped = |scopes: &[&str]| {
        let mut principal = fx_principal(OWNER);
        principal.kind = PrincipalKind::Pat;
        principal.scopes = Some(
            scopes
                .iter()
                .map(|s| s.parse::<Scope>().unwrap())
                .collect::<ScopeSet>(),
        );
        fx.cx(principal)
    };
    // Another module's scope: the module does not exist for this token.
    let other = scoped(&["tasks:read", "tasks:write"]);
    assert_eq!(
        fx.service.list_spaces(&other).await.unwrap_err(),
        NotesError::NotFound
    );
    // Read only: sees the space, changes nothing, and listing creates no private space.
    let read = scoped(&["notes:read"]);
    assert!(
        fx.service
            .list_spaces(&read)
            .await
            .unwrap()
            .iter()
            .all(|s| s.kind != SpaceKind::Private)
    );
    assert_eq!(
        fx.service
            .create_space(&read, new_space("Nope", SpaceKind::Restricted))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    assert_eq!(
        fx.service
            .update_space(&read, team.id, SpacePatch::default(), None)
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    // Read and write: as the person.
    let write = scoped(&["notes:read", "notes:write"]);
    fx.service
        .update_space(&write, team.id, SpacePatch::default(), None)
        .await
        .unwrap();
}

fn fx_principal(n: u128) -> wrapt_core::principal::Principal {
    crate::support::session(n)
}

// ---- the member count ----

#[tokio::test]
async fn a_restricted_space_says_how_many_people_are_in_it() {
    let fx = Fx::new().await;
    let count = async |n: u128, space: &Space| {
        let cx = fx.cx_of(n).await;
        fx.service
            .list_spaces(&cx)
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.id == space.id)
            .unwrap()
            .member_count
    };
    let open = make(&fx, ADMIN, "Product", SpaceKind::Workspace).await;
    assert_eq!(open.member_count, None, "everyone: there is no number");
    let team = make(&fx, OWNER, "Leadership", SpaceKind::Restricted).await;
    assert_eq!(team.member_count, Some(1), "its creator");
    add(&fx, &team, OWNER, MEMBER, SpaceRole::Viewer).await;
    add(&fx, &team, OWNER, OTHER, SpaceRole::Editor).await;
    // A viewer sees the number too: they may list the members.
    assert_eq!(count(MEMBER, &team).await, Some(3));
    // A row in a workspace space is an exception to the default role, not a member count.
    add(&fx, &open, ADMIN, MEMBER, SpaceRole::Admin).await;
    assert_eq!(count(MEMBER, &open).await, None);

    let cx = fx.cx_of(OWNER).await;
    fx.service
        .remove_member(&cx, team.id, user(OTHER))
        .await
        .unwrap();
    assert_eq!(count(OWNER, &team).await, Some(2));
    // A change that changes nothing answers with the row it locked: the number is in it too.
    let same = fx
        .service
        .update_space(&cx, team.id, SpacePatch::default(), None)
        .await
        .unwrap();
    assert_eq!(same.member_count, Some(2));
    let private = fx
        .service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == SpaceKind::Private)
        .unwrap();
    assert_eq!(private.member_count, None);
}
