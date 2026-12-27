//! Fictional development work through the same service as real callers. Stable C1 keys make
//! the entire seed, including hierarchy and its relation, safe to run repeatedly.
use crate::{TasksDeps, service::unavailable};
use serde_json::{Value, json};
use wrapt_core::{Actor, Ctx};
use wrapt_tasks_api::{CreateTask, NewRelation, RelationKind, Task, TasksError};

/// Gives the migration-seeded task types and custom field definitions the first project (ADR-0112,
/// PJ3): they were inserted before the project column existed. Rows that already have a project
/// are untouched, so it is safe to run again.
///
/// # Errors
/// A store failure.
pub async fn stamp_seed_catalog(deps: &TasksDeps, cx: &Ctx) -> Result<(), TasksError> {
    let mut tx = crate::fence::begin(&deps.db, cx)
        .await
        .map_err(|e| match e {
            crate::service::Failure::Fenced => TasksError::Unavailable,
            other => unavailable(format!("{other:?}")),
        })?;
    for table in ["tasks.task_type", "tasks.custom_field_def"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET project_id = $1 WHERE project_id IS NULL"
        )))
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// Seeds fifteen tasks as the seeded administrator, with system-produced suggestions.
///
/// # Errors
/// A service validation, authorization or store failure; partial seeds can be rerun safely.
pub async fn seed(deps: &TasksDeps, cx: &Ctx) -> Result<(), TasksError> {
    // A seed that meets the purge fence writes nothing.
    if crate::fence::is_set_now(&deps.db, cx)
        .await
        .map_err(|_| TasksError::Unavailable)?
    {
        return Ok(());
    }
    stamp_seed_catalog(deps, cx).await?;
    let service = crate::service(deps.clone());
    let maya = cx.principal().user_id;
    let tom = deps
        .identity
        .users_by_handle(&["tom"])
        .await
        .map_err(unavailable)?
        .get("tom")
        .copied()
        .unwrap_or(maya);
    let regular = [
        json!({"title":"Plan the fictional Harbor launch","type":"harness","status":"todo","labels":["demo","launch"]}),
        json!({"title":"Build the fictional Harbor preview","type":"dev","status":"in_progress","custom":{"kind":"feature","repos":["wrapt.example/harbor"],"component":"preview"},"assignee_id":maya}),
        json!({"title":"Review the fictional Harbor checklist","type":"dev","status":"in_review","custom":{"kind":"chore"},"assignee_id":tom}),
        json!({"title":"Explore a fictional welcome experiment","type":"ab","status":"backlog","custom":{"hypothesis":"A shorter welcome helps fictional users begin","primary_metric":"first_task_created","surface":"app","expected_effect":12.5}}),
        json!({"title":"Prepare a fictional Cedar demo","type":"sales","status":"todo","assignee_id":tom}),
        json!({"title":"Publish the fictional autumn announcement","type":"mkt","status":"done","labels":["demo","launch"]}),
        json!({"title":"Retire a fictional legacy cache","type":"infra","status":"canceled","cancel_reason":"obsolete"}),
        json!({"title":"Fix the fictional preview keyboard focus","type":"dev","status":"todo","priority":"urgent","custom":{"kind":"bug"},"labels":["demo","accessibility"]}),
        json!({"title":"Check the fictional backup rehearsal","type":"infra","status":"in_progress","priority":"high","assignee_id":maya}),
        json!({"title":"Outline a fictional Cedar follow-up","type":"sales","status":"backlog"}),
        json!({"title":"Draft the fictional product tour","type":"mkt","status":"todo","priority":"medium","assignee_id":tom}),
        json!({"title":"Polish the fictional command palette","type":"harness","status":"done","labels":["demo"]}),
        json!({"title":"Review the fictional restricted launch brief","type":"dev","status":"todo","visibility":"restricted","principals":[maya],"assignee_id":maya,"custom":{"kind":"spike"}}),
    ];
    let mut tasks: Vec<Task> = Vec::with_capacity(15);
    for (index, mut value) in regular.into_iter().enumerate() {
        value["idempotency_key"] = json!(format!("seed:tasks:{}", index + 1));
        if index == 1 || index == 2 {
            value["parent"] = json!(tasks[0].key);
        }
        let input: CreateTask = serde_json::from_value(value).map_err(unavailable)?;
        tasks.push(service.create(cx, input).await?);
    }
    service
        .add_relation(
            cx,
            &tasks[1].key,
            NewRelation {
                kind: RelationKind::Blocks,
                target: tasks[2].key.clone(),
            },
            None,
        )
        .await?;
    // Keep Maya accountable for seeded work while recording the trusted producer in `via`.
    let producer = Ctx::builder(
        Actor::System {
            user_id: maya,
            component: "tasks.seed".into(),
        },
        cx.principal().clone(),
        deps.clock.clone(),
    )
    .correlation_id(cx.correlation_id())
    .build()
    .map_err(unavailable)?;
    for (n, title, kind, hint) in [
        (
            14,
            "Consider a fictional Harbor onboarding study",
            "ab",
            Some(tom),
        ),
        (
            15,
            "Schedule a fictional Cedar launch retrospective",
            "harness",
            None,
        ),
    ] {
        let value: Value = json!({"title":title,"type":kind,"mode":"suggest","assignee_hint":hint,"source":{"ref":tasks[0].key,"owner":maya,"meta":{"producer":"fictional-development-seed"}},"labels":["demo"],"idempotency_key":format!("seed:tasks:{n}")});
        service
            .create(
                &producer,
                serde_json::from_value(value).map_err(unavailable)?,
            )
            .await?;
    }
    Ok(())
}
