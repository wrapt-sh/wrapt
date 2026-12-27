//! Threads can consume the preview event without linking the console implementation.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use uuid::Uuid;
use wrapt_console_api::{PreviewAcl, PreviewOpenedV1, PreviewVisibility};

#[test]
fn preview_event_round_trips_its_thread_acl_snapshot() {
    let event = PreviewOpenedV1 {
        thread_key: "TH-1".into(),
        port: 3000,
        url: "https://3000--th-1.preview.wrapt.example".into(),
        acl: PreviewAcl {
            visibility: PreviewVisibility::Restricted,
            principals: vec![Uuid::from_u128(7)],
            data_class: Some("recordings.private".into()),
        },
    };
    let value = serde_json::to_value(&event).unwrap();
    assert_eq!(value["acl"]["visibility"], "restricted");
    assert_eq!(value["port"], json!(3000));
    assert_eq!(
        serde_json::from_value::<PreviewOpenedV1>(value).unwrap(),
        event
    );
    let schema = schemars::schema_for!(PreviewOpenedV1);
    assert!(
        serde_json::to_value(schema).unwrap()["properties"]
            .get("acl")
            .is_some()
    );
}
