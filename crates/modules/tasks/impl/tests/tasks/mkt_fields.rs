//! The `mkt` type's campaign field set (Campaigns CM1, ADR-0104).

use crate::support::{Fx, create, member};
use serde_json::{Value, json};
use wrapt_tasks_api::TasksError;

fn mkt(custom: Value) -> wrapt_tasks_api::CreateTask {
    let mut input = create("Write the launch post");
    input.type_key = "mkt".into();
    input.custom = serde_json::from_value(custom).unwrap();
    input
}

fn pointer(e: TasksError, expected: &str) {
    let TasksError::Invalid(errors) = e else {
        panic!("expected field error, got {e:?}")
    };
    assert!(errors.iter().any(|e| e.pointer == expected), "{errors:?}");
}

#[tokio::test]
async fn a_mkt_task_accepts_the_campaign_fields_and_a_dev_task_refuses_them() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx
        .service
        .create(
            &cx,
            mkt(json!({
                "campaign": "spring-webinar",
                "channels": ["linkedin", "email"],
                "launch_date": "2026-11-20",
                "target_metric": "MET-1"
            })),
        )
        .await
        .unwrap();
    assert_eq!(task.custom["campaign"], "spring-webinar");
    assert_eq!(task.custom["channels"], json!(["linkedin", "email"]));
    assert_eq!(task.custom["launch_date"], "2026-11-20");

    let mut dev = create("A dev task");
    dev.custom = serde_json::from_value(json!({"campaign": "spring-webinar"})).unwrap();
    pointer(
        fx.service.create(&cx, dev).await.unwrap_err(),
        "/custom/campaign",
    );
    pointer(
        fx.service
            .create(&cx, mkt(json!({"launch_date": "soon"})))
            .await
            .unwrap_err(),
        "/custom/launch_date",
    );
}
