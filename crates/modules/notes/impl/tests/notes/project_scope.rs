//! PJ3 (ADR-0112): Notes per project, through the service. Two fictional projects (`alpha`,
//! `beta`): a member of one, a member of both, a person in none, a workspace admin (`All`), a
//! `prj:`-narrowed token and an agent bound to one project; create defaults and errors, the
//! archived and module-off rules, the in-space move across projects, events and graph rows that
//! carry the project, and the collaboration operations' authorization.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{ModuleOff, PrincipalKind, ProjectSet};
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_notes::collab::{Caller, DocOps, DocRequest, OpError};
use wrapt_notes_api::{CreateSpace, MoveNote, Note, NotesError, Space, SpaceKind};

use crate::support::collab::{Collab, fast};
use crate::support::pages::create;
use crate::support::{ADMIN, Fx, agent, user};

const ANN: u128 = 2;
const BEN: u128 = 3;
const CAT: u128 = 4;
const DAN: u128 = 5;

const FIRST: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de01);

struct World {
    fx: Fx,
    alpha: Uuid,
    beta: Uuid,
}

impl World {
    async fn new() -> Self {
        let fx = Fx::new().await;
        let alpha = fx.add_project("alpha", "Alpha").await;
        let beta = fx.add_project("beta", "Beta").await;
        Self { fx, alpha, beta }
    }

    /// `n` reaching exactly `projects` (isolation on for them).
    async fn scoped(&self, n: u128, projects: &[Uuid]) -> Ctx {
        let principal = self.fx.cx_of(n).await.principal().clone();
        self.fx
            .cx(principal.with_projects(ProjectSet::list(projects.iter().copied())))
    }

    async fn admin_all(&self) -> Ctx {
        let principal = self.fx.cx_of(ADMIN).await.principal().clone();
        self.fx.cx(principal.with_projects(ProjectSet::All))
    }

    /// A workspace space in `project`, made by the organisation admin (isolation off for her).
    async fn space(&self, name: &str, project: &str) -> Space {
        let cx = self.fx.cx_of(ADMIN).await;
        self.fx
            .service
            .create_space(
                &cx,
                CreateSpace {
                    name: name.to_owned(),
                    icon: None,
                    kind: SpaceKind::Workspace,
                    default_role: None,
                    default_agent_policy: None,
                    project: Some(project.to_owned()),
                },
            )
            .await
            .unwrap()
    }

    async fn page(&self, space: &Space, title: &str) -> Note {
        let cx = self.fx.cx_of(ADMIN).await;
        self.fx
            .service
            .create(&cx, create(space, None, title))
            .await
            .unwrap()
    }
}

fn names(spaces: &[Space]) -> Vec<String> {
    let mut names: Vec<String> = spaces
        .iter()
        .filter(|s| s.kind == SpaceKind::Workspace)
        .map(|s| s.name.clone())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn a_space_and_a_page_without_a_project_belong_to_the_first_project() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(ADMIN).await;
    let space = fx.workspace("Fictional first").await;
    assert_eq!(space.project.as_ref().unwrap().slug, "default");
    assert_eq!(space.project.as_ref().unwrap().id, FIRST);
    let note = fx
        .service
        .create(&cx, create(&space, None, "Fictional page"))
        .await
        .unwrap();
    let project = note.project.expect("the page names its project");
    assert_eq!((project.id, project.name.as_str()), (FIRST, "Default"));
    let read = fx.service.get(&cx, &note.key).await.unwrap();
    assert_eq!(read.project.unwrap().slug, "default");
}

#[tokio::test]
async fn project_ids_ride_on_events_and_graph_rows() {
    let w = World::new().await;
    let space = w.space("Alpha space", "alpha").await;
    let note = w.page(&space, "Alpha page").await;
    assert_eq!(note.project.as_ref().unwrap().id, w.alpha);
    let events: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT type, acl->>'project_id' FROM events.outbox
         WHERE type IN ('notes.space.created', 'notes.note.created') ORDER BY occurred_at, id",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        events,
        [
            ("notes.space.created".to_owned(), Some(w.alpha.to_string())),
            ("notes.note.created".to_owned(), Some(w.alpha.to_string())),
        ]
    );
    let rows: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = ANY($1) ORDER BY id")
            .bind([space.id.as_uuid(), note.id.as_uuid()].to_vec())
            .fetch_all(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [Some(w.alpha), Some(w.alpha)]
            .map(Some)
            .map(Option::flatten)
    );
    let note_row: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM notes.note WHERE id = $1")
            .bind(note.id.as_uuid())
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        note_row,
        Some(w.alpha),
        "the page carries its space's project"
    );
}

#[tokio::test]
async fn members_non_members_admins_tokens_and_agents_see_their_projects_only() {
    let w = World::new().await;
    let a = w.space("Alpha space", "alpha").await;
    let b = w.space("Beta space", "beta").await;
    let (pa, pb) = (
        w.page(&a, "Alpha page").await,
        w.page(&b, "Beta page").await,
    );

    // Ann reaches alpha, Ben beta, Cat both, Dan nothing, the admin everything.
    let ann = w.scoped(ANN, &[w.alpha]).await;
    let ben = w.scoped(BEN, &[w.beta]).await;
    let cat = w.scoped(CAT, &[w.alpha, w.beta]).await;
    let dan = w.scoped(DAN, &[]).await;
    let admin = w.admin_all().await;
    let service = &w.fx.service;

    for (who, expected) in [
        (&ann, vec!["Alpha space"]),
        (&ben, vec!["Beta space"]),
        (&cat, vec!["Alpha space", "Beta space"]),
        (&dan, vec![]),
        (&admin, vec!["Alpha space", "Beta space"]),
    ] {
        let listed = service.list_spaces(who).await.unwrap();
        assert_eq!(names(&listed), expected);
    }

    // get and tree
    assert_eq!(
        service.get(&ann, &pa.key).await.unwrap().title,
        "Alpha page"
    );
    assert_eq!(
        service.get(&ann, &pb.key).await.unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        service.get(&dan, &pa.key).await.unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(service.get(&cat, &pb.key).await.unwrap().title, "Beta page");
    assert_eq!(
        service.get(&admin, &pb.key).await.unwrap().title,
        "Beta page"
    );
    assert_eq!(service.tree(&ann, a.id).await.unwrap().len(), 1);
    assert_eq!(
        service.tree(&ann, b.id).await.unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        service.tree(&dan, a.id).await.unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(service.tree(&admin, b.id).await.unwrap().len(), 1);

    // a token narrowed to alpha (a `prj:` scope resolves to the project list) and an agent bound
    // to alpha read exactly what Ann reads
    let token = {
        let principal = w.fx.cx_of(BEN).await.principal().clone();
        let mut p = principal.with_projects(ProjectSet::All.restrict_to(&[w.alpha]));
        p.kind = PrincipalKind::Pat;
        w.fx.cx(p)
    };
    assert_eq!(
        service.get(&token, &pa.key).await.unwrap().title,
        "Alpha page"
    );
    assert_eq!(
        service.get(&token, &pb.key).await.unwrap_err(),
        NotesError::NotFound
    );
    let (actor, principal) = agent(ANN);
    let bound = {
        let clock: Arc<dyn wrapt_core::time::Clock> = w.fx.clock.clone();
        Ctx::builder(
            actor,
            principal.with_projects(ProjectSet::list([w.alpha])),
            clock,
        )
        .build()
        .unwrap()
    };
    assert_eq!(
        service.get(&bound, &pa.key).await.unwrap().title,
        "Alpha page"
    );
    assert_eq!(
        service.get(&bound, &pb.key).await.unwrap_err(),
        NotesError::NotFound
    );

    // writes in a project the caller does not reach are the same 404
    assert_eq!(
        service
            .create(&ann, create(&b, None, "Sneaky"))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        service
            .update(&ann, &pb.key, Default::default(), None)
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    let made = service
        .create(&ann, create(&a, None, "Ann's page"))
        .await
        .unwrap();
    assert_eq!(made.project.unwrap().slug, "alpha");
}

#[tokio::test]
async fn create_defaults_and_errors() {
    let w = World::new().await;
    let service = &w.fx.service;
    let space_in = |project: Option<&str>| CreateSpace {
        name: "Fictional".to_owned(),
        icon: None,
        kind: SpaceKind::Restricted,
        default_role: None,
        default_agent_policy: None,
        project: project.map(str::to_owned),
    };
    // one project: it is the default; several: the caller must choose
    let ann = w.scoped(ANN, &[w.alpha]).await;
    let cat = w.scoped(CAT, &[w.alpha, w.beta]).await;
    let made = service.create_space(&ann, space_in(None)).await.unwrap();
    assert_eq!(made.project.clone().unwrap().slug, "alpha");
    let error = service
        .create_space(&cat, space_in(None))
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::ProjectRequired);
    assert_eq!(error.error_code(), ErrorCode::ProjectRequired);
    let named = service
        .create_space(&cat, space_in(Some("beta")))
        .await
        .unwrap();
    assert_eq!(named.project.unwrap().slug, "beta");
    let by_id = service
        .create_space(&cat, space_in(Some(&w.alpha.to_string())))
        .await
        .unwrap();
    assert_eq!(by_id.project.unwrap().id, w.alpha);
    // unknown and unreachable projects are the same 404
    assert_eq!(
        service
            .create_space(&ann, space_in(Some("nope")))
            .await
            .unwrap_err(),
        NotesError::ProjectNotFound
    );
    assert_eq!(
        service
            .create_space(&ann, space_in(Some("beta")))
            .await
            .unwrap_err(),
        NotesError::ProjectNotFound
    );
    // a page belongs to its space's project: another one is a 422 with its own code
    let space = w.space("Alpha open", "alpha").await;
    let mut input = create(&space, None, "Mismatch");
    input.project = Some("beta".to_owned());
    let error = service.create(&cat, input).await.unwrap_err();
    let NotesError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(
        (errors[0].pointer.as_str(), errors[0].code.as_str()),
        ("/project", "notes.space_other_project")
    );
    let mut input = create(&space, None, "Same project");
    input.project = Some("alpha".to_owned());
    assert_eq!(
        service.create(&cat, input).await.unwrap().title,
        "Same project"
    );
}

#[tokio::test]
async fn system_producers_keep_working_until_isolation_is_on() {
    let w = World::new().await;
    let system = Ctx::system("notes.producer", w.fx.clock.clone());
    let make = || CreateSpace {
        name: "Fictional producer".to_owned(),
        icon: None,
        kind: SpaceKind::Workspace,
        default_role: None,
        default_agent_policy: None,
        project: None,
    };
    let space = w.fx.service.create_space(&system, make()).await.unwrap();
    assert_eq!(
        space.project.unwrap().id,
        FIRST,
        "isolation off: the first project"
    );
    w.fx.isolation(true).await;
    assert_eq!(
        w.fx.service
            .create_space(&system, make())
            .await
            .unwrap_err(),
        NotesError::ProjectRequired
    );
}

#[tokio::test]
async fn an_archived_project_is_read_only_and_a_disabled_module_is_not_found() {
    let w = World::new().await;
    let space = w.space("Alpha space", "alpha").await;
    let note = w.page(&space, "Alpha page").await;
    let service = &w.fx.service;
    let ann = w.scoped(ANN, &[w.alpha]).await;
    let made = service
        .create(&ann, create(&space, None, "Before"))
        .await
        .unwrap();

    w.fx.directory.archive(w.alpha);
    // reads still work
    assert_eq!(
        service.get(&ann, &note.key).await.unwrap().title,
        "Alpha page"
    );
    assert_eq!(service.tree(&ann, space.id).await.unwrap().len(), 2);
    // writes are 409
    assert_eq!(
        service
            .create(&ann, create(&space, None, "After"))
            .await
            .unwrap_err(),
        NotesError::ProjectArchived
    );
    assert_eq!(
        service
            .update(
                &ann,
                &made.key,
                wrapt_notes_api::NotePatch {
                    title: Some("Renamed".to_owned()),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap_err(),
        NotesError::ProjectArchived
    );
    assert_eq!(
        service.trash(&ann, &made.key).await.unwrap_err(),
        NotesError::ProjectArchived
    );
    assert_eq!(
        NotesError::ProjectArchived.error_code(),
        ErrorCode::ProjectArchived
    );
    // an unscoped caller (isolation off) is not blocked
    let open = w.fx.cx_of(ADMIN).await;
    service
        .update(&open, &made.key, Default::default(), None)
        .await
        .unwrap();

    // the module switched off in a project: not found, and no new space there
    let principal = w.fx.cx_of(CAT).await.principal().clone();
    let off = w.fx.cx(principal
        .with_projects(ProjectSet::list([w.beta]))
        .with_modules_off([ModuleOff {
            module: "notes".to_owned(),
            project: w.beta,
        }]));
    let beta = w.space("Beta space", "beta").await;
    let page = w.page(&beta, "Beta page").await;
    assert_eq!(
        service.get(&off, &page.key).await.unwrap_err(),
        NotesError::NotFound
    );
    assert_eq!(
        service.tree(&off, beta.id).await.unwrap_err(),
        NotesError::NotFound
    );
    let error = service
        .create_space(
            &off,
            CreateSpace {
                name: "Fictional".to_owned(),
                icon: None,
                kind: SpaceKind::Restricted,
                default_role: None,
                default_agent_policy: None,
                project: Some("beta".to_owned()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error, NotesError::ProjectModuleDisabled);
    assert_eq!(error.error_code(), ErrorCode::ProjectModuleDisabled);
}

#[tokio::test]
async fn the_in_space_move_never_crosses_projects() {
    let w = World::new().await;
    let a = w.space("Alpha space", "alpha").await;
    let a2 = w.space("Alpha second", "alpha").await;
    let b = w.space("Beta space", "beta").await;
    let note = w.page(&a, "Alpha page").await;
    let cat = w.scoped(CAT, &[w.alpha, w.beta]).await;
    let service = &w.fx.service;
    // inside the project: allowed
    let moved = service
        .move_note(
            &cat,
            &note.key,
            MoveNote {
                space_id: Some(a2.id),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(moved.space.id, a2.id);
    // to another project's space: 409 notes.cross_project_move
    let error = service
        .move_note(
            &cat,
            &note.key,
            MoveNote {
                space_id: Some(b.id),
                ..MoveNote::default()
            },
        )
        .await
        .unwrap_err();
    let NotesError::CodedConflict(errors) = &error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].code, "notes.cross_project_move");
    assert_eq!(error.error_code(), ErrorCode::Conflict);
    // an unreachable target space is the same 404 as ever, not a hint about its project
    let ann = w.scoped(ANN, &[w.alpha]).await;
    assert_eq!(
        service
            .move_note(
                &ann,
                &note.key,
                MoveNote {
                    space_id: Some(b.id),
                    ..MoveNote::default()
                },
            )
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    let row: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM notes.note WHERE id = $1")
        .bind(note.id.as_uuid())
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(row, Some(w.alpha), "the page stays in its project");
}

struct NoHooks;

#[async_trait::async_trait]
impl wrapt_notes::collab::CollabHooks for NoHooks {}

fn caller_of(cx: &Ctx) -> Caller {
    Caller::new(cx.actor().clone(), cx.principal().clone())
}

/// Collaboration authorization (ADR-0112): the ops path authorizes with the project predicate and
/// `decide_in_project`, through the leader and through the request queue alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collab_operations_are_project_aware() {
    let w = World::new().await;
    let a = w.space("Alpha space", "alpha").await;
    let b = w.space("Beta space", "beta").await;
    let (pa, pb) = (
        w.page(&a, "Alpha page").await,
        w.page(&b, "Beta page").await,
    );
    // the no-op test operation exists only while hooks are installed
    let mut config = fast();
    config.hooks = Some(Arc::new(NoHooks));
    let collab = Collab::leader(&w.fx.deps, config).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let queued = DocOps::queue_only(
        w.fx.test.db().clone(),
        w.fx.deps.clock.clone(),
        Duration::from_secs(5),
    );
    let noop = |tag: &str| DocRequest::NoopWrite {
        tag: tag.to_owned(),
    };
    let ann = caller_of(&w.scoped(ANN, &[w.alpha]).await);
    let (alpha_page, beta_page) = (pa.id.as_uuid(), pb.id.as_uuid());

    // a member of alpha edits alpha and does not know beta
    assert_eq!(
        ops.call(alpha_page, noop("ok"), &ann).await.unwrap(),
        json!({"noop": "ok"})
    );
    assert_eq!(
        ops.render_live(beta_page, &ann).await.unwrap_err(),
        OpError::NotFound
    );
    assert_eq!(
        ops.call(beta_page, noop("no"), &ann).await.unwrap_err(),
        OpError::NotFound
    );
    // the queue (a standby's or a worker's view) carries the caller's projects
    assert_eq!(
        queued.call(beta_page, noop("no"), &ann).await.unwrap_err(),
        OpError::NotFound
    );
    assert_eq!(
        queued.call(alpha_page, noop("ok"), &ann).await.unwrap(),
        json!({"noop": "ok"})
    );
    // an archived project reads but does not write
    w.fx.directory.archive(w.alpha);
    ops.render_live(alpha_page, &ann).await.unwrap();
    assert_eq!(
        ops.call(alpha_page, noop("late"), &ann).await.unwrap_err(),
        OpError::Forbidden
    );
    assert_eq!(
        queued
            .call(alpha_page, noop("late"), &ann)
            .await
            .unwrap_err(),
        OpError::Forbidden
    );
    // the module off in the project: the page is gone
    let principal = w.fx.cx_of(ANN).await.principal().clone();
    let off = Caller::new(
        Actor::User { user_id: user(ANN) },
        principal
            .with_projects(ProjectSet::list([w.alpha]))
            .with_modules_off([ModuleOff {
                module: "notes".to_owned(),
                project: w.alpha,
            }]),
    );
    assert_eq!(
        ops.render_live(alpha_page, &off).await.unwrap_err(),
        OpError::NotFound
    );
    // and a person whose project membership was removed no longer reaches the page
    let gone = caller_of(&w.scoped(ANN, &[w.beta]).await);
    assert_eq!(
        ops.render_live(alpha_page, &gone).await.unwrap_err(),
        OpError::NotFound
    );
}

/// Attachment upload and delete on a page of an archived project
/// are refused; reading still works.
#[tokio::test]
async fn an_archived_project_takes_no_attachment_upload_or_delete() {
    use wrapt_files_api::{AttachmentAction, Owner, PolicyDenial, Purpose, UploadFacts};
    let w = World::new().await;
    let space = w.space("Alpha space", "alpha").await;
    let note = w.page(&space, "Alpha page").await;
    let late = wrapt_notes::LateAttachments::new();
    assert!(late.set(w.fx.deps.clone()));
    let policy = wrapt_notes::attachment_policy(late);
    let owner = Owner {
        id: note.id.as_uuid(),
        reference: note.key.parse().unwrap(),
        module: "notes".to_owned(),
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: Vec::new(),
        data_class: None,
    };
    let upload = || {
        AttachmentAction::Upload(UploadFacts {
            purpose: Purpose::Attachment,
            size: 10,
            content_type: "image/png".to_owned(),
            filename: "fictional.png".to_owned(),
            verified: false,
        })
    };
    let ann = w.scoped(ANN, &[w.alpha]).await;
    assert_eq!(policy.authorize(&ann, &owner, upload()).await, Ok(()));
    w.fx.directory.archive(w.alpha);
    assert_eq!(
        policy.authorize(&ann, &owner, AttachmentAction::Read).await,
        Ok(())
    );
    assert_eq!(
        policy.authorize(&ann, &owner, upload()).await,
        Err(PolicyDenial::Forbidden)
    );
    assert_eq!(
        policy
            .authorize(&ann, &owner, AttachmentAction::Delete)
            .await,
        Err(PolicyDenial::Forbidden)
    );
}

/// Projects FU2 (T2b): a note creation declares its space's project, so a draft naming another
/// project is refused by the shell; an attachment has a target and declares nothing.
#[tokio::test]
async fn a_note_creation_declares_its_spaces_project() {
    use wrapt_notes::{LateEditHandler, write_handlers};
    use wrapt_shell_api::{ProposalClass, ProposalId, ProposalState, ProposalView};
    let w = World::new().await;
    let in_beta = w.space("Beta notes", "beta").await;
    let cx = w.admin_all().await;
    let late = LateEditHandler::new();
    late.set_deps(w.fx.deps.clone());
    let handlers = write_handlers(late);
    let view = |kind: &str, class, payload| ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class,
        state: ProposalState::Pending,
        target: None,
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    };
    let create = handlers
        .iter()
        .find(|h| h.kind() == "notes.create")
        .unwrap();
    let v = view(
        "notes.create",
        ProposalClass::EntityCreate,
        json!({"space_id": in_beta.id, "title": "Agent page", "markdown": "Body", "attach_to": []}),
    );
    assert_eq!(
        create.destination_project(&cx, &v).await.unwrap(),
        Some(w.beta)
    );
    // a person who cannot reach the space's project gets the same refusal as a direct create
    let outsider = w.scoped(BEN, &[w.alpha]).await;
    assert!(create.destination_project(&outsider, &v).await.is_err());
    let attach = handlers
        .iter()
        .find(|h| h.kind() == "notes.attach")
        .unwrap();
    let a = view(
        "notes.attach",
        ProposalClass::EntityPatch,
        json!({"op": "attach", "target": "N-1"}),
    );
    assert_eq!(attach.destination_project(&cx, &a).await.unwrap(), None);
}
