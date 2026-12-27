#![allow(clippy::unwrap_used)]

use rstest::rstest;
use wrapt_console_api::claims::Mode;
use wrapt_console_api::frames::{
    ClientFrame, ErrorCode, GatewayFrame, SUBPROTOCOL, SetupState, Viewer,
};

#[rstest]
#[case(ClientFrame::Resize { cols: 132, rows: 40 }, r#"{"t":"resize","cols":132,"rows":40}"#)]
#[case(ClientFrame::Ping, r#"{"t":"ping"}"#)]
#[case(ClientFrame::Window { name: "shell".into() }, r#"{"t":"window","name":"shell"}"#)]
#[case(ClientFrame::WindowOpen, r#"{"t":"window_open"}"#)]
#[case(ClientFrame::WindowClose { name: "shell-2".into() }, r#"{"t":"window_close","name":"shell-2"}"#)]
fn client_frame_golden(#[case] frame: ClientFrame, #[case] json: &str) {
    assert_eq!(serde_json::to_string(&frame).unwrap(), json);
    assert_eq!(ClientFrame::parse(json).unwrap(), frame);
}

#[rstest]
#[case(r#"{"t":"unknown"}"#)]
#[case(r#"{"t":"ping","extra":1}"#)]
#[case(r#"{"t":"window","name":"shell","extra":1}"#)]
#[case(r#"{"t":"resize","cols":80,"rows":24,"extra":1}"#)]
#[case(r#"{"t":"resize","cols":0,"rows":24}"#)]
#[case(r#"{"t":"resize","cols":80,"rows":0}"#)]
#[case(r#"{"t":"resize","cols":1001,"rows":24}"#)]
#[case(r#"{"t":"resize","cols":80,"rows":1001}"#)]
#[case(r#"{"t":"resize","cols":-1,"rows":24}"#)]
#[case(r#"{"t":"resize","cols":1.5,"rows":24}"#)]
#[case(r#"{"t":"resize","cols":65536,"rows":24}"#)]
#[case(r#"{"t":"resize","cols":80}"#)]
#[case(r#"{"t":"window","name":""}"#)]
#[case(r#"{"t":"window","name":"a:b"}"#)]
#[case(r#"{"t":"window","name":"a.b"}"#)]
#[case(r#"{"t":"window","name":"a\nb"}"#)]
#[case(r#"{"t":"window","name":"a\u007fb"}"#)]
#[case(r#"{"t":"ping","t":"window","name":"shell"}"#)]
#[case(r#"{"t":"window_open","name":"shell"}"#)]
#[case(r#"{"t":"window_open","extra":1}"#)]
#[case(r#"{"t":"window_close"}"#)]
#[case(r#"{"t":"window_close","name":""}"#)]
#[case(r#"{"t":"window_close","name":"a:b"}"#)]
#[case(r#"{"t":"window_close","name":"a.b"}"#)]
#[case(r#"{"t":"window_close","name":"a\nb"}"#)]
#[case(r#"{"t":"window_close","name":"shell","extra":1}"#)]
#[case(r#"{"t":"window_close","name":7}"#)]
#[case(r#"{"t":"ping"} {}"#)]
#[case("null")]
#[case("[]")]
#[case("not json")]
fn client_frame_refuses_invalid(#[case] json: &str) {
    assert!(ClientFrame::parse(json).is_err(), "{json}");
}

#[test]
fn client_frame_boundaries_and_unicode() {
    assert!(ClientFrame::parse(r#"{"t":"resize","cols":1,"rows":1000}"#).is_ok());
    for (name, accepted) in [("λ".repeat(64), true), ("a".repeat(65), false)] {
        for t in ["window", "window_close"] {
            let json = serde_json::json!({"t":t,"name":name}).to_string();
            assert_eq!(ClientFrame::parse(&json).is_ok(), accepted, "{t}");
        }
    }
    // WebSocket text must be decoded strictly before the &str parser is called.
    let mut invalid = b"{}".to_vec();
    invalid.insert(1, u8::MAX);
    assert!(std::str::from_utf8(&invalid).is_err());
}

#[rstest]
#[case(GatewayFrame::Mode { read_only: true }, r#"{"t":"mode","readOnly":true}"#)]
#[case(GatewayFrame::Mode { read_only: false }, r#"{"t":"mode","readOnly":false}"#)]
#[case(GatewayFrame::Exit { code: 0 }, r#"{"t":"exit","code":0}"#)]
#[case(GatewayFrame::Exit { code: -1 }, r#"{"t":"exit","code":-1}"#)]
#[case(GatewayFrame::Error { code: ErrorCode::SessionEnded }, r#"{"t":"error","code":"session_ended"}"#)]
#[case(GatewayFrame::Error { code: ErrorCode::ThreadSuspended }, r#"{"t":"error","code":"thread_suspended"}"#)]
#[case(GatewayFrame::Error { code: ErrorCode::Forbidden }, r#"{"t":"error","code":"forbidden"}"#)]
#[case(GatewayFrame::Error { code: ErrorCode::GatewayRestart }, r#"{"t":"error","code":"gateway_restart"}"#)]
#[case(GatewayFrame::Error { code: ErrorCode::Unavailable }, r#"{"t":"error","code":"unavailable"}"#)]
#[case(GatewayFrame::Pong, r#"{"t":"pong"}"#)]
#[case(GatewayFrame::CatchingUp, r#"{"t":"catching_up"}"#)]
#[case(GatewayFrame::Selected { window: "shell-2".into() }, r#"{"t":"selected","window":"shell-2"}"#)]
fn gateway_frame_golden(#[case] frame: GatewayFrame, #[case] json: &str) {
    assert_eq!(serde_json::to_string(&frame).unwrap(), json);
    assert_eq!(serde_json::from_str::<GatewayFrame>(json).unwrap(), frame);
    assert_eq!(SUBPROTOCOL, "harness.console.v1");
}

#[test]
fn status_frame_matches_adr_byte_for_byte() {
    let frame = GatewayFrame::Status {
        driver: "console".into(),
        viewers: vec![Viewer {
            user: "@mo".into(),
            mode: Mode::Interactive,
        }],
        windows: vec!["agent".into(), "shell".into(), "setup".into()],
        sized_by: Some("@mo".into()),
        tabs: false,
        setup: None,
    };
    let json = r#"{"t":"status","driver":"console","viewers":[{"user":"@mo","mode":"interactive"}],"windows":["agent","shell","setup"],"sizedBy":"@mo"}"#;
    assert_eq!(serde_json::to_string(&frame).unwrap(), json);
    assert_eq!(serde_json::from_str::<GatewayFrame>(json).unwrap(), frame);
    let empty = GatewayFrame::Status {
        driver: "none".into(),
        viewers: vec![],
        windows: vec![],
        sized_by: None,
        tabs: false,
        setup: None,
    };
    assert_eq!(
        serde_json::to_string(&empty).unwrap(),
        r#"{"t":"status","driver":"none","viewers":[],"windows":[]}"#
    );
}

#[rstest]
#[case(true, Some(SetupState::Running), r#","tabs":true,"setup":"running"}"#)]
#[case(true, Some(SetupState::Failed), r#","tabs":true,"setup":"failed"}"#)]
#[case(true, None, r#","tabs":true}"#)]
#[case(false, Some(SetupState::Failed), r#","setup":"failed"}"#)]
fn status_frame_carries_tabs_and_setup_only_when_set(
    #[case] tabs: bool,
    #[case] setup: Option<SetupState>,
    #[case] tail: &str,
) {
    let frame = GatewayFrame::Status {
        driver: "chat".into(),
        viewers: vec![],
        windows: vec!["agent".into(), "setup".into()],
        sized_by: None,
        tabs,
        setup,
    };
    let json =
        format!(r#"{{"t":"status","driver":"chat","viewers":[],"windows":["agent","setup"]{tail}"#);
    assert_eq!(serde_json::to_string(&frame).unwrap(), json);
    assert_eq!(serde_json::from_str::<GatewayFrame>(&json).unwrap(), frame);
}

#[test]
fn an_old_status_frame_still_parses_without_tabs_or_setup() {
    let old =
        r#"{"t":"status","driver":"console","viewers":[],"windows":["agent","shell","setup"]}"#;
    let GatewayFrame::Status { tabs, setup, .. } = serde_json::from_str(old).unwrap() else {
        panic!("not a status frame");
    };
    assert!(!tabs);
    assert_eq!(setup, None);
}
