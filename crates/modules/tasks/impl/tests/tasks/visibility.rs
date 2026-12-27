//! People's sharing and producer privacy are distinct, atomic authorization paths.
use crate::support::{Fx, admin, create, guest, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::{Actor, Ctx};
use wrapt_tasks_api::*;

async fn group(fx: &Fx, members: &[wrapt_core::id::UserId]) -> uuid::Uuid {
    let id = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO identity.\"group\" (id,slug,name,source) VALUES ($1,'fictional-team','Fictional team','local')")
        .bind(id).execute(fx.test.admin()).await.unwrap();
    for member in members {
        sqlx::query("INSERT INTO identity.group_member (group_id,user_id) VALUES ($1,$2)")
            .bind(id)
            .bind(member.as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    id
}

async fn assert_recipient_narrowing(fx: &Fx, principal: uuid::Uuid) {
    let producer = Ctx::system("meetings", fx.clock.clone());
    let source = fx
        .service
        .create(&producer, create("Routing source"))
        .await
        .unwrap();
    // Keep a group member's assignee and hint, and remove an outsider in the same write.
    for (assignee, hint, owner) in [(2, 2, 4), (4, 4, 2)] {
        let mut input = create("Group recipients");
        input.mode = Some(Mode::Suggest);
        input.assignee_hint = Some(user(hint));
        input.source =
            Some(serde_json::from_value(json!({"ref":source.key,"owner":user(owner)})).unwrap());
        let suggestion = fx.service.create(&producer, input).await.unwrap();
        let task = fx
            .service
            .accept(
                &fx.cx(member(1)),
                &suggestion.key,
                AcceptSuggestion {
                    assignee_id: Some(user(assignee)),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        for n in [2, 4] {
            fx.service
                .subscribe(&fx.cx(member(n)), &task.key)
                .await
                .unwrap();
        }
        let narrowed = fx
            .service
            .set_visibility(
                &producer,
                &task.key,
                SetVisibility {
                    visibility: TaskVisibility::Restricted,
                    principals: vec![principal],
                    data_class: None,
                },
                Some(task.version),
            )
            .await
            .unwrap();
        assert_eq!(narrowed.assignee_id, (assignee == 2).then(|| user(2)));
        let hints = narrowed.suggestion.unwrap();
        assert_eq!(hints.assignee_hint, (hint == 2).then(|| user(2)));
        assert_eq!(hints.owner_hint, (owner == 2).then(|| user(2)));
        let subscribers: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM tasks.subscription WHERE task_id=$1 ORDER BY user_id",
        )
        .bind(task.id.as_uuid())
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
        assert_eq!(subscribers, vec![user(2).as_uuid()]);
        let reader = fx
            .deps
            .identity
            .principal_for(user(2), wrapt_core::principal::PrincipalKind::Session)
            .await
            .unwrap()
            .unwrap();
        assert!(fx.service.get(&fx.cx(reader), &task.key).await.is_ok());
        assert_eq!(
            fx.service
                .get(&fx.cx(member(4)), &task.key)
                .await
                .unwrap_err(),
            TasksError::NotFound
        );
    }
}

#[tokio::test]
async fn group_visibility_retains_readable_assignee_hints_and_subscriptions() {
    let fx = Fx::new().await;
    let group = group(&fx, &[user(2)]).await;
    assert_recipient_narrowing(&fx, group).await;
}

#[tokio::test]
async fn group_restricted_tasks_accept_group_assignees_and_producer_hints() {
    let fx = Fx::new().await;
    let group = group(&fx, &[user(2), user(3)]).await;
    let cx = fx.cx(member(1));
    let mut input = create("Group assignment");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![group];
    let task = fx.service.create(&cx, input.clone()).await.unwrap();
    for n in [2, 3] {
        let changed = fx
            .service
            .update(
                &cx,
                &task.key,
                TaskPatch {
                    assignee_id: Some(Some(user(n))),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(changed.assignee_id, Some(user(n)));
        assert_eq!(changed.principals, task.principals);
    }
    input.assignee_id = Some(user(2));
    assert_eq!(
        fx.service.create(&cx, input).await.unwrap().assignee_id,
        Some(user(2))
    );

    let mut source = create("Group source");
    source.visibility = Some(TaskVisibility::Restricted);
    source.principals = vec![group];
    let source = fx.service.create(&cx, source).await.unwrap();
    let producer = Ctx::system("meetings", fx.clock.clone());
    let mut input = create("Group suggestion");
    input.mode = Some(Mode::Suggest);
    input.assignee_hint = Some(user(2));
    input.source = Some(serde_json::from_value(json!({"ref":source.key,"owner":user(3)})).unwrap());
    let suggested = fx.service.create(&producer, input).await.unwrap();
    assert_eq!(
        suggested.suggestion.as_ref().unwrap().assignee_hint,
        Some(user(2))
    );
    assert_eq!(
        suggested.suggestion.as_ref().unwrap().owner_hint,
        Some(user(3))
    );
    let patched = fx
        .service
        .update_suggestion(
            &producer,
            &suggested.key,
            serde_json::from_value(json!({"assignee_hint":user(3),"owner_hint":user(2)})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(patched.suggestion.unwrap().assignee_hint, Some(user(3)));
    let accepted = fx
        .service
        .accept(
            &cx,
            &suggested.key,
            AcceptSuggestion {
                assignee_id: Some(user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(accepted.assignee_id, Some(user(2)));
    let mut sourced = create("Group sourced assignment");
    sourced.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    sourced.assignee_id = Some(user(2));
    assert_eq!(
        fx.service.create(&cx, sourced).await.unwrap().assignee_id,
        Some(user(2))
    );
}

struct MemberSet(uuid::Uuid);
impl wrapt_identity::MembershipProvider for MemberSet {
    fn sets_for(
        &self,
        id: wrapt_core::id::UserId,
    ) -> futures_core::future::BoxFuture<'_, Result<Vec<uuid::Uuid>, wrapt_identity::IdentityError>>
    {
        let sets = if id == user(2) { vec![self.0] } else { vec![] };
        Box::pin(async move { Ok(sets) })
    }
}

#[tokio::test]
async fn group_restricted_suggestions_keep_readable_creation_hints() {
    let fx = Fx::new().await;
    let group = group(&fx, &[user(2), user(3)]).await;
    let mut input = create("Group source");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![group];
    let source = fx.service.create(&fx.cx(member(1)), input).await.unwrap();
    let mut input = create("Group hints");
    input.mode = Some(Mode::Suggest);
    input.assignee_hint = Some(user(2));
    input.source = Some(serde_json::from_value(json!({"ref":source.key,"owner":user(3)})).unwrap());
    let producer = Ctx::system("meetings", fx.clock.clone());
    let task = fx.service.create(&producer, input).await.unwrap();
    let hints = task.suggestion.unwrap();
    assert_eq!(
        (hints.assignee_hint, hints.owner_hint),
        (Some(user(2)), Some(user(3)))
    );
}

#[tokio::test]
async fn membership_set_visibility_retains_readable_recipients() {
    let set = uuid::Uuid::now_v7();
    let fx = Fx::with_membership(vec![std::sync::Arc::new(MemberSet(set))]).await;
    assert_recipient_narrowing(&fx, set).await;
}

#[tokio::test]
async fn org_source_excerpt_allows_adding_principals_and_widening_to_org() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx
        .service
        .create(&cx, create("Public source"))
        .await
        .unwrap();
    let mut input = create("Excerpt holder");
    input.visibility = Some(TaskVisibility::Restricted);
    let task = fx.service.create(&cx, input).await.unwrap();
    sqlx::query(
        "UPDATE tasks.task SET source_ref=$2,source_excerpt='Fictional excerpt' WHERE id=$1",
    )
    .bind(task.id.as_uuid())
    .bind(&source.key)
    .execute(fx.test.admin())
    .await
    .unwrap();
    for (visibility, principals) in [
        (
            TaskVisibility::Restricted,
            vec![user(1).as_uuid(), user(2).as_uuid()],
        ),
        (TaskVisibility::Org, vec![]),
    ] {
        let changed = fx
            .service
            .set_visibility(
                &cx,
                &task.key,
                SetVisibility {
                    visibility,
                    principals,
                    data_class: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(changed.visibility, visibility);
    }
}

#[tokio::test]
async fn restricted_source_excerpt_allows_only_its_principals() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let source = fx
        .service
        .create(&cx, create("Initially public source"))
        .await
        .unwrap();
    let mut input = create("Excerpt holder");
    input.visibility = Some(TaskVisibility::Restricted);
    let task = fx.service.create(&cx, input).await.unwrap();
    sqlx::query(
        "UPDATE tasks.task SET source_ref=$2,source_excerpt='Fictional excerpt' WHERE id=$1",
    )
    .bind(task.id.as_uuid())
    .bind(&source.key)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.service
        .set_visibility(
            &cx,
            &source.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid(), user(2).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    for (visibility, principals) in [
        (TaskVisibility::Org, vec![]),
        (
            TaskVisibility::Restricted,
            vec![user(1).as_uuid(), user(4).as_uuid()],
        ),
    ] {
        assert!(matches!(
            fx.service
                .set_visibility(
                    &cx,
                    &task.key,
                    SetVisibility {
                        visibility,
                        principals,
                        data_class: None,
                    },
                    None
                )
                .await,
            Err(TasksError::Conflict(_))
        ));
    }
    let changed = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid(), user(2).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        changed.principals,
        vec![user(1).as_uuid(), user(2).as_uuid()]
    );
}

#[tokio::test]
async fn producer_privacy_and_excerpt_clearing_still_require_write_scope() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(&cx, create("Scoped producer"))
        .await
        .unwrap();
    let suggestion = json!({"v":1,"suggested_by":cx.actor(),"assignee_hint":null,"owner_hint":null,"confidence":null,"duplicates":[],"edited_by_person":true,"reminded_at":null,"escalated_at":null});
    sqlx::query(
        "UPDATE tasks.task SET suggestion=$2,source_excerpt='Fictional excerpt' WHERE id=$1",
    )
    .bind(task.id.as_uuid())
    .bind(suggestion)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let principal = wrapt_core::principal::Principal::new(
        user(1),
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Pat,
    )
    .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect());
    let reader = fx.cx(principal);
    assert_eq!(
        fx.service
            .set_visibility(
                &reader,
                &task.key,
                SetVisibility {
                    visibility: TaskVisibility::Restricted,
                    principals: vec![user(1).as_uuid()],
                    data_class: None,
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    assert_eq!(
        fx.service
            .clear_source_excerpt(&reader, &task.key, None)
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().version,
        task.version
    );
}

#[tokio::test]
async fn people_restrict_adds_the_caller_updates_graph_and_revokes_other_members() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Shared work")).await.unwrap();
    let restricted = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(2).as_uuid()],
                data_class: None,
            },
            Some(task.version),
        )
        .await
        .unwrap();
    assert_eq!(
        restricted.principals,
        vec![user(1).as_uuid(), user(2).as_uuid()]
    );
    assert_eq!(restricted.version.get(), 2);
    assert_eq!(
        fx.service
            .get(&fx.cx(member(4)), &task.key)
            .await
            .unwrap_err(),
        TasksError::NotFound
    );
    let graph = sqlx::query("SELECT visibility,acl_principals FROM graph.entity WHERE id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(graph.get::<String, _>("visibility"), "restricted");
    assert_eq!(
        graph.get::<Vec<uuid::Uuid>, _>("acl_principals"),
        restricted.principals
    );
    let events = fx.events("tasks.task.visibility_changed").await;
    assert_eq!(events.len(), 1);
    let expected =
        json!({"visibility":"restricted","principals":restricted.principals,"data_class":null});
    let mut enveloped = expected.clone();
    enveloped["project_id"] = json!(wrapt_projects_api::DEFAULT_PROJECT_ID);
    assert_eq!(events[0].get::<Value, _>("acl"), enveloped);
    assert_eq!(events[0].get::<Value, _>("payload")["acl"], expected);
}

#[tokio::test]
async fn visibility_refuses_agents_guests_and_people_unsafe_widening_with_source_excerpt() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Task");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![user(3).as_uuid()];
    let task = fx.service.create(&cx, input).await.unwrap();
    for caller in [fx.agent_cx(true), fx.cx(guest(3))] {
        assert_eq!(
            fx.service
                .set_visibility(
                    &caller,
                    &task.key,
                    SetVisibility {
                        visibility: TaskVisibility::Restricted,
                        principals: vec![user(1).as_uuid()],
                        data_class: None,
                    },
                    Some(task.version)
                )
                .await
                .unwrap_err(),
            TasksError::Forbidden
        );
    }
    let mut source = create("Restricted source");
    source.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&cx, source).await.unwrap();
    sqlx::query(
        "UPDATE tasks.task SET source_ref=$2,source_excerpt='Fictional excerpt' WHERE id=$1",
    )
    .bind(task.id.as_uuid())
    .bind(&source.key)
    .execute(fx.test.admin())
    .await
    .unwrap();
    for command in [
        SetVisibility {
            visibility: TaskVisibility::Org,
            principals: vec![],
            data_class: None,
        },
        SetVisibility {
            visibility: TaskVisibility::Restricted,
            principals: vec![user(1).as_uuid(), user(2).as_uuid(), user(3).as_uuid()],
            data_class: None,
        },
    ] {
        assert!(matches!(
            fx.service
                .set_visibility(&cx, &task.key, command, None)
                .await,
            Err(TasksError::Conflict(_))
        ));
    }
    // A non-producer cannot erase provenance to get around the widening guard.
    assert_eq!(
        fx.service
            .clear_source_excerpt(&cx, &task.key, None)
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    fx.service
        .clear_source_excerpt(&fx.cx(admin(1)), &task.key, None)
        .await
        .unwrap();
    let widened = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Org,
                principals: vec![],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(widened.visibility, TaskVisibility::Org);
}

#[tokio::test]
async fn producer_narrowing_of_accepted_person_edited_work_removes_all_outside_recipients() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings.producer", fx.clock.clone());
    let mut input = create("Accepted suggestion");
    input.visibility = Some(TaskVisibility::Restricted);
    input.principals = vec![user(1).as_uuid(), user(2).as_uuid()];
    input.assignee_id = Some(user(2));
    let task = fx.service.create(&cx, input).await.unwrap();
    let suggestion = json!({"v":1,"suggested_by":cx.actor(),"assignee_hint":user(2),"owner_hint":user(2),"confidence":0.9,"duplicates":[],"edited_by_person":true,"reminded_at":null,"escalated_at":null});
    sqlx::query("UPDATE tasks.task SET suggestion=$2,source_excerpt='Fictional excerpt',due_date='2026-10-20',overdue_notified_for='2026-10-20' WHERE id=$1").bind(task.id.as_uuid()).bind(suggestion).execute(fx.test.admin()).await.unwrap();
    let changed = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.status, TaskStatus::Todo);
    assert!(changed.assignee_id.is_none());
    assert_eq!(changed.principals, vec![user(1).as_uuid()]);
    assert!(!changed.principals.contains(&cx.actor().user_id().as_uuid()));
    let info = changed.suggestion.unwrap();
    assert!(info.edited_by_person);
    assert!(info.assignee_hint.is_none() && info.owner_hint.is_none());
    let subscribers: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT user_id FROM tasks.subscription WHERE task_id=$1")
            .bind(task.id.as_uuid())
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert!(subscribers.is_empty());
    assert_eq!(fx.events("tasks.task.due_cleared").await.len(), 1);
    assert_eq!(fx.events("tasks.task.assigned").await.len(), 2);
    assert!(
        fx.events("tasks.task.assigned")
            .await
            .last()
            .unwrap()
            .get::<Value, _>("payload")["to"]
            .is_null()
    );
    let routed = fx.events("tasks.task.suggestion_rerouted").await;
    assert_eq!(routed.len(), 1);
    assert_eq!(
        routed[0].get::<Value, _>("payload"),
        json!({"previous":user(2),"current":null,"status":"todo"})
    );
    assert_eq!(fx.events("tasks.task.visibility_changed").await.len(), 1);
    assert_eq!(
        fx.service
            .set_visibility(
                &cx,
                &task.key,
                SetVisibility {
                    visibility: TaskVisibility::Org,
                    principals: vec![],
                    data_class: None,
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    assert_eq!(
        fx.service
            .set_visibility(
                &cx,
                &task.key,
                SetVisibility {
                    visibility: TaskVisibility::Restricted,
                    principals: vec![user(1).as_uuid(), user(2).as_uuid()],
                    data_class: None,
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::Forbidden
    );
    let cleared = fx
        .service
        .clear_source_excerpt(&cx, &task.key, None)
        .await
        .unwrap();
    assert!(cleared.source.as_ref().is_none_or(|s| s.excerpt.is_none()));
    let updates = fx.events("tasks.task.updated").await;
    let excerpt = updates.last().unwrap().get::<Value, _>("payload");
    assert_eq!(
        excerpt["changes"]["source_excerpt"],
        json!({"from":true,"to":false})
    );
    assert!(!excerpt.to_string().contains("Fictional excerpt"));
}

#[tokio::test]
async fn producer_fallback_uses_system_component_or_integration_name_not_regular_creator() {
    let fx = Fx::new().await;
    // Use a member credential to distinguish identity matching from the admin override.
    let producer_principal = wrapt_core::principal::Principal::new(
        wrapt_core::principal::SYSTEM_USER_ID,
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Session,
    );
    let producer = Ctx::builder(
        Actor::System {
            user_id: producer_principal.user_id,
            component: "producer".into(),
        },
        producer_principal.clone(),
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let different = Ctx::builder(
        Actor::System {
            user_id: producer_principal.user_id,
            component: "different".into(),
        },
        producer_principal,
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let task = fx
        .service
        .create(&producer, create("System-produced work"))
        .await
        .unwrap();
    // A different component sharing SYSTEM_USER_ID has only the ordinary Share path.
    let changed = fx
        .service
        .set_visibility(
            &different,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(
        changed
            .principals
            .contains(&producer.actor().user_id().as_uuid())
    );
    let changed = fx
        .service
        .set_visibility(
            &producer,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.principals, vec![user(1).as_uuid()]);
    let principal = wrapt_core::principal::Principal::system();
    let actor = Actor::Integration {
        user_id: principal.user_id,
        integration: "fictional-calendar".into(),
    };
    let integration = Ctx::builder(actor, principal, fx.clock.clone())
        .build()
        .unwrap();
    let task = fx
        .service
        .create(&integration, create("Integration-produced work"))
        .await
        .unwrap();
    let changed = fx
        .service
        .set_visibility(
            &integration,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.principals, vec![user(1).as_uuid()]);
}
