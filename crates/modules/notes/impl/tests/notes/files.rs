//! Notes' attachment policy (plan D21, WK2a F5): what the files service may do for a page after
//! its base check.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use wrapt_authz::{AgentScope, PolicyKey, PolicyMode, WritePolicies};
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_core::principal::{Principal, PrincipalKind, ScopeSet};
use wrapt_core::time::Clock;
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicy, Owner, PolicyDenial, Purpose, UploadFacts,
};
use wrapt_notes::{LateAttachments, MAX_FILE_BYTES, attachment_policy};
use wrapt_notes_api::{AgentPolicy, Note, NotePatch, SpaceRole};

use crate::support::Fx;

const OWNER: u128 = 2;
const EDITOR: u128 = 3;
const VIEWER: u128 = 4;
const OUTSIDER: u128 = 5;

fn upload(size: u64) -> AttachmentAction {
    AttachmentAction::Upload(UploadFacts {
        purpose: Purpose::Attachment,
        size,
        content_type: "image/png".to_owned(),
        filename: "fictional.png".to_owned(),
        verified: false,
    })
}

fn owner_of(note: &Note, space: &wrapt_notes_api::Space) -> Owner {
    Owner {
        id: note.id.as_uuid(),
        reference: note.key.parse().unwrap(),
        module: "notes".to_owned(),
        visibility: wrapt_authz::Visibility::Restricted,
        acl_principals: vec![space.id.as_uuid()],
        data_class: None,
    }
}

struct World {
    fx: Fx,
    policy: Arc<dyn AttachmentPolicy>,
    page: Note,
    owner: Owner,
}

async fn world() -> World {
    let fx = Fx::new().await;
    let space = fx.restricted(OWNER, "Team").await;
    fx.member(&space, OWNER, EDITOR, SpaceRole::Editor).await;
    fx.member(&space, OWNER, VIEWER, SpaceRole::Viewer).await;
    let page = fx.note(OWNER, &space, "Page").await;
    let late = LateAttachments::new();
    assert!(late.set(fx.deps.clone()));
    assert!(!late.set(fx.deps.clone()));
    let owner = owner_of(&page, &space);
    World {
        policy: attachment_policy(late),
        fx,
        page,
        owner,
    }
}

impl World {
    async fn ask(&self, who: u128, action: AttachmentAction) -> Result<(), PolicyDenial> {
        let cx = self.fx.cx_of(who).await;
        self.policy.authorize(&cx, &self.owner, action).await
    }

    async fn ask_as(&self, cx: &Ctx, action: AttachmentAction) -> Result<(), PolicyDenial> {
        self.policy.authorize(cx, &self.owner, action).await
    }
}

/// An agent for `user(n)` with the given write policy for `notes:write`.
fn agent_cx(w: &World, n: u128, mode: Option<PolicyMode>) -> Ctx {
    let (actor, base) = crate::support::agent(n);
    let scope = AgentScope::new(
        GrantId::new(),
        "TH-1".parse().unwrap(),
        "2030-01-01T00:00:00Z".parse().unwrap(),
    );
    let scope = match mode {
        Some(mode) => scope.with_policies(
            WritePolicies::new().with(PolicyKey::Scope("notes:write".parse().unwrap()), mode),
        ),
        None => scope,
    };
    let mut principal = Principal::new(base.user_id, base.role, PrincipalKind::Agent)
        .with_scopes(
            ["notes:read", "notes:write"]
                .iter()
                .map(|s| s.parse().unwrap())
                .collect::<ScopeSet>(),
        )
        .with_agent(scope);
    principal.principal_ids = w.owner.acl_principals.clone();
    let clock: Arc<dyn Clock> = w.fx.clock.clone();
    Ctx::builder(actor, principal, clock).build().unwrap()
}

#[tokio::test]
async fn readers_read_editors_upload_and_delete_viewers_and_strangers_do_not() {
    let w = world().await;
    // Everyone in the space reads.
    for who in [OWNER, EDITOR, VIEWER] {
        assert_eq!(w.ask(who, AttachmentAction::Read).await, Ok(()), "{who}");
    }
    // A stranger cannot even see the page.
    for action in [AttachmentAction::Read, upload(1), AttachmentAction::Delete] {
        assert_eq!(w.ask(OUTSIDER, action).await, Err(PolicyDenial::NotFound));
    }
    // Editors upload and delete; a viewer may not.
    for who in [OWNER, EDITOR] {
        assert_eq!(w.ask(who, upload(1_000)).await, Ok(()), "{who}");
        assert_eq!(w.ask(who, AttachmentAction::Delete).await, Ok(()), "{who}");
    }
    assert_eq!(
        w.ask(VIEWER, upload(1_000)).await,
        Err(PolicyDenial::Forbidden)
    );
    assert_eq!(
        w.ask(VIEWER, AttachmentAction::Delete).await,
        Err(PolicyDenial::Forbidden)
    );
}

#[tokio::test]
async fn a_file_over_100_mb_is_refused_with_its_size_pointed_at() {
    let w = world().await;
    assert_eq!(w.ask(EDITOR, upload(MAX_FILE_BYTES)).await, Ok(()));
    let denial = w.ask(EDITOR, upload(MAX_FILE_BYTES + 1)).await.unwrap_err();
    match denial {
        PolicyDenial::Invalid { pointer, message } => {
            assert_eq!(pointer, "/size");
            assert!(message.contains("100 MB"));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn trashed_foreign_and_unknown_owners_are_not_found() {
    let w = world().await;
    let cx = w.fx.cx_of(OWNER).await;
    let mut foreign = w.owner.clone();
    foreign.module = "tasks".to_owned();
    assert_eq!(
        w.policy
            .authorize(&cx, &foreign, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::NotFound)
    );
    let mut unknown = w.owner.clone();
    unknown.id = uuid::Uuid::now_v7();
    assert_eq!(
        w.policy
            .authorize(&cx, &unknown, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::NotFound)
    );
    w.fx.service.trash(&cx, &w.page.key).await.unwrap();
    assert_eq!(
        w.ask(OWNER, AttachmentAction::Read).await,
        Err(PolicyDenial::NotFound)
    );
}

#[tokio::test]
async fn with_the_module_off_every_action_is_refused_and_on_again_all_works() {
    let w = world().await;
    w.fx.gate(false).await;
    for action in [AttachmentAction::Read, upload(1), AttachmentAction::Delete] {
        assert_eq!(w.ask(OWNER, action).await, Err(PolicyDenial::Forbidden));
    }
    w.fx.gate(true).await;
    assert_eq!(w.ask(OWNER, upload(1)).await, Ok(()));
}

#[tokio::test]
async fn an_unfilled_handle_fails_closed() {
    let w = world().await;
    let policy = attachment_policy(LateAttachments::new());
    let cx = w.fx.cx_of(OWNER).await;
    assert_eq!(
        policy
            .authorize(&cx, &w.owner, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::Forbidden)
    );
}

#[tokio::test]
async fn agents_upload_only_to_direct_pages_under_an_apply_policy_and_never_delete() {
    let w = world().await;
    let direct = Some(PolicyMode::Direct);
    // The default page policy is direct (the space's): an agent with a direct write policy
    // uploads and reads.
    let allowed = agent_cx(&w, EDITOR, direct);
    assert_eq!(w.ask_as(&allowed, AttachmentAction::Read).await, Ok(()));
    assert_eq!(w.ask_as(&allowed, upload(10)).await, Ok(()));
    // Never deletes.
    assert_eq!(
        w.ask_as(&allowed, AttachmentAction::Delete).await,
        Err(PolicyDenial::Forbidden)
    );
    // An agent whose policy for notes:write reviews or is absent (review) does not upload.
    for mode in [None, Some(PolicyMode::Review), Some(PolicyMode::Deny)] {
        let gated = agent_cx(&w, EDITOR, mode);
        assert_eq!(
            w.ask_as(&gated, upload(10)).await,
            Err(PolicyDenial::Forbidden),
            "{mode:?}"
        );
        assert_eq!(w.ask_as(&gated, AttachmentAction::Read).await, Ok(()));
    }
    // A page that reviews or is read-only refuses a direct agent: files have no review path.
    let cx = w.fx.cx_of(OWNER).await;
    for policy in [AgentPolicy::Review, AgentPolicy::ReadOnly] {
        w.fx.service
            .update(
                &cx,
                &w.page.key,
                NotePatch {
                    agent_policy: Some(Some(policy)),
                    ..NotePatch::default()
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            w.ask_as(&allowed, upload(10)).await,
            Err(PolicyDenial::Forbidden),
            "{policy:?}"
        );
        // People still upload to it.
        assert_eq!(w.ask(EDITOR, upload(10)).await, Ok(()));
    }
}
