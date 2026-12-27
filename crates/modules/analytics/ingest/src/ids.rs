//! Deterministic person and message IDs (ADR-0062, plan DT3 D7 and D10).
//!
//! **This is a one-way door.** Every derived UUID is stored in `events.person_id` and in the
//! identity graph; changing a namespace string, the root UUID or a byte layout below would split
//! every person's history. The golden vectors in the tests were computed independently (RFC 4122
//! UUIDv5 = SHA-1 over `namespace bytes ‖ name`) and must never change.
//!
//! All namespaces derive from one fixed [`ROOT`]:
//!
//! | Namespace | Name hashed under [`ROOT`] |
//! |---|---|
//! | [`ns_users`]`(n)` | `"harness/users/" + n` (UTF-8) |
//! | [`ns_anon`]`(n)` | `"harness/anon/" + n` |
//! | [`ns_cookieless`]`()` | `"harness/cookieless"` |
//! | [`ns_message`]`()` | `"harness/message"` |
//!
//! Person IDs:
//!
//! * [`person_id_for_user`]: `UUIDv5(ns_users(namespace), user_id as UTF-8)`;
//! * [`person_id_for_anonymous`]: `UUIDv5(ns_anon(namespace), anonymous_id as UTF-8)`;
//! * [`person_id_for_cookieless`]: `UUIDv5(NS_COOKIELESS, property_id ‖ day ‖ visitor_hash)`
//!   where the name is exactly 20 bytes: `property_id` as **big-endian u16** (2 bytes), `day` as
//!   its **ISO 8601 date text** `YYYY-MM-DD` in ASCII (10 bytes, the property's local day), and
//!   `visitor_hash` as a **big-endian u64** (8 bytes);
//! * [`message_uuid`]: `UUIDv5(NS_MESSAGE, property_id ‖ message_id)` with `property_id` as a
//!   big-endian u16 (2 bytes) followed by the message ID as UTF-8 (D7: retries of a plain
//!   Segment-style library still deduplicate).

use jiff::civil::Date;
use uuid::Uuid;

/// The fixed root of every namespace below. Arbitrary but permanent.
pub const ROOT: Uuid = Uuid::from_u128(0x5f0b_6d1e_8c3a_4f27_9b14_7e2a_9c40_d5b3);

fn v5(namespace: &Uuid, name: &[u8]) -> Uuid {
    Uuid::new_v5(namespace, name)
}

/// The namespace of user-ID person IDs of an identity `namespace` (`acme.example`).
#[must_use]
pub fn ns_users(namespace: &str) -> Uuid {
    v5(&ROOT, format!("harness/users/{namespace}").as_bytes())
}

/// The namespace of anonymous-ID person IDs of an identity `namespace`.
#[must_use]
pub fn ns_anon(namespace: &str) -> Uuid {
    v5(&ROOT, format!("harness/anon/{namespace}").as_bytes())
}

/// The namespace of cookieless person IDs: `UUIDv5(ROOT, "harness/cookieless")`, written out so
/// it is a constant (a test derives it again).
pub const NS_COOKIELESS: Uuid = Uuid::from_u128(0x2802_703c_6167_5246_b965_9b29_b1db_8bc1);

/// The namespace of derived message UUIDs: `UUIDv5(ROOT, "harness/message")`, written out as a
/// constant (a test derives it again).
pub const NS_MESSAGE: Uuid = Uuid::from_u128(0x4d49_f1a0_6878_5151_8b6e_9dc6_7823_4b90);

/// The person of a signed-in user.
#[must_use]
pub fn person_id_for_user(namespace: &str, user_id: &str) -> Uuid {
    v5(&ns_users(namespace), user_id.as_bytes())
}

/// The person of an anonymous (cookie) identifier.
#[must_use]
pub fn person_id_for_anonymous(namespace: &str, anonymous_id: &str) -> Uuid {
    v5(&ns_anon(namespace), anonymous_id.as_bytes())
}

/// The person of a cookieless visitor on `day` (the property's local day).
#[must_use]
pub fn person_id_for_cookieless(property_id: u16, day: Date, visitor_hash: u64) -> Uuid {
    let mut name = Vec::with_capacity(20);
    name.extend_from_slice(&property_id.to_be_bytes());
    name.extend_from_slice(day.to_string().as_bytes());
    name.extend_from_slice(&visitor_hash.to_be_bytes());
    v5(&NS_COOKIELESS, &name)
}

/// The UUID of a message whose `messageId` is not a UUID.
#[must_use]
pub fn message_uuid(property_id: u16, message_id: &str) -> Uuid {
    let mut name = Vec::with_capacity(2 + message_id.len());
    name.extend_from_slice(&property_id.to_be_bytes());
    name.extend_from_slice(message_id.as_bytes());
    v5(&NS_MESSAGE, &name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Uuid {
        Uuid::parse_str(s).unwrap()
    }

    #[test]
    fn namespaces_match_the_golden_vectors() {
        assert_eq!(ROOT, u("5f0b6d1e-8c3a-4f27-9b14-7e2a9c40d5b3"));
        assert_eq!(
            ns_users("acme.example"),
            u("ea43b8f3-f43a-5604-9265-5f05f539e476")
        );
        assert_eq!(
            ns_anon("acme.example"),
            u("792ad297-8e27-5e52-9327-e3c569231a7a")
        );
        assert_eq!(NS_COOKIELESS, u("2802703c-6167-5246-b965-9b29b1db8bc1"));
        assert_eq!(NS_MESSAGE, u("4d49f1a0-6878-5151-8b6e-9dc678234b90"));
    }

    #[test]
    fn the_constant_namespaces_equal_their_derivation() {
        assert_eq!(NS_COOKIELESS, v5(&ROOT, b"harness/cookieless"));
        assert_eq!(NS_MESSAGE, v5(&ROOT, b"harness/message"));
    }

    #[test]
    fn person_ids_match_the_golden_vectors() {
        assert_eq!(
            person_id_for_user("acme.example", "user-42"),
            u("1a62768d-4fa3-5fd5-962a-b72d18ac5c44")
        );
        assert_eq!(
            person_id_for_anonymous("acme.example", "0190a5c0-0000-7000-8000-000000000001"),
            u("d176fc40-b948-5c86-8ead-cf69a428a250")
        );
        let day = Date::constant(2026, 10, 27);
        assert_eq!(
            person_id_for_cookieless(7, day, 0x0123_4567_89ab_cdef),
            u("2f5e962d-3ff3-599f-b0f4-133bce1b05c3")
        );
        assert_eq!(
            message_uuid(7, "msg-1"),
            u("17e55027-c642-5d97-914e-89d4074dbb9e")
        );
    }

    #[test]
    fn namespaces_never_cross() {
        assert_ne!(
            person_id_for_user("acme.example", "x"),
            person_id_for_user("other.example", "x")
        );
        assert_ne!(
            person_id_for_user("acme.example", "x"),
            person_id_for_anonymous("acme.example", "x")
        );
    }

    #[test]
    fn the_cookieless_person_changes_with_property_day_and_hash() {
        let d1 = Date::constant(2026, 10, 27);
        let d2 = Date::constant(2026, 10, 28);
        let base = person_id_for_cookieless(7, d1, 1);
        assert_eq!(base, person_id_for_cookieless(7, d1, 1));
        assert_ne!(base, person_id_for_cookieless(8, d1, 1));
        assert_ne!(base, person_id_for_cookieless(7, d2, 1));
        assert_ne!(base, person_id_for_cookieless(7, d1, 2));
    }

    #[test]
    fn message_uuids_are_scoped_to_the_property() {
        assert_eq!(message_uuid(7, "a"), message_uuid(7, "a"));
        assert_ne!(message_uuid(7, "a"), message_uuid(8, "a"));
    }
}
