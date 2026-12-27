#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_runner_api::protocol::*;
use wrapt_runner_api::provider::*;

fn all() -> Vec<(SandboxError, i64)> {
    vec![
        (SandboxError::InvalidRequest("bad".into()), -32010),
        (
            SandboxError::NotFound {
                kind: "machine",
                id: "m-1".into(),
            },
            -32011,
        ),
        (SandboxError::Conflict("c".into()), -32012),
        (SandboxError::Busy("b".into()), -32013),
        (
            SandboxError::CapacityExhausted { running: 2, max: 3 },
            -32014,
        ),
        (SandboxError::ImageMissing("img".into()), -32015),
        (SandboxError::PlaneUnavailable("down".into()), -32016),
        (SandboxError::NotThreadsVm("vm".into()), -32017),
        (
            SandboxError::Boot {
                failed_units: vec!["a.service".into(), "b.service".into()],
            },
            -32018,
        ),
        (SandboxError::Timeout("slow".into()), -32019),
        (SandboxError::Unsupported("snapshots"), -32020),
        (SandboxError::Backend("boom".into()), -32021),
    ]
}

#[test]
fn every_variant_maps_to_its_code_and_back() {
    for (error, code) in all() {
        let wire = rpc_error_from(&error);
        assert_eq!(wire.code, code, "{error:?}");
        let back = sandbox_error_from(&wire);
        assert_eq!(format!("{back:?}"), format!("{error:?}"));
        assert_eq!(back.is_retryable(), error.is_retryable());
    }
}

#[test]
fn error_survives_a_json_round_trip() {
    for (error, _) in all() {
        let text = serde_json::to_string(&rpc_error_from(&error)).unwrap();
        let wire: RpcError = serde_json::from_str(&text).unwrap();
        assert_eq!(
            format!("{:?}", sandbox_error_from(&wire)),
            format!("{error:?}")
        );
    }
}

#[test]
fn unknown_strings_are_normalised() {
    let not_found = RpcError {
        code: -32011,
        message: "x".into(),
        data: Some(json!({"kind": "attacker-chosen", "id": "x"})),
    };
    match sandbox_error_from(&not_found) {
        SandboxError::NotFound { kind, id } => {
            assert_eq!(kind, "resource");
            assert_eq!(id, "x");
        }
        other => panic!("{other:?}"),
    }
    let unsupported = RpcError {
        code: -32020,
        message: "y".into(),
        data: Some(json!({"feature": "anything"})),
    };
    assert!(matches!(
        sandbox_error_from(&unsupported),
        SandboxError::Unsupported("runner operation")
    ));
    for known in ["snapshots", "runtime files", "memory suspend"] {
        let wire = rpc_error_from(&SandboxError::Unsupported(match known {
            "snapshots" => "snapshots",
            "runtime files" => "runtime files",
            _ => "memory suspend",
        }));
        assert!(matches!(
            sandbox_error_from(&wire),
            SandboxError::Unsupported(f) if f == known
        ));
    }
}

#[test]
fn unknown_code_and_bad_data_become_backend() {
    let unknown = RpcError {
        code: -31999,
        message: "odd".into(),
        data: None,
    };
    match sandbox_error_from(&unknown) {
        SandboxError::Backend(text) => assert!(text.contains("-31999") && text.contains("odd")),
        other => panic!("{other:?}"),
    }
    for (code, data) in [
        (-32011, json!("not an object")),
        (-32014, json!({"running": "x"})),
        (-32018, json!({"failed_units": 3})),
    ] {
        let wire = RpcError {
            code,
            message: "m".into(),
            data: Some(data),
        };
        assert!(matches!(
            sandbox_error_from(&wire),
            SandboxError::Backend(_)
        ));
    }
    let missing = RpcError {
        code: -32014,
        message: "m".into(),
        data: None,
    };
    assert!(matches!(
        sandbox_error_from(&missing),
        SandboxError::Backend(_)
    ));
}

#[test]
fn protocol_codes_map_as_specified() {
    let invalid = RpcError {
        code: INVALID_PARAMS,
        message: "bad params".into(),
        data: None,
    };
    assert!(matches!(
        sandbox_error_from(&invalid),
        SandboxError::InvalidRequest(_)
    ));
    for code in [INTERNAL_ERROR, METHOD_NOT_FOUND, PARSE_ERROR] {
        let wire = RpcError {
            code,
            message: "x".into(),
            data: None,
        };
        assert!(matches!(
            sandbox_error_from(&wire),
            SandboxError::Backend(_)
        ));
    }
}

#[test]
fn negotiation_errors_carry_supported_versions() {
    let wire = unsupported_protocol_error(&[1]);
    assert_eq!(wire.code, UNSUPPORTED_PROTOCOL);
    assert_eq!(wire.data.unwrap()["supported"], json!([1]));
    assert_eq!(NOT_INITIALIZED, -32002);
    assert_eq!(ALREADY_INITIALIZED, -32003);
}

#[test]
fn a_rejected_runtime_file_error_never_carries_the_secret() {
    let wire = RuntimeFileWire {
        path: "/run/wrapt/env".parse().unwrap(),
        owner: RuntimeOwner::Dev,
        mode: 0o644,
        contents_b64: "c3VwZXItc2VjcmV0LWJ5dGVz".into(),
    };
    let error = wire.into_file().unwrap_err();
    let rpc = rpc_error_from(&error);
    let text = serde_json::to_string(&rpc).unwrap();
    assert!(!text.contains("super-secret"));
    assert!(!text.contains("c3VwZXI"));
}
