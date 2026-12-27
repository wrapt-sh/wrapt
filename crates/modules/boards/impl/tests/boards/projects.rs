//! Boards adopts platform projects (PJ5 T8, ADR-0112): the expand columns and the N-1 contract,
//! the backfill, create and list by project, the project term on reads, the module-off gate,
//! folders per project, the collaboration and agent paths, the rollout report and the project on
//! the board events.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use serde_json::json;
use uuid::Uuid;
use wrapt_boards_api::{
    BoardPatch, BoardRecord, BoardShortcuts, BoardsAgent, BoardsError, CreateAgentBoard,
    CreateBoard, CreateBoardFolder, ListBoards,
};
use wrapt_collab::{CollabAuthority as _, Verdict};
use wrapt_core::Ctx;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::projects::FakeProjects;
use crate::support::{Fx, agent, user};

const MAYA: u128 = 2;
const BOB: u128 = 3;

/// A session context of `n` scoped to `projects` (isolation on), with `off` modules off there.
async fn scoped(f: &Fx, n: u128, projects: &[Uuid], off: &[(&str, Uuid)]) -> Ctx {
    let principal = f
        .identity
        .principal_for(user(n), wrapt_core::principal::PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    f.cx(FakeProjects::scoped(principal, projects, off))
}

async fn create_in(
    f: &Fx,
    cx: &Ctx,
    project: Option<&str>,
    title: &str,
) -> Result<BoardRecord, BoardsError> {
    f.service
        .create(
            cx,
            CreateBoard {
                title: Some(title.to_owned()),
                project: project.map(str::to_owned),
                ..CreateBoard::default()
            },
        )
        .await
}

fn list_query(project: Option<&str>) -> ListBoards {
    ListBoards {
        project: project.map(str::to_owned),
        ..ListBoards::default()
    }
}

async fn titles(f: &Fx, cx: &Ctx, project: Option<&str>) -> Result<Vec<String>, BoardsError> {
    let mut titles: Vec<String> = f
        .service
        .list(cx, list_query(project))
        .await?
        .items
        .into_iter()
        .map(|b| b.title)
        .collect();
    titles.sort();
    Ok(titles)
}

async fn stored_project(f: &Fx, key: &str) -> Option<Uuid> {
    let number: i64 = key.trim_start_matches("B-").parse().unwrap();
    sqlx::query_scalar("SELECT project_id FROM boards.board WHERE number = $1")
        .bind(number)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn folder_in(f: &Fx, cx: &Ctx, project: Option<&str>, name: &str) -> Uuid {
    f.service
        .create_folder(
            cx,
            CreateBoardFolder {
                name: name.to_owned(),
                project: project.map(str::to_owned),
            },
        )
        .await
        .unwrap()
        .id
}

/// Puts the boards tables back in their pre-contract shape (`project_id` nullable), so a test can
/// stage the rows an older release left behind: the backfill job still serves held tables and
/// resumability.
async fn pre_contract(f: &Fx) {
    for table in ["board", "folder"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE boards.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(f.test.admin())
        .await
        .unwrap();
    }
}

// ----- the expand columns and the previous release (N-1) ------------------------------------------

/// The insert of a board the previous release runs: no `project_id` in the column list.
const N1_INSERT_BOARD: &str = "INSERT INTO boards.board
    (id, number, title, description, owner_id, visibility, acl_principals, org_role, agent_policy,
     item_count, created_at, created_by, created_via, updated_at, updated_by, updated_via,
     is_template, template_kind)
    VALUES ($1, $2, 'Old board', '', $3, 'org', ARRAY[$3]::uuid[], 'editor', 'direct', 0,
            now(), $3, '{}'::jsonb, now(), $3, '{}'::jsonb, false, 'board')";

/// The insert of a folder the previous release runs.
const N1_INSERT_FOLDER: &str = "INSERT INTO boards.folder (id, name, created_at, updated_at)
    VALUES ($1, $2, now(), now())";

#[tokio::test]
async fn the_previous_release_inserts_and_reads_against_the_new_schema() {
    let f = Fx::new().await;
    let made = f.board(MAYA, "Written by N").await;
    // N-1 reads the row N wrote with the columns it knows.
    let old_read: String = sqlx::query_scalar(
        "SELECT title || visibility || org_role FROM boards.board WHERE id = $1",
    )
    .bind(made.id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(old_read.starts_with("Written by N"));
    // N-1 inserts a board and a folder with no project: after the contract step the database
    // refuses both loudly (not-null violation, the known N-1 limit of a contract, ADR-0003).
    let refused = |error: sqlx::Error| {
        error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()))
    };
    let error = sqlx::query(N1_INSERT_BOARD)
        .bind(Uuid::now_v7())
        .bind(990_i64)
        .bind(user(MAYA).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap_err();
    assert_eq!(refused(error).as_deref(), Some("23502"));
    let error = sqlx::query(N1_INSERT_FOLDER)
        .bind(Uuid::now_v7())
        .bind("Old folder")
        .execute(f.test.admin())
        .await
        .unwrap_err();
    assert_eq!(refused(error).as_deref(), Some("23502"));
    // N reads what it wrote and shows it while isolation is off.
    let cx = f.cx_of(MAYA).await;
    let all = titles(&f, &cx, None).await.unwrap();
    assert!(all.contains(&"Written by N".to_owned()), "{all:?}");
    // N writes the project on its own inserts.
    assert_eq!(
        stored_project(&f, &made.key).await,
        Some(DEFAULT_PROJECT_ID)
    );
    let fid = folder_in(&f, &cx, None, "New folder").await;
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM boards.folder WHERE id = $1")
            .bind(fid)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn the_backfill_sets_the_first_project_in_batches_and_can_be_run_again() {
    let f = Fx::new().await;
    pre_contract(&f).await;
    for n in 0..5_i64 {
        sqlx::query(N1_INSERT_BOARD)
            .bind(Uuid::now_v7())
            .bind(900 + n)
            .bind(user(MAYA).as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
        sqlx::query(N1_INSERT_FOLDER)
            .bind(Uuid::now_v7())
            .bind(format!("Folder {n}"))
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    f.pproject("Alpha").await;
    let alpha_board = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Stays")
        .await
        .unwrap();
    let alpha = stored_project(&f, &alpha_board.key).await.unwrap();
    let nulls = |table: &'static str| {
        let admin = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM boards.{table} WHERE project_id IS NULL"
            )))
            .fetch_one(&admin)
            .await
            .unwrap()
        }
    };
    assert_eq!(nulls("board").await, 5);
    assert_eq!(nulls("folder").await, 5);
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    // Two rows per batch: three transactions for five boards.
    assert_eq!(
        wrapt_boards::migrate_projects::backfill_boards(&f.deps, 2)
            .await
            .unwrap(),
        5
    );
    assert_eq!(
        wrapt_boards::migrate_projects::backfill_folders(&f.deps, 2)
            .await
            .unwrap(),
        5
    );
    assert_eq!(nulls("board").await, 0);
    assert_eq!(nulls("folder").await, 0);
    // Rows that have a project are never rewritten, and a second run changes nothing.
    assert_eq!(stored_project(&f, &alpha_board.key).await, Some(alpha));
    assert_eq!(
        wrapt_boards::migrate_projects::backfill_boards(&f.deps, 2)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        wrapt_boards::migrate_projects::backfill_folders(&f.deps, 2)
            .await
            .unwrap(),
        0
    );
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after, "keys and counts do not change");
}

// ----- create, list, project=all -------------------------------------------------------------------

#[tokio::test]
async fn a_board_is_created_in_the_named_project_and_the_list_filters_by_it() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx_of(MAYA).await;
    let in_alpha = create_in(&f, &cx, Some("alpha"), "In Alpha").await.unwrap();
    let by_id = create_in(&f, &cx, Some(&alpha.to_string()), "Also Alpha")
        .await
        .unwrap();
    let first = create_in(&f, &cx, None, "In Default").await.unwrap();
    assert_eq!(stored_project(&f, &in_alpha.key).await, Some(alpha));
    assert_eq!(stored_project(&f, &by_id.key).await, Some(alpha));
    assert_eq!(
        stored_project(&f, &first.key).await,
        Some(DEFAULT_PROJECT_ID),
        "no project means the first project while isolation is off"
    );
    assert_eq!(in_alpha.project_id, Some(alpha));
    // The graph entity is registered in the project.
    let graph: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
            .bind(in_alpha.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, Some(alpha));
    // Isolation off: no `project` is no filter; naming one filters; `all` is every project.
    assert_eq!(titles(&f, &cx, None).await.unwrap().len(), 3);
    assert_eq!(
        titles(&f, &cx, Some("alpha")).await.unwrap(),
        ["Also Alpha", "In Alpha"]
    );
    assert_eq!(
        titles(&f, &cx, Some("default")).await.unwrap(),
        ["In Default"]
    );
    assert_eq!(titles(&f, &cx, Some("all")).await.unwrap().len(), 3);
    // `project=all` is for lists, never for a create.
    let err = create_in(&f, &cx, Some("all"), "Nope").await.unwrap_err();
    assert!(matches!(err, BoardsError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn with_isolation_on_the_project_is_required_unless_the_caller_has_one() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let one = scoped(&f, MAYA, &[alpha], &[]).await;
    let two = scoped(&f, BOB, &[alpha, beta], &[]).await;
    let mine = create_in(&f, &one, None, "Mine").await.unwrap();
    assert_eq!(stored_project(&f, &mine.key).await, Some(alpha));
    assert_eq!(
        create_in(&f, &two, None, "Which").await.unwrap_err(),
        BoardsError::ProjectRequired
    );
    assert_eq!(
        f.service.list(&two, list_query(None)).await.unwrap_err(),
        BoardsError::ProjectRequired
    );
    create_in(&f, &two, Some("beta"), "In Beta").await.unwrap();
    assert_eq!(
        titles(&f, &two, Some("all")).await.unwrap(),
        ["In Beta", "Mine"]
    );
    assert_eq!(titles(&f, &two, Some("beta")).await.unwrap(), ["In Beta"]);
    assert_eq!(titles(&f, &one, None).await.unwrap(), ["Mine"]);
}

#[tokio::test]
async fn another_projects_board_is_invisible_and_a_non_member_gets_not_found() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let hidden = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Secret")
        .await
        .unwrap();
    let outsider = scoped(&f, BOB, &[beta], &[]).await;
    assert_eq!(
        f.service.get(&outsider, &hidden.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        f.service
            .update(&outsider, &hidden.key, BoardPatch::default(), None)
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        create_in(&f, &outsider, Some("alpha"), "Intruder")
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        f.service
            .list(&outsider, list_query(Some("alpha")))
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert!(titles(&f, &outsider, Some("all")).await.unwrap().is_empty());
    let insider = scoped(&f, MAYA, &[alpha], &[]).await;
    assert_eq!(
        f.service.get(&insider, &hidden.key).await.unwrap().title,
        "Secret"
    );
}

#[tokio::test]
async fn a_module_switched_off_in_the_project_is_not_found_and_an_archived_one_refuses_a_create() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let made = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Hidden")
        .await
        .unwrap();
    let off = scoped(&f, MAYA, &[alpha], &[("boards", alpha)]).await;
    assert_eq!(
        f.service.get(&off, &made.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        create_in(&f, &off, Some("alpha"), "x").await.unwrap_err(),
        BoardsError::ProjectModuleDisabled
    );
    assert_eq!(
        f.service
            .list(&off, list_query(Some("alpha")))
            .await
            .unwrap_err(),
        BoardsError::ProjectModuleDisabled
    );
    assert!(titles(&f, &off, Some("all")).await.unwrap().is_empty());
    f.projects.archive(alpha);
    assert_eq!(
        create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Late")
            .await
            .unwrap_err(),
        BoardsError::ProjectArchived
    );
}

#[tokio::test]
async fn a_copy_takes_its_sources_project() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx_of(MAYA).await;
    let src = create_in(&f, &cx, Some("alpha"), "Source").await.unwrap();
    let copy = f
        .service
        .duplicate(&cx, &src.key, wrapt_boards_api::DuplicateBoard::default())
        .await
        .unwrap();
    assert_eq!(stored_project(&f, &copy.key).await, Some(alpha));
}

// ----- folders -------------------------------------------------------------------------------------

#[tokio::test]
async fn folders_belong_to_a_project_names_stay_globally_unique_and_a_board_files_only_in_its_projects_folder()
 {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    f.pproject("Beta").await;
    let cx = f.cx_of(MAYA).await;
    let in_alpha = folder_in(&f, &cx, Some("alpha"), "Design").await;
    let in_beta = folder_in(&f, &cx, Some("beta"), "Ops").await;
    // Per-project unique names are PJ8: a second "Design" in another project is still refused.
    let dup = f
        .service
        .create_folder(
            &cx,
            CreateBoardFolder {
                name: "design".to_owned(),
                project: Some("beta".to_owned()),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(dup, BoardsError::Invalid(_)), "{dup:?}");
    let listed: Vec<String> = f
        .service
        .folders(&cx, Some("alpha"))
        .await
        .unwrap()
        .into_iter()
        .map(|x| x.name)
        .collect();
    assert_eq!(listed, ["Design"]);
    assert_eq!(f.service.folders(&cx, Some("all")).await.unwrap().len(), 2);
    assert_eq!(
        f.service.folders(&cx, Some("alpha")).await.unwrap()[0].project_id,
        Some(alpha)
    );
    // A board files in its own project's folder, not in another project's.
    let board = create_in(&f, &cx, Some("alpha"), "Plan").await.unwrap();
    let wrong = f
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                folder_id: Some(Some(in_beta)),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong, BoardsError::Invalid(_)), "{wrong:?}");
    let filed = f
        .service
        .update(
            &cx,
            &board.key,
            BoardPatch {
                folder_id: Some(Some(in_alpha)),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(filed.folder_id, Some(in_alpha));
    // A non-member of Beta does not see its folders.
    let outsider = scoped(&f, BOB, &[alpha], &[]).await;
    assert_eq!(
        f.service
            .folders(&outsider, Some("beta"))
            .await
            .unwrap_err(),
        BoardsError::NotFound
    );
    assert_eq!(
        f.service
            .folders(&outsider, Some("all"))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn shortcuts_stay_workspace_level() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = scoped(&f, MAYA, &[alpha], &[]).await;
    let saved = f
        .service
        .replace_shortcuts(&cx, BoardShortcuts::default())
        .await
        .unwrap();
    assert_eq!(f.service.shortcuts(&cx).await.unwrap(), saved);
}

// ----- collaboration and agents --------------------------------------------------------------------

#[tokio::test]
async fn the_collaboration_authority_refuses_a_board_of_a_project_the_caller_cannot_reach() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let board = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Shared canvas")
        .await
        .unwrap();
    let authority = wrapt_boards::collab::BoardsAuthority::new(
        f.test.db().clone(),
        f.clock.clone(),
        f.settings.clone(),
    );
    let id = board.id.as_uuid();
    let verdict = |principal| {
        let authority = &authority;
        async move { authority.verdicts(&principal, &[id]).await.unwrap()[&id].clone() }
    };
    let base = f
        .identity
        .principal_for(user(MAYA), wrapt_core::principal::PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    // Isolation off: open. A member of Alpha: open. Only Beta, or Boards off in Alpha: closed.
    assert!(matches!(verdict(base.clone()).await, Verdict::Open(_)));
    assert!(matches!(
        verdict(FakeProjects::scoped(base.clone(), &[alpha], &[])).await,
        Verdict::Open(_)
    ));
    assert!(matches!(
        verdict(FakeProjects::scoped(base.clone(), &[beta], &[])).await,
        Verdict::Closed(_)
    ));
    assert!(matches!(
        verdict(FakeProjects::scoped(base, &[alpha], &[("boards", alpha)])).await,
        Verdict::Closed(_)
    ));
}

#[tokio::test]
async fn an_archived_project_refuses_board_edits_and_collaboration_writes_and_still_reads() {
    use wrapt_collab::{AuthzError, Need};
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let cx = f.cx_of(MAYA).await;
    let board = create_in(&f, &cx, Some("alpha"), "Planning").await.unwrap();
    let rename = || BoardPatch {
        title: Some("Renamed".to_owned()),
        ..BoardPatch::default()
    };
    // Live: the edit works.
    f.service
        .update(&cx, &board.key, rename(), None)
        .await
        .unwrap();
    let authority = wrapt_boards::collab::BoardsAuthority::new(
        f.test.db().clone(),
        f.clock.clone(),
        f.settings.clone(),
    )
    .with_directory(f.deps.directory.clone());
    let id = board.id.as_uuid();
    let may_write = || async {
        match authority
            .verdicts(&cx.principal().clone(), &[id])
            .await
            .unwrap()[&id]
            .clone()
        {
            Verdict::Open(access) => access.may_write,
            Verdict::Closed(_) => panic!("closed"),
        }
    };
    let write_check = || async {
        let system = Ctx::system("boards.tests", f.clock.clone());
        let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_boards::SCHEMA, &system)
            .await
            .unwrap();
        let r = authority
            .authorize_in_tx(&mut tx, cx.principal(), id, Need::Write)
            .await;
        tx.rollback().await.unwrap();
        r
    };
    assert!(may_write().await);
    assert_eq!(write_check().await, Ok(()));
    f.projects.archive(alpha);
    // The edit is refused with 409 project.archived; the board still reads.
    assert_eq!(
        f.service
            .update(&cx, &board.key, rename(), None)
            .await
            .unwrap_err(),
        BoardsError::ProjectArchived
    );
    assert_eq!(
        f.service.get(&cx, &board.key).await.unwrap().title,
        "Renamed"
    );
    // The collaboration path: reads stay open, writes are refused.
    assert!(!may_write().await);
    assert_eq!(write_check().await, Err(AuthzError::Forbidden));
}

#[tokio::test]
async fn agent_tools_refuse_a_board_of_a_project_the_caller_cannot_reach_and_create_in_a_project() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let board = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Agent canvas")
        .await
        .unwrap();
    let svc: std::sync::Arc<dyn BoardsAgent> = wrapt_boards::boards_agent(f.deps.clone());
    let (actor, principal) = agent(MAYA);
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = f.clock.clone();
    let cx_for = |projects: &[Uuid]| {
        Ctx::builder(
            actor.clone(),
            FakeProjects::scoped(principal.clone(), projects, &[]),
            clock.clone(),
        )
        .build()
        .unwrap()
    };
    // The agent of a Beta-only grant cannot read or list the Alpha board.
    assert_eq!(
        svc.get(&cx_for(&[beta]), &board.key).await.unwrap_err(),
        BoardsError::NotFound
    );
    assert!(
        svc.list(&cx_for(&[beta]), list_query(Some("all")))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert!(svc.get(&cx_for(&[alpha]), &board.key).await.is_ok());
    // A board an agent creates lands in the project it names (a grant of one project needs none).
    let made = svc
        .create_board(
            &cx_for(&[alpha, beta]),
            CreateAgentBoard {
                project: Some("beta".to_owned()),
                ..CreateAgentBoard::default()
            },
            wrapt_boards_api::AgentWriteOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        stored_project(&f, made.reference.as_deref().unwrap()).await,
        Some(beta)
    );
}

#[tokio::test]
async fn a_board_creation_declares_the_project_its_payload_names() {
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let beta = f.pproject("Beta").await;
    let late = wrapt_boards::LateEditHandler::new();
    late.set_deps(f.deps.clone());
    let create = wrapt_boards::apply_handlers(late).pop().unwrap();
    assert_eq!(create.kind(), "boards.create");
    let (actor, principal) = agent(MAYA);
    let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = f.clock.clone();
    let cx_for = |projects: &[Uuid]| {
        Ctx::builder(
            actor.clone(),
            FakeProjects::scoped(principal.clone(), projects, &[]),
            clock.clone(),
        )
        .build()
        .unwrap()
    };
    let view = |payload| ProposalView {
        id: ProposalId::from_uuid(Uuid::now_v7()),
        key: "PC-1".parse().unwrap(),
        kind: "boards.create".to_owned(),
        class: ProposalClass::EntityCreate,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: actor.clone(),
        created_by: actor.user_id(),
    };
    let named = view(json!({"project": beta, "title": "Roadmap"}));
    assert_eq!(
        create
            .destination_project(&cx_for(&[alpha, beta]), &named)
            .await
            .unwrap(),
        Some(beta)
    );
    // a project the caller cannot reach is refused
    assert!(
        create
            .destination_project(&cx_for(&[alpha]), &named)
            .await
            .is_err()
    );
    // a payload of an older release names none: the shell decides
    let old = view(json!({"title": "Roadmap"}));
    assert_eq!(
        create
            .destination_project(&cx_for(&[alpha, beta]), &old)
            .await
            .unwrap(),
        None
    );
}

// ----- the rollout report ---------------------------------------------------------------------------

#[tokio::test]
async fn the_module_reports_adoption_only_when_the_backfills_are_done() {
    let f = Fx::new().await;
    let report = wrapt_boards::module_adoption(f.deps.clone());
    assert_eq!(report.module(), "boards");
    let board = f.board(MAYA, "Counted").await;
    folder_in(&f, &f.cx_of(MAYA).await, None, "Counted folder").await;
    // What a release before PJ5 left behind: a board, a folder and a graph row with no project.
    pre_contract(&f).await;
    sqlx::query("UPDATE boards.board SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE boards.folder SET project_id = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'boards'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let graph_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.entity WHERE module = 'boards'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 2 + graph_rows);
    wrapt_boards::migrate_projects::run(&f.deps).await.unwrap();
    assert!(report.project_adopted().await.unwrap());
    assert_eq!(report.count_unscoped().await.unwrap(), 0);
    let graph: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
            .bind(board.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, Some(DEFAULT_PROJECT_ID));
}

// ----- events carry the project --------------------------------------------------------------------

#[tokio::test]
async fn the_board_events_carry_the_boards_project_in_their_snapshot_and_activity() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let created = create_in(&f, &f.cx_of(MAYA).await, Some("alpha"), "Seen")
        .await
        .unwrap();
    let rows = f.events_of("boards.board.created").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["acl"]["project_id"],
        json!(alpha),
        "{}",
        rows[0]["acl"]
    );
    wrapt_testkit::events::drain(&f.events, f.test.db())
        .await
        .unwrap();
    let activity: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM events.activity WHERE subject_id = $1 ORDER BY occurred_at LIMIT 1",
    )
    .bind(created.id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(activity, Some(alpha));
}
