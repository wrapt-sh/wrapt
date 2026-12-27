//! `FakeBoards` against the real service (plan BD1b task 10): the same journeys run on both and
//! must leave the same trace of observable results (outcomes, error kinds, roles, versions
//! relative to the start, list contents), so a consumer's test on the fake means what it says.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use wrapt_boards_api::{
    AddBoardMember, BoardFilter, BoardMemberPatch, BoardPatch, BoardRecord, BoardRole, BoardSort,
    BoardVisibility, BoardsError, BoardsService, CreateBoard, DuplicateBoard, FakeBoards,
    ListBoards, SaveAsTemplate, TemplateKind,
};
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Version};

use crate::support::{ADMIN, Fx, GUEST, role_of, user};

const OWNER: u128 = 2;
const EDITOR: u128 = 3;
const VIEWER: u128 = 5;
const OUTSIDER: u128 = 6;

/// The same session context for both services: the user's id is their one principal id.
fn cx(fx: &Fx, n: u128) -> Ctx {
    let mut principal = Principal::new(user(n), role_of(n), PrincipalKind::Session);
    principal.principal_ids = vec![user(n).as_uuid()];
    let clock: Arc<dyn Clock> = fx.clock.clone();
    Ctx::builder(
        Actor::User {
            user_id: principal.user_id,
        },
        principal,
        clock,
    )
    .build()
    .unwrap()
}

/// A result as a line of the trace: the error kind, never its text or ids.
fn kind<T>(result: &Result<T, BoardsError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(BoardsError::NotFound) => "NotFound",
        Err(BoardsError::Forbidden) => "Forbidden",
        Err(BoardsError::Denied(_)) => "Denied",
        Err(BoardsError::VersionConflict { .. }) => "VersionConflict",
        Err(BoardsError::PreconditionRequired) => "PreconditionRequired",
        Err(BoardsError::Invalid(_)) => "Invalid",
        Err(BoardsError::CursorMismatch) => "CursorMismatch",
        Err(BoardsError::Conflict(_)) => "Conflict",
        Err(BoardsError::Disabled) => "Disabled",
        Err(BoardsError::Unavailable) => "Unavailable",
        Err(BoardsError::EditConflict(_)) => "EditConflict",
        Err(BoardsError::RateLimited { .. }) => "RateLimited",
        Err(BoardsError::IdempotencyKeyReused) => "IdempotencyKeyReused",
        Err(BoardsError::ProjectRequired) => "ProjectRequired",
        Err(BoardsError::ProjectModuleDisabled) => "ProjectModuleDisabled",
        Err(BoardsError::ProjectArchived) => "ProjectArchived",
    }
}

struct Trace(Vec<String>);

impl Trace {
    fn note(&mut self, what: &str, line: impl std::fmt::Display) {
        self.0.push(format!("{what}: {line}"));
    }

    fn call<T>(&mut self, what: &str, result: &Result<T, BoardsError>) {
        self.note(what, kind(result));
    }

    fn board(&mut self, what: &str, result: &Result<BoardRecord, BoardsError>, base: Version) {
        match result {
            Ok(b) => self.note(
                what,
                format!(
                    "ok title={:?} desc={:?} vis={} org={} role={:?} starred={} opened={} \
                     archived={} deleted={} template={} dv={} owner={} source={:?}",
                    b.title,
                    b.description,
                    b.visibility.as_str(),
                    b.org_role.as_str(),
                    b.my_role.map(BoardRole::as_str),
                    b.starred,
                    b.last_opened_at.is_some(),
                    b.archived_at.is_some(),
                    b.deleted_at.is_some(),
                    b.is_template,
                    b.version.get() - base.get(),
                    b.owner_id == user(OWNER),
                    b.source.as_ref().and_then(|s| s["kind"].as_str()),
                ),
            ),
            Err(e) => self.note(what, kind(&Err::<(), _>(e.clone()))),
        }
    }
}

async fn titles(svc: &dyn BoardsService, cx: &Ctx, query: ListBoards) -> String {
    match svc.list(cx, query).await {
        Ok(page) => format!(
            "{:?} next={}",
            page.items
                .iter()
                .map(|b| b.title.as_str())
                .collect::<Vec<_>>(),
            page.next_cursor.is_some()
        ),
        Err(e) => kind(&Err::<(), _>(e)).to_owned(),
    }
}

fn filter(f: BoardFilter) -> ListBoards {
    ListBoards {
        filter: f,
        sort: BoardSort::Title,
        ..ListBoards::default()
    }
}

async fn create(svc: &dyn BoardsService, cx: &Ctx, title: &str) -> BoardRecord {
    svc.create(
        cx,
        CreateBoard {
            title: Some(title.to_owned()),
            ..CreateBoard::default()
        },
    )
    .await
    .unwrap()
}

async fn lifecycle(fx: &Fx, svc: &dyn BoardsService) -> Vec<String> {
    let mut t = Trace(Vec::new());
    let owner = cx(fx, OWNER);
    let made = svc
        .create(
            &owner,
            CreateBoard {
                title: Some("  Retro  ".to_owned()),
                description: Some("Sprint 4".to_owned()),
                ..CreateBoard::default()
            },
        )
        .await;
    t.board("create", &made, Version::INITIAL);
    let board = made.unwrap();
    let v0 = board.version;
    for (what, title) in [
        ("blank title", "   ".to_owned()),
        ("long title", "x".repeat(256)),
    ] {
        let r = svc
            .create(
                &owner,
                CreateBoard {
                    title: Some(title),
                    ..CreateBoard::default()
                },
            )
            .await;
        t.call(what, &r);
    }
    let r = svc
        .create(
            &owner,
            CreateBoard {
                org_role: Some(BoardRole::Owner),
                ..CreateBoard::default()
            },
        )
        .await;
    t.call("org role owner", &r);
    t.board("get", &svc.get(&owner, &board.key).await, v0);
    t.call("get unknown", &svc.get(&owner, "B-99999999").await);
    t.call("get nonsense", &svc.get(&owner, "nonsense").await);

    let patch = |title: &str| BoardPatch {
        title: Some(title.to_owned()),
        ..BoardPatch::default()
    };
    let stale = Version::try_from(v0.get() + 5).unwrap();
    t.call(
        "stale update",
        &svc.update(&owner, &board.key, patch("Nope"), Some(stale))
            .await,
    );
    t.board(
        "rename",
        &svc.update(&owner, &board.key, patch("Retro 4"), Some(v0))
            .await,
        v0,
    );
    t.board(
        "rename again",
        &svc.update(&owner, &board.key, patch("Retro 4"), None).await,
        v0,
    );
    t.call(
        "long description",
        &svc.update(
            &owner,
            &board.key,
            BoardPatch {
                description: Some("d".repeat(10_001)),
                ..BoardPatch::default()
            },
            None,
        )
        .await,
    );

    t.call("star", &svc.star(&owner, &board.key, true).await);
    t.call("opened", &svc.opened(&owner, &board.key).await);
    t.board("get after star", &svc.get(&owner, &board.key).await, v0);
    t.note(
        "starred",
        titles(svc, &owner, filter(BoardFilter::Starred)).await,
    );
    t.call("unstar", &svc.star(&owner, &board.key, false).await);

    let second = create(svc, &owner, "Alpha plan").await;
    t.note("all", titles(svc, &owner, filter(BoardFilter::All)).await);
    t.note("mine", titles(svc, &owner, filter(BoardFilter::Mine)).await);
    t.note(
        "search",
        titles(
            svc,
            &owner,
            ListBoards {
                q: Some("RETRO".to_owned()),
                ..filter(BoardFilter::All)
            },
        )
        .await,
    );
    t.note(
        "page 1",
        titles(
            svc,
            &owner,
            ListBoards {
                limit: Some(1),
                ..filter(BoardFilter::All)
            },
        )
        .await,
    );
    t.call(
        "limit 0",
        &svc.list(
            &owner,
            ListBoards {
                limit: Some(0),
                ..ListBoards::default()
            },
        )
        .await,
    );

    let archived = svc.archive(&owner, &board.key, None).await;
    t.board("archive", &archived, v0);
    t.note(
        "all after archive",
        titles(svc, &owner, filter(BoardFilter::All)).await,
    );
    t.note(
        "archived",
        titles(svc, &owner, filter(BoardFilter::Archived)).await,
    );
    t.call(
        "update archived",
        &svc.update(&owner, &board.key, patch("Late"), None).await,
    );
    t.board(
        "unarchive",
        &svc.unarchive(&owner, &board.key, None).await,
        v0,
    );

    t.board(
        "duplicate",
        &svc.duplicate(&owner, &board.key, DuplicateBoard::default())
            .await,
        Version::INITIAL,
    );
    t.note(
        "after copy",
        titles(svc, &owner, filter(BoardFilter::All)).await,
    );

    t.call("delete", &svc.delete(&owner, &second.key, None).await);
    t.call("get trashed", &svc.get(&owner, &second.key).await);
    t.note(
        "trash",
        titles(svc, &owner, filter(BoardFilter::Trash)).await,
    );
    t.call("delete again", &svc.delete(&owner, &second.key, None).await);
    t.board(
        "restore",
        &svc.restore(&owner, &second.key).await,
        second.version,
    );
    t.board(
        "get restored",
        &svc.get(&owner, &second.key).await,
        second.version,
    );

    let template = svc
        .save_as_template(&owner, &board.key, SaveAsTemplate::default())
        .await;
    t.board("save as template", &template, Version::INITIAL);
    let company: Vec<String> = svc
        .templates(&owner)
        .await
        .unwrap()
        .into_iter()
        .filter(|t| t.kind == TemplateKind::Company)
        .map(|t| format!("{}/{}/{}", t.title, t.category, t.editable))
        .collect();
    t.note("company templates", format!("{company:?}"));
    t.note(
        "templates filter",
        titles(svc, &owner, filter(BoardFilter::Templates)).await,
    );
    t.0
}

async fn sharing(fx: &Fx, svc: &dyn BoardsService) -> Vec<String> {
    let mut t = Trace(Vec::new());
    let owner = cx(fx, OWNER);
    let viewer = cx(fx, VIEWER);
    let outsider = cx(fx, OUTSIDER);
    let admin = cx(fx, ADMIN);
    let guest = cx(fx, GUEST);
    let board = svc
        .create(
            &owner,
            CreateBoard {
                title: Some("Private".to_owned()),
                visibility: Some(BoardVisibility::Restricted),
                ..CreateBoard::default()
            },
        )
        .await
        .unwrap();
    let key = board.key.as_str();
    let v0 = board.version;
    let rename = |title: &str| BoardPatch {
        title: Some(title.to_owned()),
        ..BoardPatch::default()
    };

    t.call("outsider get", &svc.get(&outsider, key).await);
    t.call("admin get restricted", &svc.get(&admin, key).await);
    t.note(
        "outsider list",
        titles(svc, &outsider, filter(BoardFilter::All)).await,
    );
    let added = svc
        .add_member(
            &owner,
            key,
            AddBoardMember {
                principal: user(VIEWER).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await;
    t.call("add viewer", &added);
    t.call(
        "add viewer again",
        &svc.add_member(
            &owner,
            key,
            AddBoardMember {
                principal: user(VIEWER).as_uuid(),
                role: BoardRole::Editor,
            },
        )
        .await,
    );
    t.call(
        "add owner",
        &svc.add_member(
            &owner,
            key,
            AddBoardMember {
                principal: user(OWNER).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await,
    );
    t.board("viewer get", &svc.get(&viewer, key).await, v0);
    t.call(
        "viewer rename",
        &svc.update(&viewer, key, rename("X"), None).await,
    );
    t.call("viewer star", &svc.star(&viewer, key, true).await);
    t.call(
        "viewer add",
        &svc.add_member(
            &viewer,
            key,
            AddBoardMember {
                principal: user(OUTSIDER).as_uuid(),
                role: BoardRole::Viewer,
            },
        )
        .await,
    );
    t.call("viewer versions", &svc.versions(&viewer, key).await);
    t.call(
        "viewer version",
        &svc.create_version(&viewer, key, "v").await,
    );
    t.call("viewer archive", &svc.archive(&viewer, key, None).await);
    t.call("viewer delete", &svc.delete(&viewer, key, None).await);
    t.note(
        "members",
        format!(
            "{:?}",
            svc.members(&owner, key)
                .await
                .unwrap()
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>()
        ),
    );

    let promoted = svc
        .update_member(
            &owner,
            key,
            user(VIEWER).as_uuid(),
            BoardMemberPatch {
                role: BoardRole::Editor,
            },
        )
        .await;
    t.call("promote", &promoted);
    t.board(
        "editor rename",
        &svc.update(&viewer, key, rename("Renamed"), None).await,
        v0,
    );
    t.call(
        "editor sharing",
        &svc.update(
            &viewer,
            key,
            BoardPatch {
                visibility: Some(BoardVisibility::Org),
                ..BoardPatch::default()
            },
            None,
        )
        .await,
    );
    t.call(
        "editor removes other",
        &svc.remove_member(&viewer, key, user(EDITOR).as_uuid())
            .await,
    );
    t.call(
        "update unknown member",
        &svc.update_member(
            &owner,
            key,
            user(EDITOR).as_uuid(),
            BoardMemberPatch {
                role: BoardRole::Viewer,
            },
        )
        .await,
    );
    t.call(
        "change owner role",
        &svc.update_member(
            &owner,
            key,
            user(OWNER).as_uuid(),
            BoardMemberPatch {
                role: BoardRole::Viewer,
            },
        )
        .await,
    );

    // Versions: editors write them, labels are checked, newest first.
    t.call("blank label", &svc.create_version(&viewer, key, "  ").await);
    let first = svc.create_version(&viewer, key, "first").await;
    t.call("version one", &first);
    let second = svc.create_version(&owner, key, "second").await;
    t.call("version two", &second);
    t.note(
        "versions",
        format!(
            "{:?}",
            svc.versions(&owner, key)
                .await
                .unwrap()
                .iter()
                .map(|v| (v.label.clone(), v.kind.as_str()))
                .collect::<Vec<_>>()
        ),
    );
    t.call(
        "restore version",
        &svc.restore_version(&owner, key, first.as_ref().unwrap().id)
            .await,
    );
    t.call(
        "restore unknown version",
        &svc.restore_version(&owner, key, uuid::Uuid::from_u128(7))
            .await,
    );
    t.call(
        "delete version",
        &svc.delete_version(&viewer, key, first.unwrap().id).await,
    );
    t.call(
        "delete unknown version",
        &svc.delete_version(&viewer, key, uuid::Uuid::from_u128(7))
            .await,
    );

    // The member leaves; a restricted board then does not exist for them.
    t.call(
        "leave",
        &svc.remove_member(&viewer, key, user(VIEWER).as_uuid())
            .await,
    );
    t.call("get after leaving", &svc.get(&viewer, key).await);

    // A copy of a restricted board keeps its people (as editors at most) and the caller owns it.
    let copy = svc
        .duplicate(&viewer_again(fx), key, DuplicateBoard::default())
        .await;
    t.call("copy as stranger", &copy);
    let copy = svc.duplicate(&owner, key, DuplicateBoard::default()).await;
    t.board("copy restricted", &copy, Version::INITIAL);
    t.note(
        "copy members",
        format!(
            "{:?}",
            svc.members(&owner, &copy.unwrap().key)
                .await
                .unwrap()
                .iter()
                .map(|m| m.role.as_str())
                .collect::<Vec<_>>()
        ),
    );

    // Opening the board to the organisation.
    let opened = svc
        .update(
            &owner,
            key,
            BoardPatch {
                visibility: Some(BoardVisibility::Org),
                ..BoardPatch::default()
            },
            None,
        )
        .await;
    t.board("open to org", &opened, v0);
    t.board("outsider get org", &svc.get(&outsider, key).await, v0);
    t.board("admin get org", &svc.get(&admin, key).await, v0);
    t.call("guest get org", &svc.get(&guest, key).await);
    t.call(
        "org role viewer",
        &svc.update(
            &owner,
            key,
            BoardPatch {
                org_role: Some(BoardRole::Viewer),
                ..BoardPatch::default()
            },
            None,
        )
        .await,
    );
    t.call(
        "outsider rename",
        &svc.update(&outsider, key, rename("Y"), None).await,
    );
    t.call(
        "org role owner",
        &svc.update(
            &owner,
            key,
            BoardPatch {
                org_role: Some(BoardRole::Owner),
                ..BoardPatch::default()
            },
            None,
        )
        .await,
    );
    t.call("outsider delete", &svc.delete(&outsider, key, None).await);
    t.call("admin archive", &svc.archive(&admin, key, None).await);
    t.0
}

fn viewer_again(fx: &Fx) -> Ctx {
    cx(fx, VIEWER)
}

#[tokio::test]
async fn the_fake_and_the_real_service_leave_the_same_trace() {
    let fx = Fx::new().await;
    let fake = FakeBoards::new();
    let real = fx.service.clone();
    for (name, journey) in [("lifecycle", 0), ("sharing", 1)] {
        let (a, b) = if journey == 0 {
            (lifecycle(&fx, &*real).await, lifecycle(&fx, &fake).await)
        } else {
            (sharing(&fx, &*real).await, sharing(&fx, &fake).await)
        };
        assert!(a.len() > 20, "{name} records something: {a:?}");
        for (i, (real_line, fake_line)) in a.iter().zip(&b).enumerate() {
            assert_eq!(real_line, fake_line, "{name}, step {i}");
        }
        assert_eq!(a.len(), b.len(), "{name}");
    }
}
