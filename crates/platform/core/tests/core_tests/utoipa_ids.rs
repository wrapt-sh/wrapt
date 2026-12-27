//! `wrapt_core::id!` used outside wrapt-core gets a `ToSchema` impl when the `utoipa` feature
//! is on, without the calling crate enabling anything (the `cfg` is evaluated in wrapt-core).
#![cfg(feature = "utoipa")]

use utoipa::{PartialSchema, ToSchema};

wrapt_core::id!(
    /// An id declared by a downstream crate.
    pub TicketId
);

#[test]
fn downstream_id_is_a_uuid_string_schema() {
    let json = serde_json::to_value(TicketId::schema()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "type": "string", "format": "uuid" })
    );
    assert_eq!(TicketId::name(), "TicketId");
}

#[test]
fn schema_matches_the_wire_format() {
    let id = TicketId::new();
    let wire = serde_json::to_value(id).unwrap();
    let text = wire.as_str().unwrap();
    assert_eq!(text.len(), 36);
    assert!(text.parse::<TicketId>().is_ok());
}
