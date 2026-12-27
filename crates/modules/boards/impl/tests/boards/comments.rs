//! The shell's comment policy for subject `B-n` (plan BD1b task 8) and the Boards Inbox
//! vocabulary, and the seed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_boards::{LateBoards, comment_policy};
use wrapt_boards_api::{AddBoardMember, BoardRole, BoardVisibility, CreateBoard, ListBoards};
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_shell_api::{EventView, InboxClass, Lifecycle, PrimaryAction, ShellError, Target};

use crate::support::{Fx, user};

const OWNER: u128 = 2;
const EDITOR: u128 = 3;
const COMMENTER: u128 = 4;
const VIEWER: u128 = 5;
const OUTSIDER: u128 = 6;

fn target(board: &wrapt_boards_api::BoardRecord) -> Target {
    Target {
        reference: board.key.parse().unwrap(),
        id: board.id.as_uuid(),
    }
}

#[tokio::test]
async fn a_commenter_and_above_may_comment_a_viewer_and_a_stranger_may_not() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let board = fx
        .service
        .create(
            &cx,
            CreateBoard {
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    for (who, role) in [
        (EDITOR, BoardRole::Editor),
        (COMMENTER, BoardRole::Commenter),
        (VIEWER, BoardRole::Viewer),
    ] {
        fx.service
            .add_member(
                &cx,
                &board.key,
                AddBoardMember {
                    principal: user(who).as_uuid(),
                    role,
                },
            )
            .await
            .unwrap();
    }
    let late = LateBoards::new();
    late.set(fx.deps.clone());
    let policy = comment_policy(late);
    let subject = target(&board);
    for (who, expected) in [
        (OWNER, true),
        (EDITOR, true),
        (COMMENTER, true),
        (VIEWER, false),
        (OUTSIDER, false),
    ] {
        let cx = fx.cx_of(who).await;
        assert_eq!(
            policy.may_comment(&cx, &subject).await.unwrap(),
            expected,
            "{who}"
        );
    }
    // Not on a board in the trash, and not while the module is off.
    fx.gate(false).await;
    assert!(matches!(
        policy.may_comment(&cx, &subject).await,
        Err(ShellError::Unavailable(_))
    ));
    fx.gate(true).await;
    fx.service.delete(&cx, &board.key, None).await.unwrap();
    assert!(!policy.may_comment(&cx, &subject).await.unwrap());
}

#[tokio::test]
async fn an_unfilled_handle_is_unavailable_never_a_silent_yes() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Retro").await;
    let policy = comment_policy(LateBoards::new());
    let cx = fx.cx_of(OWNER).await;
    assert!(matches!(
        policy.may_comment(&cx, &target(&board)).await,
        Err(ShellError::Unavailable(_))
    ));
}

fn shared(subject: &str, actor: Actor, payload: serde_json::Value, event_type: &str) -> EventView {
    EventView {
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: "2026-11-02T12:34:56Z".parse().unwrap(),
        actor,
        subject_ref: subject.parse().unwrap(),
        subject_id: uuid::Uuid::now_v7(),
        subject_version: None,
        payload,
        facets: None,
    }
}

#[test]
fn a_board_shared_with_you_raises_one_item_for_the_new_member_only() {
    let types = wrapt_boards::inbox_types();
    assert_eq!(types.len(), 2);
    assert_eq!(types[0].id, "boards.shared");
    assert_eq!(types[0].class, InboxClass::Mention);
    assert_eq!(types[0].lifecycle, Lifecycle::Event);
    let describers = wrapt_boards::inbox_describers();
    assert_eq!(describers.len(), 2);
    assert_eq!(describers[0].0, "boards.board.shared");
    let describer = &describers[0].1;
    let maya = user(OWNER);
    let tom = user(EDITOR);
    let payload = |reason: &str, member: Option<UserId>| {
        json!({
            "reason": reason, "visibility": "restricted", "org_role": "editor",
            "data_class": null, "members": [], "member": member.map(|m| m.as_uuid()),
        })
    };
    let actor = Actor::User { user_id: maya };
    let drafts = describer.describe(&shared(
        "B-7",
        actor.clone(),
        payload("member_added", Some(tom)),
        "boards.board.shared",
    ));
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "boards.shared");
    assert_eq!(drafts[0].recipients, vec![tom]);
    assert_eq!(drafts[0].title, "[[B-7]] was shared with you");
    assert_eq!(drafts[0].body_md, "");
    assert_eq!(drafts[0].primary_action, PrimaryAction::Open);
    for (reason, member, who) in [
        ("member_changed", Some(tom), actor.clone()),
        ("member_removed", Some(tom), actor.clone()),
        ("created", None, actor.clone()),
        ("member_added", Some(maya), actor.clone()),
    ] {
        assert!(
            describer
                .describe(&shared(
                    "B-7",
                    who,
                    payload(reason, member),
                    "boards.board.shared"
                ))
                .is_empty(),
            "{reason}"
        );
    }
    // Another module's subject is left alone.
    assert!(
        describer
            .describe(&shared(
                "N-7",
                actor,
                payload("member_added", Some(tom)),
                "boards.board.shared"
            ))
            .is_empty()
    );
}

#[tokio::test]
async fn adding_a_member_names_them_in_the_shared_event() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(OWNER).await;
    let board = fx.board(OWNER, "Retro").await;
    fx.service
        .add_member(
            &cx,
            &board.key,
            AddBoardMember {
                principal: user(EDITOR).as_uuid(),
                role: BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    let events = fx.events_of("boards.board.shared").await;
    let last = events.last().unwrap();
    assert_eq!(last["payload"]["reason"], "member_added");
    assert_eq!(
        last["payload"]["member"],
        json!(user(EDITOR).as_uuid().to_string())
    );
}

#[tokio::test]
async fn the_seed_makes_fictional_boards_once_including_a_retro_from_the_template() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(2).await;
    wrapt_boards::seed(&fx.deps, &cx).await.unwrap();
    wrapt_boards::seed(&fx.deps, &cx).await.unwrap();
    let page = fx.service.list(&cx, ListBoards::default()).await.unwrap();
    let titles: Vec<&str> = page.items.iter().map(|b| b.title.as_str()).collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    let retro = page
        .items
        .iter()
        .find(|b| b.title.contains("retrospective"))
        .unwrap();
    assert_eq!(
        retro.source.as_ref().and_then(|s| s["kind"].as_str()),
        Some("template")
    );
    let items = wrapt_boards::BoardDocs::load_items(&*fx.docs, retro.id.as_uuid())
        .await
        .unwrap();
    assert!(items.len() > 3, "the template's items are on the board");
    let text = format!("{page:?}");
    assert!(
        !text.contains('@') || text.contains(".example"),
        "fictional data only"
    );
}

fn comment_payload(
    parent: Option<uuid::Uuid>,
    mentioned: &[UserId],
    subject_recipients: &[UserId],
) -> serde_json::Value {
    json!({
        "id": uuid::Uuid::now_v7(), "parent_id": parent,
        "author_user_id": user(COMMENTER).as_uuid(),
        "mentioned_user_ids": mentioned,
        "reply_recipient_ids": [],
        "subject_recipient_ids": subject_recipients,
    })
}

#[test]
fn a_new_root_comment_on_a_board_tells_the_recipients_the_shell_names() {
    let types = wrapt_boards::inbox_types();
    let commented = types.iter().find(|t| t.id == "boards.comment").unwrap();
    assert_eq!(commented.class, InboxClass::Mention);
    assert_eq!(commented.lifecycle, Lifecycle::Event);
    let describers = wrapt_boards::inbox_describers();
    assert_eq!(describers[1].0, "comments.comment.created");
    let describer = &describers[1].1;
    let actor = Actor::User {
        user_id: user(COMMENTER),
    };
    let owner = user(OWNER);
    let payload = comment_payload(None, &[], &[owner]);
    let id = payload["id"].as_str().unwrap().to_owned();
    let drafts = describer.describe(&shared(
        "B-7",
        actor.clone(),
        payload,
        "comments.comment.created",
    ));
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "boards.comment");
    assert_eq!(drafts[0].recipients, vec![owner]);
    assert_eq!(drafts[0].title, "New comment on [[B-7]]");
    assert_eq!(drafts[0].body_md, "", "never the comment text");
    assert_eq!(drafts[0].primary_action, PrimaryAction::Open);
    assert_eq!(
        drafts[0].dedupe_key.as_deref(),
        Some(format!("boards.comment:{id}").as_str())
    );
    // nobody named, a reply, another module's subject, another event: nothing
    for (subject, payload, event_type) in [
        (
            "B-7",
            comment_payload(None, &[], &[]),
            "comments.comment.created",
        ),
        (
            "B-7",
            comment_payload(Some(uuid::Uuid::now_v7()), &[], &[owner]),
            "comments.comment.created",
        ),
        (
            "N-7",
            comment_payload(None, &[], &[owner]),
            "comments.comment.created",
        ),
        (
            "B-7",
            comment_payload(None, &[], &[owner]),
            "comments.comment.edited",
        ),
    ] {
        assert!(
            describer
                .describe(&shared(subject, actor.clone(), payload, event_type))
                .is_empty(),
            "{subject} {event_type}"
        );
    }
}

#[tokio::test]
async fn the_policy_names_the_owner_of_the_board_as_its_recipient() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Retro").await;
    let cx = fx.cx_of(OWNER).await;
    fx.service
        .add_member(
            &cx,
            &board.key,
            AddBoardMember {
                principal: user(COMMENTER).as_uuid(),
                role: BoardRole::Commenter,
            },
        )
        .await
        .unwrap();
    let late = LateBoards::new();
    late.set(fx.deps.clone());
    let policy = comment_policy(late);
    let commenter = fx.cx_of(COMMENTER).await;
    assert_eq!(
        policy
            .recipients_of_new_comment(&commenter, &target(&board))
            .await
            .unwrap(),
        vec![user(OWNER)]
    );
    // not for a board that is not readable, and never silently when unbound
    let stranger = fx.cx_of(OUTSIDER).await;
    let late = LateBoards::new();
    late.set(fx.deps.clone());
    let restricted = fx
        .service
        .create(
            &cx,
            CreateBoard {
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    assert!(
        comment_policy(late)
            .recipients_of_new_comment(&stranger, &target(&restricted))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        comment_policy(LateBoards::new())
            .recipients_of_new_comment(&commenter, &target(&board))
            .await,
        Err(ShellError::Unavailable(_))
    ));
}

/// The project registry reads through the pool, as the real one does.
struct PoolDirectory {
    db: wrapt_db::Db,
    inner: std::sync::Arc<dyn wrapt_projects_api::ProjectDirectory>,
}

#[async_trait::async_trait]
impl wrapt_projects_api::ProjectDirectory for PoolDirectory {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        self.inner.find(key).await
    }

    async fn find_many(
        &self,
        ids: &[uuid::Uuid],
    ) -> Result<Vec<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError> {
        let mut conn = self
            .db
            .pool()
            .acquire()
            .await
            .map_err(|_| wrapt_projects_api::ProjectsError::Unavailable)?;
        sqlx::query("SELECT 1")
            .execute(&mut *conn)
            .await
            .map_err(|_| wrapt_projects_api::ProjectsError::Unavailable)?;
        drop(conn);
        self.inner.find_many(ids).await
    }
}

/// The comment policy asks the project registry whether the board's project is archived. That
/// lookup takes a connection of its own, so it must not run while the policy's board
/// transaction holds one: on a pool of one connection it would wait out the checkout.
#[tokio::test]
async fn the_comment_policy_needs_only_one_connection_at_a_time() {
    let fx = Fx::new().await;
    let board = fx.board(OWNER, "Retro").await;
    let small = wrapt_db::Db::pool_options(1, std::time::Duration::from_secs(2))
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(fx.test.connect_options());
    let small = wrapt_db::Db::from_pool(small, std::time::Duration::from_secs(10));
    let mut deps = fx.deps.clone();
    deps.db = small.clone();
    deps.directory = std::sync::Arc::new(PoolDirectory {
        db: small,
        inner: fx.projects.clone(),
    });
    let late = LateBoards::new();
    late.set(deps);
    let policy = comment_policy(late);
    let cx = fx.cx_of(OWNER).await;
    assert!(
        policy
            .may_comment(&cx, &target(&board))
            .await
            .expect("decided on a pool of one connection")
    );
}
