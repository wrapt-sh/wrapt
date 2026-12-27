//! C1 exercised exclusively through TasksService, as future producer modules will call it.
use crate::support::{Fx, create, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::{Actor, Ctx};
use wrapt_tasks_api::*;

#[tokio::test]
async fn system_c1_create_suggest_repeat_patch_withdraw_accept_and_privacy() {
    let fx = Fx::new().await;
    let tasks: std::sync::Arc<dyn TasksService> = wrapt_tasks::service(fx.deps.clone());
    let producer = Ctx::system("meetings", fx.clock.clone());
    let person = fx.cx(member(1));
    let source = tasks
        .create(&person, create("Fictional source"))
        .await
        .unwrap();
    let mut command:CreateTask=serde_json::from_value(json!({"mode":"create","title":"Fictional action","description_md":"Initial producer text","priority":"high","due_date":"2026-11-01","custom":{"kind":"feature"},"source":{"ref":source.key,"anchor":"@01:40","meta":{"next_action":"follow_up","v":1},"excerpt":"Fictional quote","owner":user(1)},"assignee_hint":user(2),"confidence":0.9,"ai_provenance":{"v":1,"model":"fictional"},"idempotency_key":"meetings:fictional:action:1"})).unwrap();
    let created = tasks.create(&producer, command.clone()).await.unwrap();
    assert_eq!(created.status, TaskStatus::Todo);
    assert_eq!(
        created.source.as_ref().unwrap().meta,
        command.source.as_ref().unwrap().meta
    );
    assert_eq!(created.ai_provenance, command.ai_provenance);
    assert_eq!(created.origin_channel, OriginChannel::Integration);
    assert_eq!(
        tasks.create(&producer, command.clone()).await.unwrap().id,
        created.id
    );
    command.mode = Some(Mode::Suggest);
    command.idempotency_key = Some("meetings:fictional:suggestion:1".into());
    let suggested = tasks.create(&producer, command.clone()).await.unwrap();
    assert_eq!(suggested.status, TaskStatus::Suggested);
    assert_eq!(suggested.suggestion.as_ref().unwrap().confidence, Some(0.9));
    assert_eq!(
        tasks.create(&producer, command.clone()).await.unwrap().id,
        suggested.id
    );
    let patched=tasks.update_suggestion(&producer,&suggested.key,serde_json::from_value(json!({"assignee_hint":user(4),"description_md":"Updated producer text","due_date":"2026-11-02"})).unwrap(),Some(suggested.version)).await.unwrap();
    assert_eq!(patched.description_rev, 1);
    assert!(patched.assignee_id.is_none());
    assert_eq!(patched.suggestion.unwrap().assignee_hint, Some(user(4)));
    tasks
        .dismiss(
            &producer,
            &suggested.key,
            DismissSuggestion {
                reason: CancelReason::Superseded,
                merged_into: None,
            },
            None,
        )
        .await
        .unwrap();
    let restored = tasks.restore(&person, &suggested.key, None).await.unwrap();
    assert_eq!(restored.status, TaskStatus::Suggested);
    assert_eq!(
        tasks
            .update_suggestion(&producer, &suggested.key, SuggestionPatch::default(), None)
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    let accepted = tasks
        .accept(
            &person,
            &suggested.key,
            AcceptSuggestion {
                assignee_id: Some(user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(accepted.status, TaskStatus::Todo);
    tasks
        .set_visibility(
            &producer,
            &suggested.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    let cleared = tasks
        .clear_source_excerpt(&producer, &suggested.key, None)
        .await
        .unwrap();
    assert!(cleared.source.unwrap().excerpt.is_none());
    assert!(cleared.assignee_id.is_none());
    for kind in [
        "tasks.task.suggestion_accepted",
        "tasks.task.suggestion_dismissed",
    ] {
        let events = fx.events(kind).await;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].get::<Value, _>("facets")["source_ref"],
            source.key
        );
    }
}

#[tokio::test]
async fn integration_and_agent_c1_identity_provenance_and_person_edit_guard() {
    let fx = Fx::new().await;
    let tasks = wrapt_tasks::service(fx.deps.clone());
    let person = fx.cx(member(1));
    let principal = Principal::new(user(2), Role::Member, PrincipalKind::Session);
    let integration = Ctx::builder(
        Actor::Integration {
            user_id: user(2),
            integration: "fictional-calendar".into(),
        },
        principal.clone(),
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let other = Ctx::builder(
        Actor::Integration {
            user_id: user(2),
            integration: "fictional-crm".into(),
        },
        principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let source = tasks.create(&person, create("Source")).await.unwrap();
    let mut input:CreateTask=serde_json::from_value(json!({"title":"Integration proposal","mode":"suggest","source":{"ref":source.key,"anchor":"#block_1","meta":{"next_action":"follow_up"},"excerpt":"Fictional excerpt","owner":user(1)},"confidence":0.7,"ai_provenance":{"v":1},"idempotency_key":"integration:fictional:1"})).unwrap();
    let task = tasks.create(&integration, input.clone()).await.unwrap();
    assert_eq!(
        task.suggestion.as_ref().unwrap().suggested_by,
        *integration.actor()
    );
    assert_eq!(
        tasks
            .dismiss(
                &other,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    tasks
        .update_suggestion(
            &integration,
            &task.key,
            SuggestionPatch {
                assignee_hint: Some(Some(user(2))),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    tasks
        .update(
            &person,
            &task.key,
            TaskPatch {
                title: Some("Person's revision".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        tasks
            .update_suggestion(&integration, &task.key, SuggestionPatch::default(), None)
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    assert_eq!(
        tasks
            .dismiss(
                &integration,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    let agent = fx.agent_cx(true);
    input.mode = None;
    input.idempotency_key = Some("agent:fictional:1".into());
    let task = tasks.create(&agent, input).await.unwrap();
    assert_eq!(task.status, TaskStatus::Suggested);
    assert_eq!(task.origin_channel, OriginChannel::Mcp);
    let changed = tasks
        .update_suggestion(
            &agent,
            &task.key,
            SuggestionPatch {
                description_md: Some("Agent replacement".into()),
                due_date: Some(Some("2026-11-03".parse().unwrap())),
                ..Default::default()
            },
            Some(task.version),
        )
        .await
        .unwrap();
    assert_eq!(changed.description_rev, 1);
    assert_eq!(
        tasks
            .clear_source_excerpt(&agent, &task.key, Some(changed.version))
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
}

#[tokio::test]
async fn c1_kill_switch_precedes_every_new_operation() {
    let fx = Fx::new().await;
    let tasks = wrapt_tasks::service(fx.deps.clone());
    let producer = Ctx::system("meetings", fx.clock.clone());
    fx.gate(false).await;
    assert_eq!(
        tasks
            .update_suggestion(&producer, "invalid", SuggestionPatch::default(), None)
            .await
            .unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        tasks
            .accept(&producer, "invalid", AcceptSuggestion::default(), None)
            .await
            .unwrap_err(),
        TasksError::Disabled
    );
    assert_eq!(
        tasks
            .dismiss(
                &producer,
                "invalid",
                DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::Disabled
    );
}
