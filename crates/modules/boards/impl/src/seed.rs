//! The development seed (plan BD1b task 8): fictional boards created through the same service
//! as real callers. It is safe to run repeatedly: a board is found by its title and skipped.
//! Everything is fictional (`.example` domains).

use wrapt_boards_api::{
    AddBoardMember, BoardRole, BoardVisibility, BoardsError, BoardsService, CreateBoard, ListBoards,
};
use wrapt_core::Ctx;

use crate::BoardsDeps;

/// The retrospective of the fictional Harbor sprint, built from the built-in template.
const RETRO: &str = "Fictional Harbor sprint retrospective";
/// A blank planning board.
const LAUNCH: &str = "Fictional Harbor launch planning";
/// A restricted board for the leadership group.
const LEADERSHIP: &str = "Fictional leadership offsite";

async fn exists(service: &dyn BoardsService, cx: &Ctx, title: &str) -> Result<bool, BoardsError> {
    let page = service
        .list(
            cx,
            ListBoards {
                q: Some(title.to_owned()),
                ..ListBoards::default()
            },
        )
        .await?;
    Ok(page.items.iter().any(|b| b.title == title))
}

/// Seeds three boards as the seeded administrator: a sample retrospective from the built-in
/// `retro` template, a blank launch-planning board shared with a teammate when one exists, and
/// a restricted leadership board.
///
/// # Errors
/// A service validation, authorization or store failure; a partial seed can be rerun safely.
pub async fn seed(deps: &BoardsDeps, cx: &Ctx) -> Result<(), BoardsError> {
    let service = crate::service(deps.clone());
    let maya = cx.principal().user_id;
    if !exists(&*service, cx, RETRO).await? {
        service
            .create(
                cx,
                CreateBoard {
                    title: Some(RETRO.to_owned()),
                    description: Some(
                        "Start, Stop, Continue for the fictional Harbor preview sprint.".to_owned(),
                    ),
                    template: Some("retro".to_owned()),
                    ..CreateBoard::default()
                },
            )
            .await?;
    }
    if !exists(&*service, cx, LAUNCH).await? {
        let board = service
            .create(
                cx,
                CreateBoard {
                    title: Some(LAUNCH.to_owned()),
                    description: Some(
                        "Whiteboard for the fictional launch; ideas welcome.".to_owned(),
                    ),
                    ..CreateBoard::default()
                },
            )
            .await?;
        let tom = deps
            .identity
            .users_by_handle(&["tom"])
            .await
            .map_err(|e| BoardsError::from(crate::service::unavailable(e)))?
            .get("tom")
            .copied();
        if let Some(tom) = tom.filter(|tom| *tom != maya) {
            service
                .add_member(
                    cx,
                    &board.key,
                    AddBoardMember {
                        principal: tom.as_uuid(),
                        role: BoardRole::Editor,
                    },
                )
                .await?;
        }
    }
    if !exists(&*service, cx, LEADERSHIP).await? {
        service
            .create(
                cx,
                CreateBoard {
                    title: Some(LEADERSHIP.to_owned()),
                    description: Some("Agenda sketches; restricted to its members.".to_owned()),
                    visibility: Some(BoardVisibility::Restricted),
                    ..CreateBoard::default()
                },
            )
            .await?;
    }
    Ok(())
}
