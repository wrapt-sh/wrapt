//! Projects FU2: a proposal carries its destination project (ADR-0112).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support::review::*;

#[tokio::test]
async fn t1_the_column_is_nullable_and_indexed() {
    let fx = ReviewFx::new().await;
    let nullable: String = sqlx::query_scalar(
        "SELECT is_nullable FROM information_schema.columns \
         WHERE table_schema='shell' AND table_name='proposal' AND column_name='project_id'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(nullable, "YES");
    let indexed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_indexes WHERE schemaname='shell' AND tablename='proposal' \
         AND indexdef LIKE '%(project_id)%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(indexed, 1);
}

/// The column list of `repo::insert` before this change (N-1): the previous binary still inserts.
#[tokio::test]
async fn t1_an_n_minus_1_insert_succeeds_and_leaves_the_project_null() {
    let fx = ReviewFx::new().await;
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO shell.proposal (id, number, kind, class, target_ref, target_id, \
         target_module, base_version, payload, rationale_md, sources, confidence, source_ref, \
         source_id, proposer, created_by, submitted, idempotency_key, state, reviewers, \
         expires_at, visibility, acl_principals, data_class, created_at, updated_at, fields, \
         field_classes, policy_outcome, guards, test) \
         VALUES ($1,9001,'crm.field','entity_create',NULL,NULL,'crm',NULL,'{}',NULL,'[]',NULL, \
                 'user',NULL,'{}',$2,'{}','n-1','pending','{}',now()+interval '1 day','org', \
                 '{}',NULL,now(),now(),'{}','{}',NULL,NULL,false)",
    )
    .bind(id)
    .bind(super::support::user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let project: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT project_id FROM shell.proposal WHERE id=$1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(project, None);
}

// ---------------------------------------------------------------- T2 derivation

use crate::support::user;
use crate::support::{ctx_of, principal};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{ModuleOff, PrincipalKind, ProjectSet};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_shell_api::{ApplyError, ProposalDraft, ShellError};

/// A person of user `n` who reaches exactly `projects` (isolation on).
fn member(fx: &ReviewFx, n: u128, projects: &[Uuid]) -> wrapt_core::Ctx {
    ctx_of(
        principal(n).with_projects(ProjectSet::list(projects.iter().copied())),
        &fx.clock,
    )
}
fn create(idem: &str, project: Option<&str>) -> ProposalDraft {
    let mut d = draft(None, idem, "name", json!("x"));
    d.kind = CREATE.into();
    d.payload = json!({"fields":{"name":"New fixture"}});
    d.project = project.map(str::to_owned);
    d
}
async fn stored_project(fx: &ReviewFx, id: wrapt_shell_api::ProposalId) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM shell.proposal WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}
fn mismatch(error: &ShellError) -> bool {
    matches!(error, ShellError::Invalid(m) if m.contains("project.mismatch"))
}

#[tokio::test]
async fn t2_an_update_takes_its_targets_project_in_the_row_graph_event_and_inbox() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"Acme"}), Some(b)).await;
    let p = fx
        .service()
        .submit(
            &member(&fx, 1, &[a, b]),
            draft(Some(&t), "k", "name", json!("x")),
        )
        .await
        .unwrap()
        .proposal;
    assert_eq!(p.project_id, Some(b));
    assert_eq!(stored_project(&fx, p.id).await, Some(b));
    let graph: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id=$1")
        .bind(p.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(graph, Some(b), "the PC graph row");
    let event: Option<String> = sqlx::query_scalar(
        "SELECT acl->>'project_id' FROM events.outbox WHERE type='review.proposal.submitted'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(event, Some(b.to_string()), "the event snapshot");
    let inbox: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM shell.inbox_item WHERE source_ref = $1")
            .bind(p.key.to_string())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(inbox, vec![Some(b)], "the review request");
}

#[tokio::test]
async fn t2_a_target_with_no_project_stamps_the_first_project() {
    let fx = ReviewFx::new().await;
    let t = fx.target(json!({"name":"Acme"})).await;
    let p = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&t), "k", "name", json!("x")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(p.project_id, Some(DEFAULT_PROJECT_ID));
    assert_eq!(stored_project(&fx, p.id).await, Some(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn t2_a_create_from_an_agent_bound_to_a_project_takes_it() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let original = fx.agent_ctx_with(1, "TH-1", &["review:write", "crm:write"], None);
    let mut bound = original.principal().clone();
    bound.agent.as_mut().unwrap().project = Some(b);
    bound = bound.with_projects(ProjectSet::list([b]));
    let cx = wrapt_core::Ctx::builder(original.actor().clone(), bound, fx.clock.clone())
        .build()
        .unwrap();
    let svc = fx.service();
    let p = svc.submit(&cx, create("one", None)).await.unwrap().proposal;
    assert_eq!(p.project_id, Some(b));
    let named = svc
        .submit(&cx, create("two", Some("borealis")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(named.project_id, Some(b));
    // another project is not reachable by the grant's person: the same 404 as any outsider
    let other = svc.submit(&cx, create("three", Some("halcyon"))).await;
    assert_eq!(other.unwrap_err(), ShellError::NotFound);
    // a grant that reaches every project still cannot leave its bound one
    let mut wide = cx.principal().clone();
    wide = wide.with_projects(ProjectSet::All);
    let wide = wrapt_core::Ctx::builder(cx.actor().clone(), wide, fx.clock.clone())
        .build()
        .unwrap();
    let other = svc
        .submit(&wide, create("four", Some(&a.to_string())))
        .await;
    assert!(
        mismatch(&other.unwrap_err()),
        "a draft naming another project"
    );
}

#[tokio::test]
async fn t2_a_person_with_several_projects_must_name_one() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let svc = fx.service();
    let cx = member(&fx, 1, &[a, b]);
    let error = svc.submit(&cx, create("k", None)).await.unwrap_err();
    assert_eq!(error, ShellError::ProjectRequired);
    assert_eq!(error.error_code(), ErrorCode::ProjectRequired);
    // isolation off: nobody is scoped and the first project is the answer
    let off = svc
        .submit(&fx.ctx(1), create("off", None))
        .await
        .unwrap()
        .proposal;
    assert_eq!(off.project_id, Some(DEFAULT_PROJECT_ID));
    // a single project is the person's own
    let single = svc
        .submit(&member(&fx, 2, &[b]), create("one", None))
        .await
        .unwrap()
        .proposal;
    assert_eq!(single.project_id, Some(b));
}

#[tokio::test]
async fn t2_a_named_project_is_resolved_for_the_person() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let svc = fx.service();
    let cx = member(&fx, 1, &[a, b]);
    let by_slug = svc
        .submit(&cx, create("s", Some("borealis")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(by_slug.project_id, Some(b));
    let by_id = svc
        .submit(&cx, create("i", Some(&a.to_string())))
        .await
        .unwrap()
        .proposal;
    assert_eq!(by_id.project_id, Some(a));
    // unreachable and unknown look the same
    let outsider = member(&fx, 2, &[a]);
    for name in ["borealis", "nowhere"] {
        assert_eq!(
            svc.submit(&outsider, create("o", Some(name)))
                .await
                .unwrap_err(),
            ShellError::NotFound,
            "{name}"
        );
    }
    // the module is off in the project
    let off = ctx_of(
        principal(3)
            .with_projects(ProjectSet::list([a, b]))
            .with_modules_off([ModuleOff {
                module: "crm".into(),
                project: a,
            }]),
        &fx.clock,
    );
    assert_eq!(
        svc.submit(&off, create("m", Some("halcyon")))
            .await
            .unwrap_err(),
        ShellError::ProjectModuleDisabled
    );
}

#[tokio::test]
async fn t2_a_project_that_disagrees_with_the_target_is_refused() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"Acme"}), Some(b)).await;
    let cx = member(&fx, 1, &[a, b]);
    let mut d = draft(Some(&t), "k", "name", json!("x"));
    d.project = Some("halcyon".into());
    assert!(mismatch(
        &fx.service().submit(&cx, d.clone()).await.unwrap_err()
    ));
    d.project = Some("borealis".into());
    let p = fx.service().submit(&cx, d).await.unwrap().proposal;
    assert_eq!(p.project_id, Some(b));
}

// ---------------------------------------------------------------- T2b destination hook

#[tokio::test]
async fn t2b_a_declared_destination_wins_and_refuses_another_project() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    *fx.create_handler.controls.destination.lock().unwrap() = Some(b);
    let svc = fx.service();
    let cx = member(&fx, 1, &[a, b]);
    // naming another project than the payload's destination
    let error = svc
        .submit(&cx, create("x", Some("halcyon")))
        .await
        .unwrap_err();
    assert!(mismatch(&error), "{error:?}");
    // naming none: the destination, never project.required
    let p = svc.submit(&cx, create("y", None)).await.unwrap().proposal;
    assert_eq!(p.project_id, Some(b));
    // naming the same one agrees
    let same = svc
        .submit(&cx, create("z", Some("borealis")))
        .await
        .unwrap()
        .proposal;
    assert_eq!(same.project_id, Some(b));
}

#[tokio::test]
async fn t2b_an_approval_whose_destination_changed_is_declined() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    *fx.create_handler.controls.destination.lock().unwrap() = Some(b);
    // the fixture handler registers what it creates without a project, so the approver is
    // unscoped: the check under test depends on the destination, not on the reader
    let api = fx.api();
    let p = fx
        .service()
        .submit(&member(&fx, 1, &[a, b]), create("k", None))
        .await
        .unwrap()
        .proposal;
    // the payload (after the reviewer's edits) now names project A
    *fx.create_handler.controls.destination.lock().unwrap() = Some(a);
    let key = p.key.to_string();
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.status, 409, "{:?}", r.body);
    assert_eq!(
        stored_state(&fx, p.id).await,
        "pending",
        "nothing is committed"
    );
    // back to the stored project: the approval goes through
    *fx.create_handler.controls.destination.lock().unwrap() = Some(b);
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert!(r.status < 300, "{:?}", r.body);
}
async fn stored_state(fx: &ReviewFx, id: wrapt_shell_api::ProposalId) -> String {
    sqlx::query_scalar("SELECT state FROM shell.proposal WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// A creation whose destination moved after it was approved (its parent changed project) is
/// declined on a retry too: nothing is applied, the proposal stays failed.
#[tokio::test]
async fn t2b_a_retry_whose_destination_changed_is_declined_and_applies_nothing() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    *fx.create_handler.controls.destination.lock().unwrap() = Some(b);
    let mut d = create("retry", None);
    d.reviewers = vec![user(1), user(2)];
    let p = fx
        .service()
        .submit(&member(&fx, 1, &[a, b]), d)
        .await
        .unwrap()
        .proposal;
    *fx.create_handler.controls.apply_error.lock().unwrap() = Some(ApplyError::Refused {
        code: ErrorCode::Forbidden,
        message: "try later".into(),
    });
    let api = fx.api();
    let key = p.key.to_string();
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert_eq!(r.body["state"], "failed", "{:?}", r.body);
    // the parent moved to A before the retry
    *fx.create_handler.controls.destination.lock().unwrap() = Some(a);
    let version = fx.stored(p.id).await["version"].as_i64().unwrap();
    let r = api
        .decide_proposal("u1", &key, "retry", json!({}), Some(version))
        .await;
    assert_eq!(r.body["state"], "failed", "{:?}", r.body);
    assert!(
        r.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("project.mismatch"),
        "{:?}",
        r.body
    );
    assert_eq!(fx.effects(p.id).await, 0, "nothing is applied");
}

/// The same for the reconciler: an attempt that never reached its effect is declined, not
/// applied in the project the payload now names.
#[tokio::test]
async fn t2b_a_reconciled_apply_whose_destination_changed_is_declined_and_applies_nothing() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    *fx.create_handler.controls.destination.lock().unwrap() = Some(b);
    let p = fx
        .service()
        .submit(&member(&fx, 1, &[a, b]), create("reconcile", None))
        .await
        .unwrap()
        .proposal;
    fx.create_handler.calls([CallMode::UnknownNoEffect]);
    let api = fx.api();
    let key = p.key.to_string();
    let r = api
        .decide_proposal("u1", &key, "approve", json!({}), Some(1))
        .await;
    assert!(r.status < 500, "{:?}", r.body);
    assert_eq!(fx.stored(p.id).await["state"], "approved");
    *fx.create_handler.controls.destination.lock().unwrap() = Some(a);
    fx.elapse_lease();
    fx.reconcile().await;
    let row = fx.stored(p.id).await;
    assert_eq!(row["state"], "failed", "{row:?}");
    assert_eq!(fx.effects(p.id).await, 0, "nothing is applied");
}

#[tokio::test]
async fn t2b_events_and_inbox_follow_a_target_moved_to_another_project() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"Acme"}), Some(a)).await;
    let cx = member(&fx, 1, &[a, b]);
    let svc = fx.service();
    let p = svc
        .submit(&cx, draft(Some(&t), "k", "name", json!("x")))
        .await
        .unwrap()
        .proposal;
    fx.move_target(&t, b).await;
    // a later event of the proposal reads the target's current project
    let api = fx.api_with_principal({
        let mut m = principal(1).with_projects(ProjectSet::list([a, b]));
        m.kind = PrincipalKind::Pat;
        m
    });
    let r = api
        .decide_proposal(
            "extra-review",
            &p.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert!(r.status < 300, "{:?}", r.body);
    let projects: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT acl->>'project_id' FROM events.outbox WHERE type='review.proposal.rejected'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(projects, vec![Some(b.to_string())]);
    // the stored column keeps the project at propose time
    assert_eq!(stored_project(&fx, p.id).await, Some(a));
    let _: Value = json!(null);
}

// ---------------------------------------------------------------- T3 reads and DTOs

fn pat(n: u128, projects: &[Uuid]) -> wrapt_core::principal::Principal {
    let mut p = principal(n).with_projects(ProjectSet::list(projects.iter().copied()));
    p.kind = PrincipalKind::Pat;
    p
}
fn keys(r: &crate::support::http::Reply) -> Vec<String> {
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn t3_a_pending_create_is_listed_and_read_only_in_its_project() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let svc = fx.service();
    let in_a = svc
        .submit(&member(&fx, 1, &[a, b]), create("a", Some("halcyon")))
        .await
        .unwrap()
        .proposal;
    let in_b = svc
        .submit(&member(&fx, 1, &[a, b]), create("b", Some("borealis")))
        .await
        .unwrap()
        .proposal;
    let api = crate::support::http::Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![
            ("only-a", pat(2, &[a])),
            ("only-b", pat(2, &[b])),
            ("both", pat(2, &[a, b])),
            ("off", {
                let mut p = principal(2);
                p.kind = PrincipalKind::Pat;
                p
            }),
        ],
    );
    let listed = |token: &'static str| {
        let api = &api;
        async move { keys(&api.proposals(token, "").await) }
    };
    assert_eq!(listed("only-a").await, vec![in_a.key.to_string()]);
    assert_eq!(listed("only-b").await, vec![in_b.key.to_string()]);
    assert_eq!(listed("both").await.len(), 2);
    assert_eq!(
        listed("off").await.len(),
        2,
        "isolation off sees everything"
    );
    assert_eq!(
        api.proposal("only-a", &in_a.key.to_string()).await.status,
        200
    );
    assert_eq!(
        api.proposal("only-a", &in_b.key.to_string()).await.status,
        404
    );
    // the DTO names the project
    let got = api.proposal("both", &in_b.key.to_string()).await;
    assert_eq!(got.body["project_id"], json!(b));
    assert!(
        api.proposals("both", "").await.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| !i["project_id"].is_null())
    );
}

#[tokio::test]
async fn t3_a_proposal_with_a_target_follows_the_targets_project() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let t = fx.target_in_project(json!({"name":"Acme"}), Some(a)).await;
    let p = fx
        .service()
        .submit(
            &member(&fx, 1, &[a, b]),
            draft(Some(&t), "k", "name", json!("x")),
        )
        .await
        .unwrap()
        .proposal;
    let api = crate::support::http::Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![("only-a", pat(2, &[a])), ("only-b", pat(2, &[b]))],
    );
    assert_eq!(
        keys(&api.proposals("only-a", "").await),
        vec![p.key.to_string()]
    );
    assert!(keys(&api.proposals("only-b", "").await).is_empty());
    fx.move_target(&t, b).await;
    assert!(keys(&api.proposals("only-a", "").await).is_empty());
    assert_eq!(
        keys(&api.proposals("only-b", "").await),
        vec![p.key.to_string()]
    );
    // the chip keeps the project at propose time
    assert_eq!(
        api.proposal("only-b", &p.key.to_string()).await.body["project_id"],
        json!(a)
    );
}

#[tokio::test]
async fn t3_the_http_project_query_and_body_fields_choose_the_project() {
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let api = crate::support::http::Api::with_principals(
        fx.deps.clone(),
        fx.clock.clone(),
        vec![("both", pat(1, &[a, b]))],
    );
    let post = |draft: ProposalDraft, query: &str| {
        let api = &api;
        let uri = format!("/api/v1/review/proposals{query}");
        async move {
            api.call_with(
                "both",
                "POST",
                "/api/v1/review/proposals",
                &uri,
                Some(serde_json::to_value(draft).unwrap()),
                "application/json",
                &[("Idempotency-Key", &Uuid::now_v7().to_string())],
            )
            .await
        }
    };
    let none = post(create("n", None), "").await;
    assert_eq!(none.status, 422, "{:?}", none.body);
    assert_eq!(none.code(), "project.required");
    let body = post(create("b", Some("borealis")), "").await;
    assert_eq!(body.status, 201, "{:?}", body.body);
    assert_eq!(body.body["project_id"], json!(b));
    let query = post(create("q", None), "?project=halcyon").await;
    assert_eq!(query.status, 201, "{:?}", query.body);
    assert_eq!(query.body["project_id"], json!(a));
    // the query wins over the body (ProjectParam::or)
    let both = post(create("o", Some("borealis")), "?project=halcyon").await;
    assert_eq!(both.status, 201, "{:?}", both.body);
    assert_eq!(both.body["project_id"], json!(a));
}
