#![allow(clippy::unwrap_used)]

use jiff::Timestamp;
use serde_json::json;
use wrapt_egress_api::internal::{
    BatchTooLarge, Channel, Confirmation, DIRECTORY_PATH, DirectoryResponse, EgressDenial,
    EgressRecord, Integrations, MAX_RECORDS_PER_BATCH, RECORDS_PATH, RecordBatch, RouteCredential,
    SandboxEgress, SessionResponse, Verdict, session_path,
};
use wrapt_egress_api::{DenyReason, EffectivePolicy, GlobalLists, PolicyInputs};

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn policy() -> EffectivePolicy {
    let lists = GlobalLists::parse(
        "pypi.org\n*.cdn.example.com\n",
        "evil.example.com\n",
        "docs.rs\n",
    )
    .unwrap();
    EffectivePolicy::compute(&lists, &PolicyInputs::default())
}

fn record(decision: Verdict) -> EgressRecord {
    EgressRecord {
        id: "01934f5e-0000-7000-8000-000000000001".into(),
        grant_id: Some("01934f5e-aaaa-7000-8000-000000000001".into()),
        sandbox: "sb-1".into(),
        subject: "TH-7".into(),
        channel: Channel::Connect,
        host: "pypi.org".into(),
        port: 443,
        decision,
        reason: None,
        bytes_up: 120,
        bytes_down: 4096,
        duration_ms: 35,
        at: ts("2026-10-25T10:00:00Z"),
    }
}

#[test]
fn directory_response_shape() {
    let dir = DirectoryResponse {
        sandboxes: vec![SandboxEgress {
            sandbox: "sb-1".into(),
            subject: "TH-7".into(),
            addresses: vec!["172.30.0.2".parse().unwrap(), "fd00:1::2".parse().unwrap()],
            policy: policy(),
            integrations: Integrations::from_credentials(["acme.crm".to_owned()].into()),
        }],
        generated_at: ts("2026-10-25T10:00:01Z"),
    };
    insta::assert_json_snapshot!(dir);
    let back: DirectoryResponse =
        serde_json::from_value(serde_json::to_value(&dir).unwrap()).unwrap();
    assert_eq!(back, dir);
}

fn session(acme: Option<&str>) -> SessionResponse {
    SessionResponse {
        grant_id: "01934f5e-aaaa-7000-8000-000000000001".into(),
        token: "fake-agent-token-for-tests-0001".into(),
        expires_at: ts("2026-10-25T10:30:00Z"),
        epoch: 3,
        cnf: Confirmation {
            sandbox: "sb-1".into(),
        },
        policies: json!({"tasks": {"write": "review"}}),
        toolsets: vec!["tasks".into(), "notes".into()],
        subject: "TH-7".into(),
        credentials: acme
            .map(|token| {
                (
                    "acme.crm".to_owned(),
                    RouteCredential {
                        token: token.into(),
                    },
                )
            })
            .into_iter()
            .collect(),
    }
}

#[test]
fn session_response_shape() {
    insta::assert_json_snapshot!(
        "session_with_a_credential",
        session(Some("fake-acme-token-for-tests-0002"))
    );
    insta::assert_json_snapshot!("session_without_credentials", session(None));
    let s = session(None);
    let back: SessionResponse = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

#[test]
fn debug_never_prints_tokens() {
    let s = session(Some("fake-acme-token-for-tests-0002"));
    for shown in [
        format!("{s:?}"),
        format!("{s:#?}"),
        format!("{:?}", s.credentials),
    ] {
        assert!(!shown.contains("fake-agent-token"), "{shown}");
        assert!(!shown.contains("fake-acme-token"), "{shown}");
        assert!(shown.contains("redacted"), "{shown}");
    }
    assert!(format!("{s:?}").contains("sb-1"));
}

#[test]
fn record_batch_shape_and_limit() {
    let mut denied = record(Verdict::Deny).with_deny_reason(DenyReason::NotAllowed);
    denied.channel = Channel::Fetch;
    let batch = RecordBatch {
        records: vec![record(Verdict::Allow), denied],
    };
    insta::assert_json_snapshot!(batch);
    let back: RecordBatch = serde_json::from_value(serde_json::to_value(&batch).unwrap()).unwrap();
    assert_eq!(back, batch);

    assert_eq!(MAX_RECORDS_PER_BATCH, 500);
    let at_limit = RecordBatch {
        records: vec![record(Verdict::Allow); 500],
    };
    assert!(at_limit.validate().is_ok());
    let over = RecordBatch {
        records: vec![record(Verdict::Allow); 501],
    };
    assert_eq!(over.validate(), Err(BatchTooLarge(501)));
}

#[test]
fn a_record_without_reason_parses_and_all_channels_have_wire_names() {
    let r: EgressRecord = serde_json::from_value(json!({
        "id": "rec-1", "sandbox": "sb-1", "subject": "TH-7", "channel": "mcp", "host": "mcp.sb.wrapt.example",
        "port": 80, "decision": "allow", "bytes_up": 1, "bytes_down": 2, "duration_ms": 3,
        "at": "2026-10-25T10:00:00Z"
    }))
    .unwrap();
    assert_eq!(r.reason, None);
    for (c, name) in [
        (Channel::Connect, "connect"),
        (Channel::Http, "http"),
        (Channel::Credential, "credential"),
        (Channel::Mcp, "mcp"),
        (Channel::Fetch, "fetch"),
    ] {
        assert_eq!(c.as_str(), name);
        assert_eq!(serde_json::to_value(c).unwrap(), json!(name));
    }
    assert!(serde_json::from_value::<EgressRecord>(json!({"channel": "llm"})).is_err());
}

#[test]
fn denials_come_from_deny_records_only() {
    let denied = record(Verdict::Deny).with_deny_reason(DenyReason::ForbiddenAddress);
    let d: Option<EgressDenial> = (&denied).into();
    let d = d.unwrap();
    assert_eq!(
        (d.sandbox.as_str(), d.host.as_str(), d.reason.as_str()),
        ("sb-1", "pypi.org", "forbidden_address")
    );
    let none: Option<EgressDenial> = (&record(Verdict::Allow)).into();
    assert!(none.is_none());
}

#[test]
fn route_paths() {
    assert_eq!(DIRECTORY_PATH, "/api/internal/sandbox/egress");
    assert_eq!(RECORDS_PATH, "/api/internal/sandbox/egress/records");
    assert_eq!(session_path("sb-1"), "/api/internal/sandbox/sb-1/session");
}

/// OS7d T6: the directory's integrations are a set of credential ids, omitted when empty.
#[test]
fn integrations_are_credential_ids() {
    let some = Integrations::from_credentials(["acme.crm".to_owned()].into());
    assert!(some.grants("acme.crm") && !some.grants("other"));
    let wire = serde_json::to_value(&some).unwrap();
    assert_eq!(wire, json!({"credentials": ["acme.crm"]}));
    assert_eq!(serde_json::from_value::<Integrations>(wire).unwrap(), some);
    let none = Integrations::default();
    assert!(!none.grants("acme.crm"));
    assert_eq!(serde_json::to_value(&none).unwrap(), json!({}));
    assert_eq!(
        serde_json::from_value::<Integrations>(json!({})).unwrap(),
        none
    );
}

/// OS7d T6: a session may carry credentials by id; the map is omitted when empty and a session
/// without it still reads.
#[test]
fn session_credentials_are_optional() {
    let wire = serde_json::to_value(session(None)).unwrap();
    assert!(wire.get("credentials").is_none());
    let back: SessionResponse = serde_json::from_value(wire).unwrap();
    assert!(back.credentials.is_empty());
    let with = session(Some("fake-acme-token-for-tests"));
    let back: SessionResponse =
        serde_json::from_value(serde_json::to_value(&with).unwrap()).unwrap();
    assert_eq!(back, with);
}
