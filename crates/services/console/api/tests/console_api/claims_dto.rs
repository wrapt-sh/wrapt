#![allow(clippy::unwrap_used)]

use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use wrapt_console_api::claims::{AUDIENCE, ConsoleClaims, Mode, TicketKind};
use wrapt_console_api::dto::*;

#[test]
fn claims_golden_json() {
    assert_eq!(AUDIENCE, "console-gateway");
    let mut claims = ConsoleClaims {
        thr: "TH-1".into(),
        sbx: "th-1".into(),
        knd: TicketKind::Console,
        mode: Mode::Interactive,
        win: Some("shell".into()),
        hdl: "@mo".into(),
        port: None,
    };
    assert_eq!(
        serde_json::to_string(&claims).unwrap(),
        r#"{"thr":"TH-1","sbx":"th-1","knd":"console","mode":"interactive","win":"shell","hdl":"@mo"}"#
    );
    claims.knd = TicketKind::Ssh;
    claims.win = None;
    assert_eq!(
        serde_json::to_string(&claims).unwrap(),
        r#"{"thr":"TH-1","sbx":"th-1","knd":"ssh","mode":"interactive","hdl":"@mo"}"#
    );
    claims.knd = TicketKind::Preview;
    claims.mode = Mode::ReadOnly;
    claims.port = Some(3000);
    let json =
        r#"{"thr":"TH-1","sbx":"th-1","knd":"preview","mode":"read-only","hdl":"@mo","port":3000}"#;
    assert_eq!(serde_json::to_string(&claims).unwrap(), json);
    assert_eq!(serde_json::from_str::<ConsoleClaims>(json).unwrap(), claims);
}

#[test]
fn ticket_request_defaults_to_console_and_refuses_preview() {
    let request: ConsoleTicketRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(request.kind, TicketKind::Console);
    assert_eq!(request.window, None);
    assert_eq!(request.mode, None);
    assert!(serde_json::from_str::<ConsoleTicketRequest>(r#"{"kind":"preview"}"#).is_err());
    let request: ConsoleTicketRequest =
        serde_json::from_str(r#"{"window":"shell","mode":"read-only","kind":"ssh"}"#).unwrap();
    assert_eq!(request.kind, TicketKind::Ssh);
    assert_eq!(request.mode, Some(Mode::ReadOnly));
}

fn roundtrip<T: Serialize + DeserializeOwned>(value: serde_json::Value) {
    let expected = value.clone();
    let dto: T = serde_json::from_value(value).unwrap();
    assert_eq!(serde_json::to_value(dto).unwrap(), expected);
}

#[test]
fn internal_dtos_wire_shapes() {
    let id = "00000000-0000-0000-0000-000000000001";
    let at = "2026-10-25T12:00:00Z";
    roundtrip::<AccessCheckRequest>(
        json!({"checks":[{"id":"connection-1","thread_key":"TH-1","user_id":id,"need":"interactive"},{"id":"connection-2","thread_key":"TH-1","user_id":id,"need":"read-only"},{"id":"connection-3","thread_key":"TH-1","user_id":id,"need":"view"}]}),
    );
    roundtrip::<AccessCheckResponse>(
        json!({"results":[{"id":"connection-1","allowed":true,"mode":"interactive","role":"owner","handle":"@mo","sandbox":{"sandbox_id":"th-1","machine_id":"machine-1","state":"ready"},"frozen":false},{"id":"connection-2","allowed":false,"frozen":true,"denial":"forbidden"}]}),
    );
    roundtrip::<TunnelRegisterRequest>(
        json!({"sandbox_id":"th-1","thread_key":"TH-1","machine_id":"machine-1"}),
    );
    roundtrip::<TunnelRegisterResponse>(json!({"thread_id":id,"current":true}));
    roundtrip::<RecordingRegister>(
        json!({"recording_id":id,"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","window":"shell","pane":"%1","seq":0,"started_at":at,"ended_at":at,"bytes":100,"sha256":"ab".repeat(32)}),
    );
    roundtrip::<RecordingRegisterResponse>(
        json!({"state":"pending","upload_url":"https://objects.wrapt.example/staging","staging_key":"incoming/recordings/example"}),
    );
    roundtrip::<RecordingRegisterResponse>(json!({"state":"ready"}));
    roundtrip::<RecordingComplete>(json!({"staging_key":"incoming/recordings/example"}));
    for event in ["opened", "closed", "mode_changed"] {
        for kind in ["console", "ssh"] {
            roundtrip::<SessionEvent>(
                json!({"event":event,"kind":kind,"thread_key":"TH-1","user_id":id,"mode":"interactive","window":"shell","started_at":at,"ended_at":at,"bytes_in":10,"bytes_out":20}),
            );
        }
    }
    roundtrip::<PortsReport>(
        json!({"thread_key":"TH-1","sandbox_id":"th-1","machine_id":"machine-1","ports":[{"port":3000,"process":"node"}]}),
    );
    roundtrip::<SshCaResponse>(json!({"public_key":"ssh-ed25519 fictional-test-key"}));
}

#[test]
fn public_dtos_have_openapi_schemas_and_timestamp_strings() {
    fn schema<T: utoipa::ToSchema>() {}
    schema::<ConsoleTicketRequest>();
    schema::<ConsoleTicketResponse>();
    schema::<SshCertRequest>();
    schema::<SshCertResponse>();
    let ticket_schema =
        serde_json::to_value(<ConsoleTicketRequest as utoipa::PartialSchema>::schema()).unwrap();
    assert_eq!(
        ticket_schema["properties"]["kind"]["enum"],
        json!(["console", "ssh"])
    );
    assert_eq!(ticket_schema["properties"]["kind"]["default"], "console");
    roundtrip::<ConsoleTicketResponse>(
        json!({"url":"wss://sandbox.wrapt.example/console","ticket":"fictional-ticket","expires_in":60,"mode":"interactive"}),
    );
    roundtrip::<SshCertRequest>(json!({"public_key":"ssh-ed25519 fictional-test-key"}));
    roundtrip::<SshCertResponse>(
        json!({"certificate":"fictional-certificate","valid_after":"2026-10-25T12:00:00Z","valid_before":"2026-10-25T12:15:00Z","principal":"dev","key_id":"@mo/TH-1"}),
    );
}
