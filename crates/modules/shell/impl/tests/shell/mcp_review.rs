//! REST-equivalent field redaction and feedback for every registered diff class.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::{
    ctx_of, principal,
    review::{ReviewFx, TEXT, draft},
    with_classes,
};
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_mcp_api::ToolCall;
use wrapt_shell::mcp_tools;

async fn call(fx: &ReviewFx, cx: &Ctx, name: &str, args: Value) -> Value {
    let tool = mcp_tools(fx.late.clone())
        .into_iter()
        .find(|t| t.name == name)
        .unwrap();
    (tool.handler)(ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
    .unwrap()
    .value
}

#[tokio::test]
async fn get_and_feedback_use_the_rest_redacted_diff_and_project_every_content_field() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"email":"before@fictional.example"})).await;
    let rich = ctx_of(with_classes(principal(1), &[DataClass::CrmPii]), &fx.clock);
    let mut d = draft(
        Some(&target),
        "redacted",
        "email",
        json!("after@fictional.example"),
    );
    d.rationale_md = Some("Classified fictional rationale".into());
    let p = fx.service().submit(&rich, d).await.unwrap().proposal;
    let decision = fx.api().decide_proposal("u1-pii",&p.key.to_string(),"reject",json!({"reason_code":"wrong","detail_code":"fictional_detail","note":"Classified fictional note"}),Some(1)).await;
    assert_eq!(decision.status, 200, "{}", decision.body);
    let rest = fx.api().proposal("u2", &p.key.to_string()).await;
    let get = call(&fx, &fx.ctx(2), "review.get", json!({"proposal":p.key})).await;
    assert_eq!(get["diff"], rest.body["diff"]);
    assert!(get["diff"]["rows"].as_array().unwrap().is_empty());
    assert!(get["rationale"].is_null());
    assert!(get["decision"]["note"].is_null());
    assert!(get["decision"]["detail_code"].is_null());
    assert_eq!(get["decision"]["reason_code"], "wrong");
    // The proposer can still see the proposal, but no longer has its field's class.
    let feedback = call(&fx, &fx.ctx(1), "review.feedback", json!({})).await;
    assert_eq!(feedback["proposals"].as_array().unwrap().len(), 1);
    assert!(feedback["proposals"][0]["rationale"].is_null());
    assert!(feedback["proposals"][0]["decision"]["note"].is_null());
    assert!(!get.to_string().contains("fictional.example"));
    assert!(!feedback.to_string().contains("Classified"));
}

#[tokio::test]
async fn long_text_reviewer_edits_are_projected_and_wrapped_in_get_and_feedback() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"body":"Original fictional text"})).await;
    let mut d = draft(Some(&target), "long-text", "body", json!("unused"));
    d.kind = TEXT.into();
    d.payload = json!({"field":"body","before_md":"Original fictional text","after_md":"Proposed fictional text"});
    let p = fx.service().submit(&fx.ctx(1), d).await.unwrap().proposal;
    let approved = fx
        .api()
        .decide_proposal(
            "u1",
            &p.key.to_string(),
            "approve",
            json!({"edits":{"body":"Reviewed fictional text"}}),
            Some(1),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.body);
    for (tool, args) in [
        ("review.get", json!({"proposal":p.key})),
        ("review.feedback", json!({})),
    ] {
        let value = call(&fx, &fx.ctx(1), tool, args).await;
        let item = if tool == "review.get" {
            &value
        } else {
            &value["proposals"][0]
        };
        assert_eq!(
            item["decision"]["edited_changes"]["body"],
            json!({"trust":"untrusted","source":p.key,"text":"Reviewed fictional text"})
        );
    }
}

#[tokio::test]
async fn propose_takes_an_optional_project_and_reports_the_one_it_used() {
    use support::review::CREATE;
    use wrapt_core::principal::ProjectSet;
    let fx = ReviewFx::new().await;
    let a = fx.add_project("halcyon", "Halcyon").await;
    let b = fx.add_project("borealis", "Borealis").await;
    let cx = ctx_of(
        principal(1).with_projects(ProjectSet::list([a, b])),
        &fx.clock,
    );
    let args = |idem: &str, project: Option<&str>| {
        let mut a =
            json!({"kind":CREATE,"payload":{"fields":{"name":"New"}},"idempotency_key":idem});
        if let Some(p) = project {
            a["project"] = json!(p);
        }
        a
    };
    let proposed = call(&fx, &cx, "review.propose", args("one", Some("borealis"))).await;
    assert_eq!(proposed["project_id"], json!(b));
    let tool = mcp_tools(fx.late.clone())
        .into_iter()
        .find(|t| t.name == "review.propose")
        .unwrap();
    let refused = (tool.handler)(ToolCall {
        cx: cx.clone(),
        args: args("two", None),
    })
    .await
    .unwrap_err();
    assert_eq!(refused.code, wrapt_core::ErrorCode::ProjectRequired);
}
