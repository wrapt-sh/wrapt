#![allow(clippy::unwrap_used, clippy::expect_used)]

use secrecy::{ExposeSecret, SecretSlice};
use serde_json::json;
use wrapt_runner_api::protocol::*;
use wrapt_runner_api::provider::*;

fn parse(line: &str) -> Result<Frame, FrameError> {
    parse_frame(line.as_bytes())
}

#[test]
fn request_round_trips_as_one_line() {
    let frame = Frame::Request {
        id: Id::Num(7),
        method: METHOD_TERMINATE.into(),
        params: json!({"m": "x"}),
    };
    let line = frame.to_line().unwrap();
    assert!(!line.contains('\n'));
    assert_eq!(parse(&line).unwrap(), frame);
    let value: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["jsonrpc"], "2.0");
}

#[test]
fn string_ids_and_responses_round_trip() {
    let ok = Frame::Response {
        id: Some(Id::Str("a-1".into())),
        outcome: Ok(json!({"x": 1})),
    };
    assert_eq!(parse(&ok.to_line().unwrap()).unwrap(), ok);
    let null_result = Frame::Response {
        id: Some(Id::Num(1)),
        outcome: Ok(serde_json::Value::Null),
    };
    assert_eq!(parse(&null_result.to_line().unwrap()).unwrap(), null_result);
}

#[test]
fn notification_and_error_round_trip() {
    let note = Frame::Notification {
        method: METHOD_GUEST_LINE.into(),
        params: json!({"session": "s", "line": "{}"}),
    };
    assert_eq!(parse(&note.to_line().unwrap()).unwrap(), note);
    let err = Frame::Response {
        id: Some(Id::Num(3)),
        outcome: Err(RpcError {
            code: -32011,
            message: "gone".into(),
            data: Some(json!({"kind": "machine", "id": "m"})),
        }),
    };
    assert_eq!(parse(&err.to_line().unwrap()).unwrap(), err);
}

#[test]
fn bad_frames_are_refused_with_the_right_code() {
    let long = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"x","params":"{}"}}"#,
        "a".repeat(MAX_FRAME_BYTES)
    );
    assert_eq!(parse(&long).unwrap_err().code, INVALID_REQUEST);
    let non_utf8 = parse_frame(&[b'{', 0xff, 0xfe, b'}']).unwrap_err();
    assert_eq!(non_utf8.code, PARSE_ERROR);
    assert_eq!(parse("{not json").unwrap_err().code, PARSE_ERROR);
    assert_eq!(parse("[]").unwrap_err().code, INVALID_REQUEST);
    let batch = r#"[{"jsonrpc":"2.0","id":1,"method":"capabilities"}]"#;
    assert_eq!(parse(batch).unwrap_err().code, INVALID_REQUEST);
    let wrong_version = r#"{"jsonrpc":"1.0","id":9,"method":"capabilities"}"#;
    let error = parse(wrong_version).unwrap_err();
    assert_eq!(error.code, INVALID_REQUEST);
    assert_eq!(error.id, Some(Id::Num(9)));
    assert_eq!(
        parse(r#"{"jsonrpc":"2.0","id":2}"#).unwrap_err().code,
        INVALID_REQUEST
    );
}

#[test]
fn oversized_frames_cannot_be_encoded() {
    let frame = Frame::Notification {
        method: "x".into(),
        params: json!("a".repeat(MAX_FRAME_BYTES)),
    };
    assert_eq!(frame.to_line().unwrap_err().code, INVALID_REQUEST);
}

fn path(value: &str) -> RuntimePath {
    value.parse().unwrap()
}

#[test]
fn runtime_file_round_trips_through_the_wire_form() {
    let file = RuntimeFile::new(
        path("/run/wrapt/env"),
        RuntimeOwner::Dev,
        0o600,
        SecretSlice::from(b"token-bytes".to_vec()),
    )
    .unwrap();
    let wire = RuntimeFileWire::from_file(&file);
    let json = serde_json::to_value(&wire).unwrap();
    assert_eq!(json["owner"], "dev");
    assert_eq!(json["mode"], 0o600);
    let back: RuntimeFileWire = serde_json::from_value(json).unwrap();
    let rebuilt = back.into_file().unwrap();
    assert_eq!(rebuilt.path().as_str(), "/run/wrapt/env");
    assert_eq!(rebuilt.contents().expose_secret(), b"token-bytes");
}

#[test]
fn mode_rule_is_enforced_on_the_wire() {
    let wire = |path: &str, mode: u32| RuntimeFileWire {
        path: path.parse().unwrap(),
        owner: RuntimeOwner::Root,
        mode,
        contents_b64: "AA==".into(),
    };
    assert!(wire("/run/wrapt/tunnel/ca.pem", 0o644).into_file().is_ok());
    assert!(
        wire("/run/wrapt/tunnel/cert.pem", 0o644)
            .into_file()
            .is_ok()
    );
    assert!(matches!(
        wire("/run/wrapt/other", 0o644).into_file(),
        Err(SandboxError::InvalidRequest(_))
    ));
}

#[test]
fn invalid_base64_is_invalid_request_and_never_echoed() {
    let wire = RuntimeFileWire {
        path: path("/run/wrapt/env"),
        owner: RuntimeOwner::Dev,
        mode: 0o600,
        contents_b64: "s3cr3t!!not-base64".into(),
    };
    let error = wire.into_file().unwrap_err();
    assert!(matches!(error, SandboxError::InvalidRequest(_)));
    assert!(!error.to_string().contains("s3cr3t"));
}

#[test]
fn wire_debug_redacts_contents() {
    let wire = RuntimeFileWire {
        path: path("/run/wrapt/env"),
        owner: RuntimeOwner::Dev,
        mode: 0o600,
        contents_b64: "c2VjcmV0LXZhbHVl".into(),
    };
    let text = format!("{wire:?}");
    assert!(!text.contains("c2VjcmV0"));
    assert!(text.contains("REDACTED"));
}

#[test]
fn initialize_secrets_are_redacted_in_debug() {
    let params = InitializeParams {
        protocol_versions: vec![1],
        profile: "p".into(),
        config: json!({}),
        secrets: [("key".to_string(), "hunter2".to_string())].into(),
        conformance: false,
    };
    assert!(!format!("{params:?}").contains("hunter2"));
}

#[test]
fn instance_is_an_optional_request_field() {
    let value = json!({"ws": "harness-ws-a", "instance": 2});
    let tagged: Instanced<DeleteWorkspaceParams> = serde_json::from_value(value).unwrap();
    assert_eq!(tagged.instance, Some(2));
    let plain: Instanced<DeleteWorkspaceParams> =
        serde_json::from_value(json!({"ws": "harness-ws-a"})).unwrap();
    assert_eq!(plain.instance, None);
    let out = serde_json::to_value(&plain).unwrap();
    assert!(out.get("instance").is_none());
    assert_eq!(out["ws"], "harness-ws-a");
}

#[test]
fn methods_cover_the_eof_close_and_conformance_names() {
    assert_eq!(METHOD_GUEST_EOF, "guest.eof");
    assert_eq!(METHOD_GUEST_CLOSE, "guest.close");
    assert_eq!(
        METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES,
        "conformance.restore_channel_images"
    );
    assert_eq!(METHOD_CONFORMANCE_NEW_INSTANCE, "conformance.new_instance");
}
