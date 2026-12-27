//! Owner authorization against real graph entities (plan task 6, D3).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{
    ALICE, BOB, CAROL, DAVE, Env, GWEN, Mod, NOTES_LIMIT, NotesPolicy, PageRole, agent, facts, pat,
    policies, session,
};
use wrapt_core::principal::PolicyMode;
use wrapt_files::owner::OwnerAuth;
use wrapt_files_api::{AttachmentAction, FilesError, Purpose, UploadFacts};
use wrapt_graph::EntityState;

fn notes_policy() -> std::sync::Arc<NotesPolicy> {
    NotesPolicy::with_roles(&[
        (ALICE, PageRole::Editor),
        (BOB, PageRole::Viewer),
        (CAROL, PageRole::Commenter),
        (DAVE, PageRole::Editor),
        (GWEN, PageRole::Viewer),
    ])
}

fn auth(env: &Env, notes: std::sync::Arc<NotesPolicy>, tasks_base: bool) -> OwnerAuth {
    OwnerAuth::new(env.graph.clone(), policies(notes, tasks_base))
}

async fn upload(
    env: &Env,
    auth: &OwnerAuth,
    principal: wrapt_core::principal::Principal,
    entity: &support::Entity,
    facts: UploadFacts,
) -> Result<wrapt_files::owner::LoadedOwner, FilesError> {
    let cx = env.ctx(principal);
    let mut tx = env.files_tx(&cx).await;
    let out = auth
        .for_upload(&mut tx, &cx, &entity.reference, None, facts)
        .await;
    tx.rollback().await.unwrap();
    out
}

async fn existing(
    env: &Env,
    auth: &OwnerAuth,
    principal: wrapt_core::principal::Principal,
    entity: &support::Entity,
    action: AttachmentAction,
) -> Result<wrapt_files::owner::LoadedOwner, FilesError> {
    let cx = env.ctx(principal);
    let mut tx = env.files_tx(&cx).await;
    let out = auth
        .for_existing(&mut tx, &cx, entity.id, &entity.reference, action)
        .await;
    tx.rollback().await.unwrap();
    out
}

async fn listing(
    env: &Env,
    auth: &OwnerAuth,
    principal: wrapt_core::principal::Principal,
    entity: &support::Entity,
) -> Result<wrapt_files::owner::LoadedOwner, FilesError> {
    let cx = env.ctx(principal);
    let mut tx = env.files_tx(&cx).await;
    let out = auth.for_list(&mut tx, &cx, &entity.reference).await;
    tx.rollback().await.unwrap();
    out
}

#[tokio::test]
async fn a_readable_owner_resolves_for_upload() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    let loaded = upload(&env, &auth, session(BOB), &task, facts(10))
        .await
        .unwrap();
    assert_eq!(loaded.owner.id, task.id);
    assert_eq!(loaded.owner.module, "tasks");
    assert_eq!(loaded.owner.reference, task.reference);
    assert_eq!(loaded.entity_type.as_deref(), Some("task"));
    assert_eq!(loaded.state, EntityState::Active);
}

#[tokio::test]
async fn a_restricted_owner_without_the_caller_in_its_acl_is_not_found() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let secret = env.restricted_owner(Mod::Tasks, &[ALICE]).await;
    assert_eq!(
        upload(&env, &auth, session(BOB), &secret, facts(10))
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        existing(&env, &auth, session(BOB), &secret, AttachmentAction::Read)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        listing(&env, &auth, session(BOB), &secret)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    upload(&env, &auth, session(ALICE), &secret, facts(10))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_archived_owner_is_a_conflict_for_uploads_but_can_be_listed_and_read() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    env.archive(&task).await;
    assert!(matches!(
        upload(&env, &auth, session(ALICE), &task, facts(10))
            .await
            .unwrap_err(),
        FilesError::Conflict(_)
    ));
    let listed = listing(&env, &auth, session(ALICE), &task).await.unwrap();
    assert_eq!(listed.state, EntityState::Archived);
    existing(&env, &auth, session(ALICE), &task, AttachmentAction::Read)
        .await
        .unwrap();
    // The archived answer is not given to someone who may not write at all.
    let secret = env.restricted_owner(Mod::Tasks, &[ALICE]).await;
    env.archive(&secret).await;
    assert_eq!(
        upload(&env, &auth, session(BOB), &secret, facts(10))
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn a_deleted_owner_is_not_found() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    env.delete(&task).await;
    assert_eq!(
        upload(&env, &auth, session(ALICE), &task, facts(10))
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        listing(&env, &auth, session(ALICE), &task)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
    assert_eq!(
        existing(&env, &auth, session(ALICE), &task, AttachmentAction::Read)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn a_merged_loser_resolves_to_the_survivor() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let loser = env.org_owner(Mod::Tasks).await;
    let winner = env.org_owner(Mod::Tasks).await;
    env.merge(&loser, &winner).await;
    let loaded = upload(&env, &auth, session(ALICE), &loser, facts(10))
        .await
        .unwrap();
    assert_eq!(loaded.owner.id, winner.id);
    assert_eq!(loaded.owner.reference, winner.reference);
    let listed = listing(&env, &auth, session(ALICE), &loser).await.unwrap();
    assert_eq!(listed.owner.id, winner.id);
}

#[tokio::test]
async fn an_expected_id_that_names_another_entity_is_not_found() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let a = env.org_owner(Mod::Tasks).await;
    let b = env.org_owner(Mod::Tasks).await;
    let cx = env.ctx_of(ALICE);
    let mut tx = env.files_tx(&cx).await;
    let err = auth
        .for_upload(&mut tx, &cx, &a.reference, Some(b.id), facts(1))
        .await
        .unwrap_err();
    assert_eq!(err, FilesError::NotFound);
    auth.for_upload(&mut tx, &cx, &a.reference, Some(a.id), facts(1))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_module_without_a_registered_policy_accepts_no_files() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), false);
    let task = env.org_owner(Mod::Tasks).await;
    assert_eq!(
        upload(&env, &auth, session(ALICE), &task, facts(10))
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    assert_eq!(
        existing(&env, &auth, session(ALICE), &task, AttachmentAction::Read)
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
}

#[tokio::test]
async fn the_notes_policy_lets_editors_upload_and_everyone_with_a_role_read() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let page = env.org_owner(Mod::Notes).await;
    upload(&env, &auth, session(ALICE), &page, facts(10))
        .await
        .unwrap();
    for viewer in [BOB, CAROL] {
        assert_eq!(
            upload(&env, &auth, session(viewer), &page, facts(10))
                .await
                .unwrap_err(),
            FilesError::Forbidden
        );
        existing(&env, &auth, session(viewer), &page, AttachmentAction::Read)
            .await
            .unwrap();
        listing(&env, &auth, session(viewer), &page).await.unwrap();
    }
}

#[tokio::test]
async fn the_notes_page_is_read_only_for_agents() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let page = env.org_owner(Mod::Notes).await;
    // The base write policy applies (direct), the page's own rule refuses.
    let direct = agent(ALICE, &["notes:write"], PolicyMode::Direct, &env.clock);
    assert_eq!(
        upload(&env, &auth, direct.clone(), &page, facts(10))
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    existing(&env, &auth, direct, &page, AttachmentAction::Read)
        .await
        .unwrap();
}

#[tokio::test]
async fn notes_enforces_its_100_mb_limit_from_the_upload_facts() {
    let env = Env::new().await;
    let notes = notes_policy();
    let auth = auth(&env, notes.clone(), true);
    let page = env.org_owner(Mod::Notes).await;
    upload(&env, &auth, session(ALICE), &page, facts(NOTES_LIMIT))
        .await
        .unwrap();
    match upload(&env, &auth, session(ALICE), &page, facts(NOTES_LIMIT + 1))
        .await
        .unwrap_err()
    {
        FilesError::Invalid(errors) => assert_eq!(errors[0].pointer, "/size"),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn verified_facts_reach_the_policy_unchanged() {
    let env = Env::new().await;
    let notes = notes_policy();
    let auth = auth(&env, notes.clone(), true);
    let page = env.org_owner(Mod::Notes).await;
    let verified = UploadFacts {
        purpose: Purpose::Image,
        size: 4096,
        content_type: "image/png".to_owned(),
        filename: "pic.png".to_owned(),
        verified: true,
    };
    upload(&env, &auth, session(ALICE), &page, verified.clone())
        .await
        .unwrap();
    assert_eq!(notes.upload_checks(), vec![verified]);
}

#[tokio::test]
async fn a_pat_with_only_tasks_read_may_read_but_not_upload() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    let read_only = pat(ALICE, &["tasks:read"]);
    assert_eq!(
        upload(&env, &auth, read_only.clone(), &task, facts(10))
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    existing(
        &env,
        &auth,
        read_only.clone(),
        &task,
        AttachmentAction::Read,
    )
    .await
    .unwrap();
    listing(&env, &auth, read_only, &task).await.unwrap();
    let writer = pat(ALICE, &["tasks:write"]);
    upload(&env, &auth, writer, &task, facts(10)).await.unwrap();
    // A token for another module does not even see the owner.
    let other = pat(ALICE, &["notes:write"]);
    assert_eq!(
        existing(&env, &auth, other, &task, AttachmentAction::Read)
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}

#[tokio::test]
async fn an_agent_whose_write_policy_is_review_or_deny_may_not_upload() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    for mode in [PolicyMode::Review, PolicyMode::Deny, PolicyMode::RecordOnly] {
        let agent = agent(ALICE, &["tasks:write"], mode, &env.clock);
        assert_eq!(
            upload(&env, &auth, agent, &task, facts(10))
                .await
                .unwrap_err(),
            FilesError::Forbidden,
            "{mode:?}"
        );
    }
    let direct = agent(ALICE, &["tasks:write"], PolicyMode::Direct, &env.clock);
    upload(&env, &auth, direct, &task, facts(10)).await.unwrap();
}

#[tokio::test]
async fn agents_and_guests_cannot_delete() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let secret = env.restricted_owner(Mod::Tasks, &[ALICE, GWEN]).await;
    // The guest is in the ACL: it can read, it cannot delete.
    existing(&env, &auth, session(GWEN), &secret, AttachmentAction::Read)
        .await
        .unwrap();
    assert_eq!(
        existing(
            &env,
            &auth,
            session(GWEN),
            &secret,
            AttachmentAction::Delete
        )
        .await
        .unwrap_err(),
        FilesError::Forbidden
    );
    let direct = agent(ALICE, &["tasks:write"], PolicyMode::Direct, &env.clock);
    assert_eq!(
        existing(&env, &auth, direct, &secret, AttachmentAction::Delete)
            .await
            .unwrap_err(),
        FilesError::Forbidden
    );
    existing(
        &env,
        &auth,
        session(ALICE),
        &secret,
        AttachmentAction::Delete,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_guest_not_in_the_acl_does_not_see_the_owner() {
    let env = Env::new().await;
    let auth = auth(&env, notes_policy(), true);
    let task = env.org_owner(Mod::Tasks).await;
    assert_eq!(
        upload(&env, &auth, session(GWEN), &task, facts(10))
            .await
            .unwrap_err(),
        FilesError::NotFound
    );
}
