//! PJ6 T6: a draft and a send request live in a project (ADR-0112). The project comes from what
//! the mail is written from, else from the request's `project`, else the caller's only project;
//! a send request copies its draft's; the mail log feeds the CRM inside the request's project.
//! Isolation off keeps everything in the Default project. Needs `WRAPT_TEST_DATABASE_URL`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_crm_api::{CrmError, FeedOutcome, MailFact, MailFeed};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_graph::{Acl, NewEntity};
use wrapt_integrations_api::EmailState;
use wrapt_integrations_api::events::{ACTION_EXECUTED, ActionExecutedV1, ActionReceiptRef};
use wrapt_outreach_api::{
    CreateDraft, ListDrafts, OutreachError, OutreachSendBody, PREFIX, SourceInfo, SourceKind,
    SourceRef,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::support::apply_fx::ApplyFx;
use crate::support::projects::{Directory, HALCYON, MERIDIAN};
use crate::support::user;

fn command(key: &str, source: Option<SourceRef>) -> CreateDraft {
    CreateDraft {
        to: vec!["ana@acme.example".to_owned()],
        cc: Vec::new(),
        subject: "Hello from the example team".to_owned(),
        body_md: "Hi Ana, a short note.".to_owned(),
        source_ref: source,
        subject_refs: Vec::new(),
        on_behalf_of: None,
        idempotency_key: key.to_owned(),
        reason: None,
        confidence: None,
    }
}

fn person_source(reference: &str) -> SourceRef {
    SourceRef {
        kind: SourceKind::CrmPerson,
        reference: reference.to_owned(),
    }
}

/// Person `n` as a member of `projects` (isolation on).
fn scoped(fx: &ApplyFx, n: u128, projects: &[Uuid]) -> Ctx {
    let principal = Principal::new(user(n), Role::Member, PrincipalKind::Session)
        .with_projects(ProjectSet::list(projects.iter().copied()));
    Ctx::builder(
        Actor::User { user_id: user(n) },
        principal,
        fx.fx.clock.clone(),
    )
    .build()
    .unwrap()
}

/// The fixture with the projects directory wired and two projects registered.
async fn world() -> (ApplyFx, wrapt_outreach::OutreachDeps) {
    let fx = ApplyFx::new().await;
    let directory = Arc::new(Directory::default());
    directory.add(&fx.fx.test, HALCYON, "halcyon").await;
    directory.add(&fx.fx.test, MERIDIAN, "meridian").await;
    let mut deps = fx.deps.clone();
    deps.projects = Some(directory);
    (fx, deps)
}

/// A graph entity in `project`, standing in for the CRM person a mail is written from.
async fn entity_in(fx: &ApplyFx, project: Uuid) -> Uuid {
    let cx = fx.system();
    let id = Uuid::now_v7();
    let mut tx = Tx::begin(fx.fx.test.db(), wrapt_outreach::SCHEMA, &cx)
        .await
        .unwrap();
    fx.fx
        .graph
        .register_entity_in_project(
            &mut tx,
            NewEntity {
                id,
                prefix: PREFIX,
                title: "A person".to_owned(),
                chip_state: None,
                acl: Acl {
                    visibility: Visibility::Org,
                    principals: Vec::new(),
                    data_class: None,
                },
            },
            Some(project),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    id
}

fn from_entity(id: Uuid) -> Result<SourceInfo, wrapt_outreach_api::SourceError> {
    Ok(SourceInfo {
        visibility_ref: Some("P-5".to_owned()),
        visibility_entity_id: Some(id),
        data_classes: Vec::new(),
        campaign_ref: None,
    })
}

async fn draft_project(fx: &ApplyFx, key: &str) -> Option<Uuid> {
    query_scalar("SELECT project_id FROM outreach.draft WHERE number = $1")
        .bind(key.trim_start_matches("MD-").parse::<i64>().unwrap())
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap()
}

async fn entity_project(fx: &ApplyFx, key: &str) -> Option<Uuid> {
    query_scalar("SELECT project_id FROM graph.entity WHERE prefix = 'MD' AND number = $1")
        .bind(key.trim_start_matches("MD-").parse::<i64>().unwrap())
        .fetch_one(fx.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_draft_from_a_crm_person_in_project_b_carries_b() {
    let (fx, deps) = world().await;
    let entity = entity_in(&fx, MERIDIAN).await;
    fx.sources.set("P-5", from_entity(entity));
    let filed = wrapt_outreach::service(deps)
        .create_draft(
            &scoped(&fx, 1, &[HALCYON, MERIDIAN]),
            command("k1", Some(person_source("P-5"))),
        )
        .await
        .unwrap();
    assert_eq!(draft_project(&fx, &filed.draft).await, Some(MERIDIAN));
    assert_eq!(entity_project(&fx, &filed.draft).await, Some(MERIDIAN));
}

#[tokio::test]
async fn a_draft_with_no_source_and_a_two_project_caller_needs_a_project() {
    let (fx, deps) = world().await;
    let cx = scoped(&fx, 1, &[HALCYON, MERIDIAN]);
    let error = wrapt_outreach::service(deps.clone())
        .create_draft(&cx, command("k1", None))
        .await
        .unwrap_err();
    assert_eq!(error, OutreachError::Project(ErrorCode::ProjectRequired));
    // Naming it works, and is stored on the row and its entity.
    let filed = wrapt_outreach::testkit::service_in_project(deps.clone(), Some("meridian"))
        .create_draft(&cx, command("k1", None))
        .await
        .unwrap();
    assert_eq!(draft_project(&fx, &filed.draft).await, Some(MERIDIAN));
    assert_eq!(entity_project(&fx, &filed.draft).await, Some(MERIDIAN));
    // A caller with one project needs to name nothing.
    let only = wrapt_outreach::service(deps)
        .create_draft(&scoped(&fx, 2, &[HALCYON]), command("k2", None))
        .await
        .unwrap();
    assert_eq!(draft_project(&fx, &only.draft).await, Some(HALCYON));
}

#[tokio::test]
async fn a_send_request_copies_its_drafts_project() {
    let (fx, _deps) = world().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    let p = fx.proposal(1).await;
    sqlx::query("UPDATE outreach.draft SET project_id = $2 WHERE id = $1")
        .bind(p.draft)
        .bind(MERIDIAN)
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    fx.attempt(&p.view, 1).await.unwrap();
    let project: Option<Uuid> =
        query_scalar("SELECT project_id FROM outreach.send_request WHERE idempotency_key = $1")
            .bind(format!("proposal:{}", p.view.id.as_uuid()))
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(MERIDIAN));
}

#[tokio::test]
async fn a_person_send_from_a_source_in_project_b_carries_b() {
    let (fx, deps) = world().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    let entity = entity_in(&fx, MERIDIAN).await;
    fx.sources.set("P-5", from_entity(entity));
    let body = OutreachSendBody {
        to: vec!["ana@acme.example".to_owned()],
        cc: Vec::new(),
        subject: "Hello".to_owned(),
        body_md: "Hi".to_owned(),
        source_ref: Some(person_source("P-5")),
        subject_refs: Vec::new(),
    };
    let sent = wrapt_outreach::service(deps.clone())
        .send(&scoped(&fx, 1, &[HALCYON, MERIDIAN]), "key-1", body.clone())
        .await
        .unwrap();
    let project: Option<Uuid> =
        query_scalar("SELECT project_id FROM outreach.send_request WHERE id = $1")
            .bind(sent.request.id)
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(MERIDIAN));
    // No source, two projects: the project is required, and nothing was claimed or sent.
    let body = OutreachSendBody {
        source_ref: None,
        ..body
    };
    let error = wrapt_outreach::service(deps)
        .send(&scoped(&fx, 1, &[HALCYON, MERIDIAN]), "key-2", body)
        .await
        .unwrap_err();
    assert_eq!(error, OutreachError::Project(ErrorCode::ProjectRequired));
    assert_eq!(fx.mail.call_count(), 1);
}

#[tokio::test]
async fn lists_and_reads_stay_inside_the_callers_projects() {
    let (fx, deps) = world().await;
    let cx = scoped(&fx, 1, &[HALCYON, MERIDIAN]);
    let a = wrapt_outreach::testkit::service_in_project(deps.clone(), Some("halcyon"))
        .create_draft(&cx, command("ka", None))
        .await
        .unwrap();
    let b = wrapt_outreach::testkit::service_in_project(deps.clone(), Some("meridian"))
        .create_draft(&cx, command("kb", None))
        .await
        .unwrap();
    let keys = |list: wrapt_outreach_api::OutreachDraftList| -> Vec<String> {
        let mut keys: Vec<String> = list.items.into_iter().map(|d| d.key).collect();
        keys.sort();
        keys
    };
    let query = || ListDrafts::default();
    let mut both = vec![a.draft.clone(), b.draft.clone()];
    both.sort();
    // A list of a two-project caller names its project, or asks for all of them.
    assert_eq!(
        wrapt_outreach::service(deps.clone())
            .list_drafts(&cx, query())
            .await
            .unwrap_err(),
        OutreachError::Project(ErrorCode::ProjectRequired)
    );
    let all = wrapt_outreach::testkit::service_in_project(deps.clone(), Some("all"))
        .list_drafts(&cx, query())
        .await
        .unwrap();
    assert_eq!(keys(all), both);
    for (slug, wanted) in [("halcyon", &a.draft), ("meridian", &b.draft)] {
        let only = wrapt_outreach::testkit::service_in_project(deps.clone(), Some(slug))
            .list_drafts(&cx, query())
            .await
            .unwrap();
        assert_eq!(keys(only), std::slice::from_ref(wanted), "{slug}");
    }
    // A member of Halcyon only does not see Meridian's draft, by list or by key.
    let halcyon = scoped(&fx, 1, &[HALCYON]);
    let service = wrapt_outreach::service(deps.clone());
    assert_eq!(
        keys(service.list_drafts(&halcyon, query()).await.unwrap()),
        std::slice::from_ref(&a.draft)
    );
    assert_eq!(
        wrapt_outreach::testkit::service_in_project(deps.clone(), Some("meridian"))
            .list_drafts(&halcyon, query())
            .await
            .unwrap_err(),
        OutreachError::NotFound
    );
    assert_eq!(
        service.get_draft(&halcyon, &b.draft).await.unwrap_err(),
        OutreachError::NotFound
    );
    assert!(service.get_draft(&halcyon, &a.draft).await.is_ok());
}

#[tokio::test]
async fn with_isolation_off_everything_stays_in_the_default_project() {
    let (fx, deps) = world().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    let filed = wrapt_outreach::service(deps.clone())
        .create_draft(&fx.cx(1), command("k1", None))
        .await
        .unwrap();
    assert_eq!(
        draft_project(&fx, &filed.draft).await,
        Some(DEFAULT_PROJECT_ID)
    );
    assert_eq!(
        entity_project(&fx, &filed.draft).await,
        Some(DEFAULT_PROJECT_ID)
    );
    let sent = wrapt_outreach::service(deps)
        .send(
            &fx.cx(1),
            "key-1",
            OutreachSendBody {
                to: vec!["ana@acme.example".to_owned()],
                cc: Vec::new(),
                subject: "Hello".to_owned(),
                body_md: "Hi".to_owned(),
                source_ref: None,
                subject_refs: Vec::new(),
            },
        )
        .await
        .unwrap();
    let project: Option<Uuid> =
        query_scalar("SELECT project_id FROM outreach.send_request WHERE id = $1")
            .bind(sent.request.id)
            .fetch_one(fx.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(DEFAULT_PROJECT_ID));
}

/// A CRM feed that records the project each fact was applied in.
#[derive(Default)]
struct Feed(Mutex<Vec<(Option<Uuid>, MailFact)>>);

#[async_trait]
impl MailFeed for Feed {
    async fn apply(&self, _cx: &Ctx, fact: MailFact) -> Result<FeedOutcome, CrmError> {
        self.0.lock().unwrap().push((None, fact));
        Ok(FeedOutcome::Unmatched)
    }

    async fn apply_in(
        &self,
        _cx: &Ctx,
        fact: MailFact,
        project: Option<Uuid>,
    ) -> Result<FeedOutcome, CrmError> {
        self.0.lock().unwrap().push((project, fact));
        Ok(FeedOutcome::Unmatched)
    }
}

#[tokio::test]
async fn the_mail_log_feeds_the_crm_inside_the_requests_project() {
    let (fx, deps) = world().await;
    let feed = Arc::new(Feed::default());
    let late = wrapt_outreach::LateOutreach::new();
    late.set(deps);
    late.mail_feed().set(feed.clone());
    let module = ModuleEvents {
        schema: wrapt_outreach::SCHEMA,
        module: "integrations",
        emitter: Emitter::Module,
        events: vec![EventSpec::new(ACTION_EXECUTED).version::<ActionExecutedV1>(1)],
        describer: None,
    };
    let events = Events::builder()
        .module(module)
        .consumer(wrapt_outreach::mail_log_consumer(late))
        .build()
        .unwrap();
    // Two claims for two receipts, one in each project.
    let mut receipts = Vec::new();
    for (n, project) in [(1_i64, HALCYON), (2, MERIDIAN)] {
        let receipt = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO outreach.send_request (id, sender_user_id, idempotency_key, \
             request_fingerprint, to_addrs, subject, status, receipt_id, sender_name, project_id, \
             created_at, updated_at) \
             VALUES ($1, $2, $3, 'f', '{ana@acme.example}', 'Hello', 'sent', $4, 'Fictional', $5, \
             now(), now())",
        )
        .bind(Uuid::now_v7())
        .bind(user(1).as_uuid())
        .bind(format!("user:k{n}"))
        .bind(receipt.to_string())
        .bind(project)
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
        receipts.push(receipt);
    }
    let cx = fx.system();
    for receipt in &receipts {
        let payload = ActionExecutedV1 {
            kind: "email".to_owned(),
            provider: "google".to_owned(),
            receipt: ActionReceiptRef {
                id: *receipt,
                external_id: None,
                thread_id: None,
            },
            proposal_ref: None,
            source_ref: None,
            to: vec!["ana@acme.example".to_owned()],
            cc: Vec::new(),
            subject: "Hello".to_owned(),
            subject_refs: Vec::new(),
        };
        let mut tx = Tx::begin(fx.fx.test.db(), wrapt_outreach::SCHEMA, &cx)
            .await
            .unwrap();
        events
            .emit(
                &mut tx,
                EventDraft::new(
                    ACTION_EXECUTED,
                    Subject {
                        reference: "MD-1".parse::<Ref>().unwrap(),
                        id: Uuid::now_v7(),
                        version: None,
                    },
                    &payload,
                    AclSnapshot::org(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    wrapt_testkit::events::drain(&events, fx.fx.test.db())
        .await
        .unwrap();
    let seen = feed.0.lock().unwrap();
    let mut by_receipt: Vec<(Uuid, Option<Uuid>)> =
        seen.iter().map(|(p, f)| (f.receipt_id, *p)).collect();
    by_receipt.sort();
    let mut wanted = vec![(receipts[0], Some(HALCYON)), (receipts[1], Some(MERIDIAN))];
    wanted.sort();
    assert_eq!(by_receipt, wanted);
}

/// A world whose project MERIDIAN is archived.
async fn archived_world() -> (ApplyFx, wrapt_outreach::OutreachDeps) {
    let fx = ApplyFx::new().await;
    let directory = Arc::new(Directory::default());
    directory.add(&fx.fx.test, HALCYON, "halcyon").await;
    directory.add(&fx.fx.test, MERIDIAN, "meridian").await;
    directory.archive(MERIDIAN);
    let mut deps = fx.deps.clone();
    deps.projects = Some(directory);
    (fx, deps)
}

#[tokio::test]
async fn a_draft_from_a_source_in_an_archived_project_is_refused() {
    let (fx, deps) = archived_world().await;
    let entity = entity_in(&fx, MERIDIAN).await;
    fx.sources.set("P-5", from_entity(entity));
    let error = wrapt_outreach::service(deps)
        .create_draft(
            &scoped(&fx, 1, &[HALCYON, MERIDIAN]),
            command("k1", Some(person_source("P-5"))),
        )
        .await
        .unwrap_err();
    assert_eq!(error, OutreachError::Project(ErrorCode::ProjectArchived));
}

#[tokio::test]
async fn a_direct_send_from_a_source_in_an_archived_project_is_refused() {
    let (fx, deps) = archived_world().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    let entity = entity_in(&fx, MERIDIAN).await;
    fx.sources.set("P-5", from_entity(entity));
    let body = OutreachSendBody {
        to: vec!["ana@acme.example".to_owned()],
        cc: Vec::new(),
        subject: "Hello".to_owned(),
        body_md: "Hi".to_owned(),
        source_ref: Some(person_source("P-5")),
        subject_refs: Vec::new(),
    };
    let error = wrapt_outreach::service(deps)
        .send(&scoped(&fx, 1, &[HALCYON, MERIDIAN]), "key-1", body)
        .await
        .unwrap_err();
    assert_eq!(error, OutreachError::Project(ErrorCode::ProjectArchived));
    assert_eq!(fx.mail.call_count(), 0);
}

#[tokio::test]
async fn approving_a_pending_draft_in_an_archived_project_is_refused() {
    let (fx, deps) = archived_world().await;
    fx.connections.set(user(1), Some(EmailState::Enabled));
    let p = fx.proposal(1).await;
    sqlx::query("UPDATE outreach.draft SET project_id = $2 WHERE id = $1")
        .bind(p.draft)
        .bind(MERIDIAN)
        .execute(fx.fx.test.admin())
        .await
        .unwrap();
    let late = wrapt_outreach::LateOutreach::new();
    late.set(deps);
    let handler = wrapt_outreach::apply_handlers(&late).remove(0);
    let error = handler
        .apply(
            &fx.cx(1),
            &wrapt_shell_api::ApplyCall {
                view: &p.view,
                edits: p.view.edits.as_ref(),
                attempt: wrapt_shell_api::Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert!(
        format!("{error:?}").contains("project.archived")
            || format!("{error:?}").contains("ProjectArchived"),
        "{error:?}"
    );
    assert_eq!(fx.mail.call_count(), 0);
}
