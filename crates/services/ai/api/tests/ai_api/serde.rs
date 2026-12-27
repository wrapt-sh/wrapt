#![allow(clippy::unwrap_used)]

use crate::common;

use serde_json::json;
use wrapt_ai_api::{
    AgentInput, AgentOutcome, AgentStop, AiError, BatchCounts, BatchId, BatchItemResult,
    BatchProcessing, BatchStatus, CallInput, ToolDef, ToolOutcome, WebResult,
};
use wrapt_core::principal::DataClass;

use common::{input, outcome, provenance, result, usage};

#[test]
fn usage_shape() {
    insta::assert_json_snapshot!(usage(), @r#"
    {
      "input_tokens": 100,
      "output_tokens": 20,
      "cache_read_tokens": 60,
      "cache_creation_tokens": 40,
      "web_search_requests": 1
    }
    "#);
}

#[test]
fn provenance_shape() {
    insta::assert_json_snapshot!(provenance(), @r#"
    {
      "ai_call_id": "0192cafe-0000-7000-8000-000000000001",
      "model": "claude-opus-5-5",
      "prompt_id": "tasks.summarize",
      "prompt_version": 1,
      "input_refs": [
        "N-12"
      ],
      "created_at": "2026-10-25T12:00:00Z"
    }
    "#);
}

#[test]
fn ai_result_shape() {
    insta::assert_json_snapshot!(result(json!({"summary":"A fictional pilot."})), @r#"
    {
      "value": {
        "summary": "A fictional pilot."
      },
      "provenance": {
        "ai_call_id": "0192cafe-0000-7000-8000-000000000001",
        "model": "claude-opus-5-5",
        "prompt_id": "tasks.summarize",
        "prompt_version": 1,
        "input_refs": [
          "N-12"
        ],
        "created_at": "2026-10-25T12:00:00Z"
      },
      "usage": {
        "input_tokens": 100,
        "output_tokens": 20,
        "cache_read_tokens": 60,
        "cache_creation_tokens": 40,
        "web_search_requests": 1
      },
      "stop_reason": "end_turn",
      "served_model": "claude-opus-5-5"
    }
    "#);
}

#[test]
fn web_result_shape() {
    let hit = WebResult {
        title: "Northstar pilot".into(),
        url: "https://northstar.example/pilot".into(),
        snippet: "A fictional pilot.".into(),
        age: Some("2026-10-24".into()),
    };
    insta::assert_json_snapshot!(hit, @r#"
    {
      "title": "Northstar pilot",
      "url": "https://northstar.example/pilot",
      "snippet": "A fictional pilot.",
      "age": "2026-10-24"
    }
    "#);
    let decoded: WebResult = serde_json::from_value(serde_json::to_value(&hit).unwrap()).unwrap();
    assert_eq!(decoded, hit);
    assert_eq!(
        serde_json::to_value(WebResult { age: None, ..hit }).unwrap()["age"],
        json!(null)
    );
}

#[test]
fn tool_def_and_outcome_shapes_include_the_data_class_envelope() {
    let tool = ToolDef {
        name: "tasks_read".into(),
        description: "Read a fictional note".into(),
        input_schema: json!({"type":"object"}),
        data_classes: vec![DataClass::CrmPii],
    };
    insta::assert_json_snapshot!(tool, @r#"
    {
      "name": "tasks_read",
      "description": "Read a fictional note",
      "input_schema": {
        "type": "object"
      },
      "data_classes": [
        "crm.pii"
      ]
    }
    "#);
    let decoded: ToolDef = serde_json::from_value(serde_json::to_value(&tool).unwrap()).unwrap();
    assert_eq!(decoded, tool);
    let outcome = ToolOutcome {
        content: "A fictional contact.".into(),
        is_error: false,
        data_classes: vec![DataClass::CrmPii],
    };
    insta::assert_json_snapshot!(outcome, @r#"
    {
      "content": "A fictional contact.",
      "is_error": false,
      "data_classes": [
        "crm.pii"
      ]
    }
    "#);
}

#[test]
fn agent_outcome_shape_retains_resume_history_and_classes_seen() {
    let mut outcome = outcome();
    outcome.classes_seen.push(DataClass::CrmPii);
    insta::assert_json_snapshot!(outcome, @r#"
    {
      "stop": {
        "reason": "completed"
      },
      "final_value": {
        "summary": "A fictional pilot."
      },
      "transcript": [
        {
          "content": [],
          "role": "assistant"
        }
      ],
      "turns": 1,
      "tool_calls": 0,
      "usage": {
        "input_tokens": 100,
        "output_tokens": 20,
        "cache_read_tokens": 60,
        "cache_creation_tokens": 40,
        "web_search_requests": 1
      },
      "call_ids": [
        "0192cafe-0000-7000-8000-000000000001"
      ],
      "classes_seen": [
        "crm.pii"
      ],
      "provenance": {
        "ai_call_id": "0192cafe-0000-7000-8000-000000000001",
        "model": "claude-opus-5-5",
        "prompt_id": "tasks.summarize",
        "prompt_version": 1,
        "input_refs": [
          "N-12"
        ],
        "created_at": "2026-10-25T12:00:00Z"
      }
    }
    "#);
    let decoded: AgentOutcome =
        serde_json::from_value(serde_json::to_value(&outcome).unwrap()).unwrap();
    assert_eq!(decoded, outcome);
}

#[test]
fn agent_input_contains_the_call_fields_and_optional_resume() {
    let mut agent = AgentInput::from(input());
    agent.classes.push(DataClass::CrmPii);
    agent.resume = Some(vec![
        json!({"role":"assistant", "content":[{"type":"thinking", "signature":"fictional"}]}),
    ]);
    let encoded = serde_json::to_value(&agent).unwrap();
    assert_eq!(encoded["variables"]["domain"], "northstar.example");
    assert_eq!(encoded["classes"], json!(["crm.pii"]));
    assert_eq!(encoded["input_refs"], json!(["N-12"]));
    assert_eq!(
        serde_json::from_value::<AgentInput>(encoded).unwrap(),
        agent
    );
    assert!(
        serde_json::from_value::<CallInput>(json!({"variables":[], "classes":[], "input_refs":[]}))
            .is_err()
    );
}

#[test]
fn all_agent_stop_variants_round_trip() {
    for stop in [
        AgentStop::Completed,
        AgentStop::TurnLimit,
        AgentStop::ToolCallLimit,
        AgentStop::WallClock,
        AgentStop::Refused {
            category: Some("policy".into()),
        },
        AgentStop::Truncated {
            context_window: true,
        },
        AgentStop::ClassNotAllowed {
            class: DataClass::CrmPii,
        },
        AgentStop::Interrupted(AiError::Unavailable),
    ] {
        assert_eq!(
            serde_json::from_value::<AgentStop>(serde_json::to_value(&stop).unwrap()).unwrap(),
            stop
        );
    }
}

#[test]
fn batch_status_shape_and_item_errors() {
    let status = BatchStatus {
        processing: BatchProcessing::Ended,
        counts: BatchCounts {
            processing: 0,
            succeeded: 2,
            errored: 1,
            canceled: 3,
            expired: 4,
        },
        ended: Some(provenance().created_at),
    };
    insta::assert_json_snapshot!(status, @r#"
    {
      "processing": "ended",
      "counts": {
        "processing": 0,
        "succeeded": 2,
        "errored": 1,
        "canceled": 3,
        "expired": 4
      },
      "ended": "2026-10-25T12:00:00Z"
    }
    "#);
    assert_eq!(
        serde_json::from_value::<BatchStatus>(serde_json::to_value(&status).unwrap()).unwrap(),
        status
    );
    for processing in [
        BatchProcessing::InProgress,
        BatchProcessing::Canceling,
        BatchProcessing::Ended,
    ] {
        assert_eq!(
            serde_json::from_value::<BatchProcessing>(serde_json::to_value(processing).unwrap())
                .unwrap(),
            processing
        );
    }
    assert_eq!(
        serde_json::to_value(BatchId("batch_example".into())).unwrap(),
        json!("batch_example")
    );
    for result in [
        Ok(result(json!("done"))),
        Err(AiError::MissingOriginal),
        Err(AiError::AlreadyCollected {
            ai_call_id: provenance().ai_call_id,
        }),
    ] {
        let item = BatchItemResult {
            custom_id: "item_1".into(),
            result,
        };
        assert_eq!(
            serde_json::from_value::<BatchItemResult>(serde_json::to_value(&item).unwrap())
                .unwrap(),
            item
        );
    }
}
