//! The frozen wire shapes of plan `2026-11-03-mail-backend.md` section 3.2.

use serde_json::json;
use utoipa::ToSchema;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_outreach_api::{
    DraftStatus, MODULE, OutreachDraft, OutreachError, OutreachSendBody, OutreachSendList,
    OutreachSendRequest, PREFIX, SendErrorCode, SendStatus, SourceKind, SourceRef, codes,
};

#[test]
fn names_and_prefix() {
    assert_eq!(MODULE, "outreach");
    assert_eq!(PREFIX, wrapt_core::refs::Prefix::new("MD"));
    assert_eq!(wrapt_outreach_api::COLLECTION, "outreach");
}

#[test]
fn the_send_body_takes_the_documented_fields_and_nothing_else() {
    let body: OutreachSendBody = serde_json::from_value(json!({
        "to": ["a@x.example"], "subject": "Hi", "body_md": "Hello",
        "source_ref": {"kind": "crm_person", "ref": "P-12"}, "subject_refs": ["P-12", "C-4"]
    }))
    .unwrap();
    assert_eq!(body.to, ["a@x.example"]);
    assert!(body.cc.is_empty());
    let source = body.source_ref.unwrap();
    assert_eq!(
        (source.kind, source.reference.as_str()),
        (SourceKind::CrmPerson, "P-12")
    );
    assert!(
        serde_json::from_value::<OutreachSendBody>(
            json!({"to": ["a@x.example"], "subject": "s", "body_md": "b", "bcc": ["z@x.example"]})
        )
        .is_err()
    );
}

#[test]
fn source_ref_serialises_ref_not_reference() {
    let s = SourceRef {
        kind: SourceKind::LoopRun,
        reference: "L-3/run-2".into(),
    };
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"kind": "loop_run", "ref": "L-3/run-2"})
    );
}

#[test]
fn closed_enums_use_the_wire_strings() {
    let kinds: Vec<&str> = SourceKind::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "crm_person",
            "crm_company",
            "campaign_partner",
            "proposal",
            "meeting",
            "loop_run"
        ]
    );
    let status: Vec<&str> = SendStatus::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(status, ["sending", "sent", "failed"]);
    let errors: Vec<&str> = SendErrorCode::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        errors,
        [
            "mail_not_enabled",
            "unknown_outcome",
            "provider_rejected",
            "rate_limited",
            "transient"
        ]
    );
    let drafts: Vec<&str> = DraftStatus::ALL.iter().map(|k| k.as_str()).collect();
    assert_eq!(
        drafts,
        ["pending_submit", "proposed", "sent", "rejected", "expired"]
    );
    assert_eq!(SourceKind::parse("Meeting"), None);
    assert!("crm_person".parse::<SourceKind>().is_ok());
}

#[test]
fn the_send_request_and_list_round_trip() {
    let v = json!({
        "id": "0195c0de-0000-7000-8000-000000000001", "status": "failed",
        "to": ["a@x.example"], "cc": [], "subject": "Hi", "error_code": "unknown_outcome",
        "created_at": "2026-11-03T10:00:00Z", "subject_refs": [],
        "sender": {"name": "Maya Ortiz", "address": "maya@wrapt.example"}
    });
    let r: OutreachSendRequest = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(r.status, SendStatus::Failed);
    assert_eq!(r.error_code, Some(SendErrorCode::UnknownOutcome));
    assert!(r.sent_at.is_none() && r.source_ref.is_none());
    // Absent optionals are left out, not null.
    let back = serde_json::to_value(&r).unwrap();
    assert!(back.get("sent_at").is_none() && back.get("source_ref").is_none());
    let list: OutreachSendList =
        serde_json::from_value(json!({"items": [v], "next_cursor": null})).unwrap();
    assert_eq!(list.items.len(), 1);
    let out = serde_json::to_value(&list).unwrap();
    assert!(
        out["next_cursor"].is_null(),
        "next_cursor is always present"
    );
}

#[test]
fn a_draft_has_a_key_a_status_and_a_body_only_while_proposed() {
    let d: OutreachDraft = serde_json::from_value(json!({
        "id": "0195c0de-0000-7000-8000-000000000002", "key": "MD-12", "status": "proposed",
        "to": ["a@x.example"], "cc": [], "subject": "Hi", "body_md": "Hello", "proposal": "PC-4",
        "on_behalf_of": {"id": "0195c0de-0000-7000-8000-000000000003", "name": "Maya Ortiz"},
        "created_at": "2026-11-03T10:00:00Z"
    }))
    .unwrap();
    assert_eq!(d.key, "MD-12");
    assert_eq!(d.status, DraftStatus::Proposed);
}

#[test]
fn wrapper_schemas_are_prefixed_outreach() {
    for name in [
        OutreachSendBody::name(),
        OutreachSendRequest::name(),
        OutreachSendList::name(),
        OutreachDraft::name(),
        SourceRef::name(),
        SourceKind::name(),
        SendStatus::name(),
        SendErrorCode::name(),
        DraftStatus::name(),
    ] {
        assert!(name.starts_with("Outreach"), "{name}");
    }
}

#[test]
fn errors_map_to_adr_0004_codes_with_a_reason() {
    let e = OutreachError::MailNotEnabled;
    assert_eq!(e.error_code(), ErrorCode::Conflict);
    assert_eq!(e.reason(), Some("mail_not_enabled"));
    assert_eq!(
        OutreachError::ReconnectNeeded.reason(),
        Some("reconnect_needed")
    );
    assert_eq!(OutreachError::InFlight.error_code(), ErrorCode::Conflict);
    assert_eq!(OutreachError::InFlight.reason(), Some("in_flight"));
    assert_eq!(
        OutreachError::IdempotencyKeyReused.error_code(),
        ErrorCode::IdempotencyKeyReused
    );
    assert_eq!(
        OutreachError::IdempotencyKeyReused.reason(),
        Some("idempotency_key_reused")
    );
    assert_eq!(
        OutreachError::PrincipalNotAllowed.error_code(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        OutreachError::PrincipalNotAllowed.reason(),
        Some("principal_not_allowed")
    );
    assert_eq!(
        OutreachError::CrmUnavailable.error_code(),
        ErrorCode::ServiceUnavailable
    );
    assert_eq!(
        OutreachError::CrmUnavailable.reason(),
        Some("crm_unavailable")
    );
    assert_eq!(OutreachError::NotFound.error_code(), ErrorCode::NotFound);
    assert_eq!(
        OutreachError::Disabled.error_code(),
        ErrorCode::ServiceUnavailable
    );
    assert_eq!(OutreachError::Disabled.reason(), Some("mail_disabled"));
    let invalid = OutreachError::invalid("/to/0", codes::INVALID_RECIPIENT, "not an address");
    assert_eq!(invalid.error_code(), ErrorCode::ValidationFailed);
    assert_eq!(
        OutreachError::NotImplemented.error_code(),
        ErrorCode::Internal
    );
}

#[test]
fn the_validation_codes_are_the_closed_set() {
    assert_eq!(
        codes::ALL,
        [
            "invalid_recipient",
            "too_many_recipients",
            "header_injection",
            "subject_too_long",
            "body_too_large",
            "source_forbidden"
        ]
    );
}
