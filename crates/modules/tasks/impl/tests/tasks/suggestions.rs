//! C1 creation, authorization, source locking and viewer-scoped duplicate hints.
use crate::support::{Fx, create, http::Api, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_authz::Visibility;
use wrapt_core::{
    Ctx,
    principal::{DataClass, DataClassSet},
};
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch};
use wrapt_tasks_api::*;

fn suggest(title: &str) -> CreateTask {
    let mut input = create(title);
    input.mode = Some(Mode::Suggest);
    input
}
fn pointer(error: TasksError, pointer: &str) {
    let TasksError::Invalid(errors) = error else {
        panic!("{error:?}")
    };
    assert_eq!(errors[0].pointer, pointer);
}

#[tokio::test]
async fn suggests_with_key_provenance_routing_and_bounded_event_facets() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let source = fx
        .service
        .create(&fx.cx(member(1)), create("Source"))
        .await
        .unwrap();
    let mut input = suggest("Fictional follow up");
    input.source = Some(serde_json::from_value(json!({"ref":source.key,"anchor":"@01:40","meta":{"next_action":"follow_up"},"excerpt":"Fictional excerpt","owner":user(2)})).unwrap());
    input.assignee_hint = Some(user(1));
    input.confidence = Some(0.8);
    input.ai_provenance = Some(json!({"v":1,"model":"fictional","run":"fictional-run"}));
    input.idempotency_key = Some("meetings:fictional-action:1".into());
    let task = fx.service.create(&cx, input.clone()).await.unwrap();
    assert_eq!(task.key, "T-2");
    assert_eq!(task.status, TaskStatus::Suggested);
    assert_eq!(task.origin_channel, OriginChannel::Integration);
    assert_eq!(task.ai_provenance, input.ai_provenance);
    assert_eq!(task.idempotency_key, input.idempotency_key);
    assert!(task.assignee_id.is_none());
    let s = task.suggestion.as_ref().unwrap();
    assert_eq!(s.v, 1);
    assert_eq!(s.suggested_by, *cx.actor());
    assert_eq!(s.assignee_hint, Some(user(1)));
    assert_eq!(s.owner_hint, Some(user(2)));
    assert_eq!(s.confidence, Some(0.8));
    assert!(!s.edited_by_person);
    assert!(s.reminded_at.is_none() && s.escalated_at.is_none());
    assert_eq!(
        task.source.as_ref().unwrap().excerpt.as_deref(),
        Some("Fictional excerpt")
    );
    let events = fx.events("tasks.task.suggested").await;
    assert_eq!(events.len(), 1);
    let facets: Value = events[0].get("facets");
    assert_eq!(facets["source_ref"], source.key);
    assert_eq!(facets["source_anchor"], "@01:40");
    assert_eq!(facets["source_meta.next_action"], "follow_up");
    assert_eq!(fx.events("tasks.task.created").await.len(), 1);
    let link: (uuid::Uuid, Value) = sqlx::query_as(
        "SELECT to_id,anchor FROM graph.link WHERE from_id=$1 AND kind='created_from'",
    )
    .bind(task.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(link, (source.id.as_uuid(), json!({"t":100})));
}

#[tokio::test]
async fn agent_defaults_to_suggest_explicit_create_is_forbidden_and_review_suggests() {
    let fx = Fx::new().await;
    let agent = fx.agent_cx(true);
    let task = fx
        .service
        .create(&agent, create("Agent proposal"))
        .await
        .unwrap();
    assert_eq!(task.status, TaskStatus::Suggested);
    assert_eq!(task.origin_channel, OriginChannel::Mcp);
    let mut input = create("Explicit create");
    input.mode = Some(Mode::Create);
    assert_eq!(
        fx.service.create(&agent, input).await.unwrap_err(),
        TasksError::Forbidden
    );
    assert_eq!(
        fx.service
            .create(&fx.agent_cx(false), suggest("Review proposal"))
            .await
            .unwrap()
            .status,
        TaskStatus::Suggested
    );
}

#[tokio::test]
async fn command_idempotency_replays_races_and_hides_unreadable_content() {
    let api = Api::new().await;
    let body =
        json!({"title":"One suggestion","mode":"suggest","idempotency_key":"fictional:once"});
    let first = api.create("tok-ann", body.clone()).await;
    assert_eq!(first.status, 201, "{}", first.body);
    let repeat = api.create("tok-ann", body).await;
    assert_eq!(repeat.status, 200, "{}", repeat.body);
    assert_eq!(first.body, repeat.body);
    let mut a = create("Concurrent A");
    a.idempotency_key = Some("fictional:race".into());
    let mut b = a.clone();
    b.title = "Concurrent B".into();
    b.status = Some(TaskStatus::Backlog);
    let cx = api.fx.cx(member(1));
    let (a, b) = tokio::join!(api.fx.service.create(&cx, a), api.fx.service.create(&cx, b));
    assert_eq!(a.unwrap().id, b.unwrap().id);
    assert_eq!(api.fx.count().await, 2);
    api.fx
        .service
        .set_visibility(
            &cx,
            "T-1",
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    let repeat = api
        .create(
            "tok-bob",
            json!({"title":"No content","idempotency_key":"fictional:once"}),
        )
        .await;
    assert_eq!((repeat.status, repeat.code()), (409, "conflict"));
    assert!(!repeat.body.to_string().contains("One suggestion"));
}

#[tokio::test]
async fn unknown_merged_and_unreadable_sources_are_identical_and_write_nothing() {
    let fx = Fx::new().await;
    let ann = fx.cx(member(1));
    let bob = fx.cx(member(2));
    let mut input = create("Hidden source");
    input.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&ann, input).await.unwrap();
    let mut expected = None;
    for cx in [&bob, &fx.agent_cx(true)] {
        // The agent is user 1, so use a source whose ACL excludes that user.
        sqlx::query("UPDATE graph.entity SET acl_principals=$2 WHERE id=$1")
            .bind(source.id.as_uuid())
            .bind(vec![user(4).as_uuid()])
            .execute(fx.test.admin())
            .await
            .unwrap();
        for reference in [source.key.as_str(), "T-999", "M-999"] {
            let mut input = suggest("Refused source");
            input.source = Some(serde_json::from_value(json!({"ref":reference})).unwrap());
            let error = fx.service.create(cx, input).await.unwrap_err();
            pointer(error.clone(), "/source/ref");
            assert!(error.to_string().contains("invalid input"));
            if let TasksError::Invalid(fields) = &error {
                assert_eq!(fields[0].message, "the source is unavailable");
            }
            if let Some(expected) = &expected {
                assert_eq!(&error, expected);
            } else {
                expected = Some(error);
            }
        }
    }
    let survivor = fx.service.create(&ann, create("Survivor")).await.unwrap();
    sqlx::query("UPDATE graph.entity SET state='merged',merged_into=$2 WHERE id=$1")
        .bind(source.id.as_uuid())
        .bind(survivor.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut input = suggest("Merged source");
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    assert_eq!(
        fx.service.create(&ann, input).await.unwrap_err(),
        expected.unwrap()
    );
    assert_eq!(fx.count().await, 2);
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE kind='created_from'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(links, 0);
}

#[tokio::test]
async fn restricted_source_inherits_exact_acl_drops_excerpt_and_trusted_producer_can_link() {
    let fx = Fx::new().await;
    let mut input = create("Restricted source");
    input.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&fx.cx(member(1)), input).await.unwrap();
    let cx = Ctx::system("meetings", fx.clock.clone());
    let mut input = suggest("Derived suggestion");
    input.assignee_hint = Some(user(2));
    input.source = Some(
        serde_json::from_value(
            json!({"ref":source.key,"excerpt":"Must disappear","owner":user(2)}),
        )
        .unwrap(),
    );
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.visibility, TaskVisibility::Restricted);
    assert_eq!(task.principals, source.principals);
    assert!(task.source.unwrap().excerpt.is_none());
    let s = task.suggestion.unwrap();
    assert!(s.assignee_hint.is_none() && s.owner_hint.is_none());
}

#[tokio::test]
async fn classed_org_source_inherits_class_and_concurrent_restriction_is_seen_after_link_lock() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])));
    let source = fx
        .service
        .create(&cx, create("Source being restricted"))
        .await
        .unwrap();
    let system = Ctx::system("source.tests", fx.clock.clone());
    let mut held = Tx::begin(fx.test.db(), wrapt_tasks::SCHEMA, &system)
        .await
        .unwrap();
    fx.graph
        .update_entity(
            &mut held,
            source.id.as_uuid(),
            EntityMetaPatch {
                acl: Some(Acl {
                    visibility: Visibility::Restricted,
                    principals: vec![user(1).as_uuid()],
                    data_class: Some(DataClass::CrmPii),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut input = suggest("Racing suggestion");
    input.source = Some(
        serde_json::from_value(json!({"ref":source.key,"excerpt":"Fictional excerpt"})).unwrap(),
    );
    let (svc, caller) = (fx.service.clone(), cx.clone());
    let waiting = tokio::spawn(async move { svc.create(&caller, input).await });
    tokio::time::timeout(std::time::Duration::from_secs(10),async {
        loop {let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(fx.test.admin()).await.unwrap();if blocked {break} tokio::task::yield_now().await;}
    }).await.unwrap();
    held.commit().await.unwrap();
    let task = waiting.await.unwrap().unwrap();
    assert_eq!(task.visibility, TaskVisibility::Restricted);
    assert_eq!(task.data_class.as_deref(), Some("crm.pii"));
    assert!(task.source.unwrap().excerpt.is_none());
    let mut tx = fx.tx().await;
    fx.graph
        .update_entity(
            &mut tx,
            source.id.as_uuid(),
            EntityMetaPatch {
                acl: Some(Acl {
                    visibility: Visibility::Org,
                    principals: vec![],
                    data_class: Some(DataClass::CrmPii),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut input = create("Classed derivative");
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.visibility, TaskVisibility::Org);
    assert_eq!(task.data_class.as_deref(), Some("crm.pii"));
    let graph: Option<String> =
        sqlx::query_scalar("SELECT data_class FROM graph.entity WHERE id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, task.data_class);
}

#[tokio::test]
async fn provenance_validates_anchor_object_sizes_excerpt_and_confidence() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx.service.create(&cx, create("Source")).await.unwrap();
    for (field, value, p) in [
        (
            "source",
            json!({"ref":source.key,"anchor":"#bad fragment"}),
            "/source/anchor",
        ),
        (
            "source",
            json!({"ref":source.key,"meta":[]}),
            "/source/meta",
        ),
        (
            "source",
            json!({"ref":source.key,"meta":{"text":"x".repeat(4096)}}),
            "/source/meta",
        ),
        (
            "source",
            json!({"ref":source.key,"excerpt":"🦀".repeat(501)}),
            "/source/excerpt",
        ),
        ("ai_provenance", json!([]), "/ai_provenance"),
        (
            "ai_provenance",
            json!({"text":"x".repeat(4096)}),
            "/ai_provenance",
        ),
        ("confidence", json!(-0.01), "/confidence"),
        ("confidence", json!(1.01), "/confidence"),
    ] {
        let mut body = json!({"title":"Invalid provenance","mode":"suggest"});
        body[field] = value;
        pointer(
            fx.service
                .create(&cx, serde_json::from_value(body).unwrap())
                .await
                .unwrap_err(),
            p,
        );
    }
    let mut input = suggest("Valid bounds");
    input.source = Some(
        serde_json::from_value(
            json!({"ref":source.key,"anchor":"#block_1","excerpt":"🦀".repeat(500)}),
        )
        .unwrap(),
    );
    input.confidence = Some(1.0);
    assert!(fx.service.create(&cx, input).await.is_ok());
}

#[tokio::test]
async fn duplicate_hints_are_three_best_open_org_unclassed_and_filtered_by_graph() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut candidates = Vec::new();
    for n in 0..4 {
        candidates.push(
            fx.service
                .create(&cx, create(&format!("Improve fictional onboarding {n}")))
                .await
                .unwrap(),
        );
    }
    for (n, extra) in [
        json!({"status":"done"}),
        json!({"visibility":"restricted"}),
        json!({}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = json!({"title":format!("Improve fictional onboarding hidden {n}")});
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        let task = fx
            .service
            .create(&cx, serde_json::from_value(body).unwrap())
            .await
            .unwrap();
        if n == 2 {
            fx.service.archive(&cx, &task.key, None).await.unwrap();
        }
    }
    let task = fx
        .service
        .create(&cx, suggest("Improve fictional onboarding"))
        .await
        .unwrap();
    let hints = &task.suggestion.as_ref().unwrap().duplicates;
    assert_eq!(hints.len(), 3);
    assert!(hints.windows(2).all(|w| w[0].similarity >= w[1].similarity));
    assert!(
        hints
            .iter()
            .all(|h| candidates.iter().any(|c| c.id == h.id))
    );
    let hidden = hints[0].id.as_uuid();
    sqlx::query("UPDATE graph.entity SET visibility='restricted',acl_principals=$2 WHERE id=$1")
        .bind(hidden)
        .bind(vec![user(2).as_uuid()])
        .execute(fx.test.admin())
        .await
        .unwrap();
    let task = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(task.suggestion.unwrap().duplicates.len(), 2);
}

#[tokio::test]
async fn inherited_restricted_acl_never_adds_an_outside_guest_assignee() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Restricted source");
    input.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&cx, input).await.unwrap();
    let mut input = create("Derived work");
    input.assignee_id = Some(user(3));
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    pointer(
        fx.service.create(&cx, input).await.unwrap_err(),
        "/assignee_id",
    );
    assert_eq!(fx.count().await, 1);
}

#[tokio::test]
async fn source_acl_reread_recomputes_requested_access_and_excerpt_when_source_becomes_org() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Initially restricted source");
    input.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&cx, input).await.unwrap();
    let mut held = fx.tx().await;
    fx.graph
        .update_entity(
            &mut held,
            source.id.as_uuid(),
            EntityMetaPatch {
                acl: Some(Acl::org()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut input = suggest("Derived work");
    input.principals = vec![user(4).as_uuid()];
    input.source = Some(
        serde_json::from_value(json!({"ref":source.key,"excerpt":"Fictional excerpt"})).unwrap(),
    );
    let (svc, caller) = (fx.service.clone(), cx.clone());
    let waiting = tokio::spawn(async move { svc.create(&caller, input).await });
    tokio::time::timeout(std::time::Duration::from_secs(10),async {loop {let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(fx.test.admin()).await.unwrap();if blocked {break}tokio::task::yield_now().await;}}).await.unwrap();
    held.commit().await.unwrap();
    let task = waiting.await.unwrap().unwrap();
    assert_eq!(task.visibility, TaskVisibility::Org);
    assert_eq!(task.principals, vec![user(4).as_uuid()]);
    assert_eq!(
        task.source.unwrap().excerpt.as_deref(),
        Some("Fictional excerpt")
    );
}

#[tokio::test]
async fn nested_source_metadata_is_stored_without_emitting_a_non_scalar_facet() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx.service.create(&cx, create("Source")).await.unwrap();
    let mut input = suggest("Nested metadata");
    input.source = Some(
        serde_json::from_value(
            json!({"ref":source.key,"meta":{"next_action":{"provider":"fictional"}}}),
        )
        .unwrap(),
    );
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(
        task.source.unwrap().meta.unwrap()["next_action"],
        json!({"provider":"fictional"})
    );
    let events = fx.events("tasks.task.suggested").await;
    assert!(events[0].get::<Value, _>("facets")["source_meta.next_action"].is_null());
}

#[tokio::test]
async fn classed_source_requires_the_assignee_to_be_a_content_reader() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])));
    let source = fx
        .service
        .create(&cx, create("Classed source"))
        .await
        .unwrap();
    let mut tx = fx.tx().await;
    fx.graph
        .update_entity(
            &mut tx,
            source.id.as_uuid(),
            EntityMetaPatch {
                acl: Some(Acl {
                    visibility: Visibility::Org,
                    principals: vec![],
                    data_class: Some(DataClass::CrmPii),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut input = create("Derived assigned work");
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    input.assignee_id = Some(user(2));
    pointer(
        fx.service.create(&cx, input).await.unwrap_err(),
        "/assignee_id",
    );
    assert_eq!(fx.count().await, 1);
}

#[tokio::test]
async fn maximum_source_metadata_keeps_events_within_the_facet_budget() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx.service.create(&cx, create("Source")).await.unwrap();
    let mut input = suggest("Bounded event facets");
    let meta = json!({"next_action":"x".repeat(3000)});
    input.source = Some(serde_json::from_value(json!({"ref":source.key,"meta":meta})).unwrap());
    let task = fx.service.create(&cx, input).await.unwrap();
    assert_eq!(task.source.unwrap().meta, Some(meta));
    let events = fx.events("tasks.task.suggested").await;
    let facets: Value = events[0].get("facets");
    assert!(serde_json::to_vec(&facets).unwrap().len() <= wrapt_events::MAX_FACETS_BYTES);
    assert!(facets["source_meta.next_action"].is_null());
}

#[tokio::test]
async fn unavailable_source_rest_problem_has_the_exact_detail_and_never_discloses_existence() {
    let api = Api::new().await;
    let source = api
        .create(
            "tok-ann",
            json!({"title":"Private source","visibility":"restricted"}),
        )
        .await;
    assert_eq!(source.status, 201);
    for reference in ["T-1", "T-999", "M-999"] {
        let reply = api
            .create(
                "tok-bob",
                json!({"title":"Refused suggestion","mode":"suggest","source":{"ref":reference}}),
            )
            .await;
        assert_eq!(reply.status, 422, "{}", reply.body);
        assert_eq!(reply.body["detail"], "the source is unavailable");
        assert_eq!(reply.body["errors"][0]["pointer"], "/source/ref");
        assert_eq!(
            reply.body["errors"][0]["message"],
            "the source is unavailable"
        );
    }
    assert_eq!(api.fx.count().await, 1);
}
