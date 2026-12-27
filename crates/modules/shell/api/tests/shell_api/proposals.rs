//! The proposals contract, pinned to ADR-0090 and ADR-0027.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_shell_api::events::*;
use wrapt_shell_api::*;

fn names<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(all: &[T], wire: &[&str]) {
    assert_eq!(all.len(), wire.len());
    for (value, wire) in all.iter().zip(wire) {
        assert_eq!(serde_json::to_value(value).unwrap(), json!(wire));
        assert_eq!(&serde_json::from_value::<T>(json!(wire)).unwrap(), value);
    }
    assert!(serde_json::from_value::<T>(json!("unknown")).is_err());
}

#[test]
fn review_enum_wire_strings_match_adr_0090() {
    names(
        ProposalState::ALL,
        &[
            "pending",
            "approved",
            "applied",
            "failed",
            "rejected",
            "expired",
            "withdrawn",
            "auto_applied",
            "reverted",
        ],
    );
    names(
        ProposalClass::ALL,
        &[
            "entity_patch",
            "entity_create",
            "long_text",
            "outbound_action",
        ],
    );
    names(
        RejectReason::ALL,
        &["wrong", "low_quality", "not_needed", "duplicate", "other"],
    );
    names(Operation::ALL, &["apply", "revert"]);
    names(
        DiffValueType::ALL,
        &[
            "text", "number", "enum", "people", "refs", "list", "date", "money",
        ],
    );
    for state in ProposalState::ALL {
        assert_eq!(state.to_string().parse::<ProposalState>().unwrap(), *state);
    }
    assert_eq!(module_names::REVIEW, "review");
}

#[test]
fn review_diff_samples_match_adr_0027_including_edits() {
    let samples = [
        json!({"class":"entity_patch","rows":[{"field":"name","label":"Name","value_type":"text","before":"A","after":"C","source":{"label":"Company","url":"https://acme.example/about","ref":"C-1","quote":"A"},"confidence":0.9,"edited":true,"proposed":"B"}]}),
        json!({"class":"entity_create","entity_kind":"crm.company","fields":[{"label":"Name","value":"Acme","value_type":"text"}]}),
        json!({"class":"long_text","field":"body","before_md":"A","after_md":"C","proposed_md":"B"}),
        json!({"class":"outbound_action","channel":"email","text":"Hello","limit":500,"send_at":"2026-10-24T10:00:00Z","recipients":["reader@acme.example"]}),
        json!({"class":"entity_patch","rows":[{"field":"name","label":"Name","value_type":"text","before":null,"after":"B"}]}),
        json!({"class":"long_text","field":"body","before_md":"A","after_md":"B"}),
        json!({"class":"outbound_action","channel":"email","text":"Hello"}),
    ];
    for sample in samples {
        let diff: DiffDoc = serde_json::from_value(sample.clone()).unwrap();
        assert_eq!(serde_json::to_value(diff).unwrap(), sample);
    }
    // Explicit null is a real edited value, distinct from an absent `proposed`.
    let sample = json!({"class":"entity_patch","rows":[{"field":"name","label":"Name","value_type":"text","before":"A","after":"B","edited":true,"proposed":null}]});
    let diff: DiffDoc = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(diff).unwrap(), sample);
    let _ = schemars::schema_for!(DiffDoc);
    fn openapi<T: utoipa::ToSchema>() {}
    openapi::<DiffDoc>();
}

#[test]
fn review_apply_error_certainty_covers_every_variant() {
    let cases = [
        (
            ApplyError::Refused {
                code: ErrorCode::Forbidden,
                message: "refused".into(),
            },
            true,
        ),
        (ApplyError::Stale { current: json!({}) }, true),
        (ApplyError::Conflict { current: json!({}) }, true),
        (ApplyError::Unsupported, true),
        (ApplyError::Fenced, true),
        (ApplyError::Unknown("lost acknowledgement".into()), false),
    ];
    for (error, certain) in cases {
        assert_eq!(error.is_certain(), certain, "{error:?}");
    }
}

#[test]
fn review_shell_error_codes() {
    for (error, code) in [
        (
            ShellError::Stale { current: json!({}) },
            ErrorCode::ProposalStale,
        ),
        (
            ShellError::RevertConflict { current: json!({}) },
            ErrorCode::RevertConflict,
        ),
        (ShellError::TooLarge, ErrorCode::PayloadTooLarge),
        (
            ShellError::IdempotencyKeyReused,
            ErrorCode::IdempotencyKeyReused,
        ),
    ] {
        assert_eq!(error.error_code(), code);
    }
}

#[test]
fn review_event_names_and_payload_have_only_d12_fields() {
    assert_eq!(
        [
            PROPOSAL_SUBMITTED,
            PROPOSAL_APPROVED,
            PROPOSAL_APPLIED,
            PROPOSAL_FAILED,
            PROPOSAL_REJECTED,
            PROPOSAL_EXPIRED,
            PROPOSAL_WITHDRAWN,
            PROPOSAL_AUTO_APPLIED,
            PROPOSAL_REVERTED,
        ],
        [
            "review.proposal.submitted",
            "review.proposal.approved",
            "review.proposal.applied",
            "review.proposal.failed",
            "review.proposal.rejected",
            "review.proposal.expired",
            "review.proposal.withdrawn",
            "review.proposal.auto_applied",
            "review.proposal.reverted"
        ]
    );
    let schema = serde_json::to_value(schemars::schema_for!(ProposalEventV1)).unwrap();
    let properties = schema["properties"].as_object().unwrap();
    let expected = [
        "id",
        "key",
        "kind",
        "class",
        "state",
        "source_ref",
        "source_id",
        "created_by",
        "reviewers",
        "decided_by",
        "reason_code",
    ];
    assert_eq!(properties.len(), expected.len());
    for field in expected {
        assert!(properties.contains_key(field));
    }
    let sample: Value = json!({"id":"01920000-0000-7000-8000-000000000001","key":"PC-1","kind":"crm.field","class":"entity_patch","state":"rejected","source_ref":"user","source_id":null,"created_by":"01920000-0000-7000-8000-000000000002","reviewers":[],"decided_by":"user","reason_code":"wrong"});
    let event: ProposalEventV1 = serde_json::from_value(sample.clone()).unwrap();
    assert_eq!(serde_json::to_value(event).unwrap(), sample);
}
