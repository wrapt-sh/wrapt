//! The wire format of `GET /api/v1/collab` (plan D8, ADR-0032 Decision 5). WK2b's
//! `WraptYProvider` implements the same bytes.
//!
//! Only binary WebSocket frames carry messages:
//!
//! ```text
//! kind: u8 | note: 16 bytes (the note's UUID in RFC 4122 byte order) | payload
//! ```
//!
//! * `kind` 0 = **sync**: one y-protocols sync message as `y-protocols/sync` writes it after the
//!   outer message type: `varUint(syncType: 0 Step1 | 1 Step2 | 2 Update)` followed by
//!   `varUint8Array(data)` (Step1: an encoded state vector; Step2 and Update: a Yjs v1 update);
//! * `kind` 1 = **awareness**: `awarenessProtocol.encodeAwarenessUpdate(...)` bytes (no outer type);
//! * `kind` 2 = **control**: a UTF-8 JSON object with a `t` field. A control frame that concerns
//!   no note uses the nil UUID.
//!
//! Client to server control: `{"t":"join"}` and `{"t":"leave"}` (the frame's note says which).
//! Server to client control: `joined {role, read_only, doc_version}`, `persisted {upto}`,
//! `read_only {reason}`, `warning {reason}`, `closed {reason}` and `error {code}`; see
//! [`joined`], [`persisted`], [`read_only`], [`warning`], [`closed`] and [`error`].
//!
//! Socket close codes: 4401 authentication ended, 1013 authentication or the document is
//! temporarily unavailable, 1012 leader change or drain, 1008 policy (throttled too long), 1003 a
//! text frame or a malformed frame, 1001 idle for 45 s (the server pings every 30 s).
//!
//! Document contents and awareness states are never logged.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_notes_api::SpaceRole;
use yrs::sync::AwarenessUpdate;
use yrs::sync::awareness::AwarenessUpdateEntry;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;

use super::session::{AwarenessEntry, ClosedReason, Inbound, ReadOnlyReason, SyncOut};

/// Re-exported so a client written against this wire format (tests, tools) uses the same `yrs`.
#[doc(hidden)]
pub use yrs;

/// Bytes before the payload: the kind and the note.
pub const HEADER_LEN: usize = 17;

/// What a frame carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// A y-protocols sync message.
    Sync = 0,
    /// An awareness update.
    Awareness = 1,
    /// A JSON control message.
    Control = 2,
}

/// A binary frame split into its parts.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// The kind.
    pub kind: FrameKind,
    /// The note (nil for control frames that concern none).
    pub note: Uuid,
    /// The payload.
    pub payload: &'a [u8],
}

/// Why bytes are not a valid message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    /// The frame is shorter than its header.
    #[error("the frame is shorter than its header")]
    Short,
    /// The kind byte is not 0, 1 or 2.
    #[error("unknown frame kind")]
    Kind,
    /// A variable-length integer or a length runs past the payload.
    #[error("malformed payload")]
    Malformed,
    /// The sync message type is not 0, 1 or 2.
    #[error("unknown sync message type")]
    SyncType,
    /// The control payload is not a JSON object with a `t` field.
    #[error("malformed control message")]
    Control,
}

/// Splits a binary frame.
///
/// # Errors
/// [`WireError::Short`] or [`WireError::Kind`].
pub fn parse_frame(bytes: &[u8]) -> Result<Frame<'_>, WireError> {
    if bytes.len() < HEADER_LEN {
        return Err(WireError::Short);
    }
    let kind = match bytes[0] {
        0 => FrameKind::Sync,
        1 => FrameKind::Awareness,
        2 => FrameKind::Control,
        _ => return Err(WireError::Kind),
    };
    let mut note = [0_u8; 16];
    note.copy_from_slice(&bytes[1..HEADER_LEN]);
    Ok(Frame {
        kind,
        note: Uuid::from_bytes(note),
        payload: &bytes[HEADER_LEN..],
    })
}

/// Builds a binary frame.
#[must_use]
pub fn encode_frame(kind: FrameKind, note: Uuid, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(kind as u8);
    out.extend_from_slice(note.as_bytes());
    out.extend_from_slice(payload);
    out
}

/// Writes a lib0 `varUint`.
pub fn write_var_uint(out: &mut Vec<u8>, mut n: u64) {
    while n > 0x7f {
        out.push(u8::try_from(n & 0x7f).unwrap_or(0x7f) | 0x80);
        n >>= 7;
    }
    out.push(u8::try_from(n).unwrap_or(0x7f));
}

/// Reads a lib0 `varUint` and advances `input`.
///
/// # Errors
/// [`WireError::Malformed`] when the input ends first or the number needs more than 64 bits.
pub fn read_var_uint(input: &mut &[u8]) -> Result<u64, WireError> {
    let mut value = 0_u64;
    for index in 0..10 {
        let Some((&byte, rest)) = input.split_first() else {
            return Err(WireError::Malformed);
        };
        *input = rest;
        let bits = u64::from(byte & 0x7f);
        if index == 9 && bits > 1 {
            return Err(WireError::Malformed);
        }
        value |= bits << (7 * index);
        if byte < 0x80 {
            return Ok(value);
        }
    }
    Err(WireError::Malformed)
}

/// The payload of a sync frame.
#[must_use]
pub fn encode_sync(message: &SyncOut) -> Vec<u8> {
    let (kind, data) = match message {
        SyncOut::Step1(data) => (0, data),
        SyncOut::Step2(data) => (1, data),
        SyncOut::Update(data) => (2, data),
    };
    let mut out = Vec::with_capacity(data.len() + 6);
    write_var_uint(&mut out, kind);
    write_var_uint(&mut out, data.len() as u64);
    out.extend_from_slice(data);
    out
}

/// Decodes the payload of a sync frame.
///
/// # Errors
/// [`WireError::Malformed`] or [`WireError::SyncType`]. Trailing bytes are malformed.
pub fn decode_sync(payload: &[u8]) -> Result<Inbound, WireError> {
    let mut input = payload;
    let kind = read_var_uint(&mut input)?;
    let len = read_var_uint(&mut input)?;
    if u64::try_from(input.len()).ok() != Some(len) {
        return Err(WireError::Malformed);
    }
    let data = input.to_vec();
    match kind {
        0 => Ok(Inbound::Step1(data)),
        1 => Ok(Inbound::Step2(data)),
        2 => Ok(Inbound::Update(data)),
        _ => Err(WireError::SyncType),
    }
}

/// The payload of an awareness frame.
#[must_use]
pub fn encode_awareness(entries: &[AwarenessEntry]) -> Vec<u8> {
    let update = AwarenessUpdate {
        clients: entries
            .iter()
            .map(|e| {
                (
                    yrs::ClientID::new(e.client),
                    AwarenessUpdateEntry {
                        clock: e.clock,
                        json: e.json.as_str().into(),
                    },
                )
            })
            .collect(),
    };
    update.encode_v1()
}

/// Decodes the payload of an awareness frame.
///
/// # Errors
/// [`WireError::Malformed`].
pub fn decode_awareness(payload: &[u8]) -> Result<Vec<AwarenessEntry>, WireError> {
    let update = AwarenessUpdate::decode_v1(payload).map_err(|_| WireError::Malformed)?;
    Ok(update
        .clients
        .into_iter()
        .map(|(client, entry)| AwarenessEntry {
            client: client.get(),
            clock: entry.clock,
            json: entry.json.to_string(),
        })
        .collect())
}

/// What a client asks for in a control frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientControl {
    /// `{"t":"join"}`.
    Join,
    /// `{"t":"leave"}`.
    Leave,
    /// A well-formed message of a type this server does not know (ignored).
    Unknown,
}

/// Parses a control payload.
///
/// # Errors
/// [`WireError::Control`] when it is not a JSON object with a string `t`.
pub fn parse_control(payload: &[u8]) -> Result<ClientControl, WireError> {
    let value: Value = serde_json::from_slice(payload).map_err(|_| WireError::Control)?;
    match value.get("t").and_then(Value::as_str) {
        Some("join") => Ok(ClientControl::Join),
        Some("leave") => Ok(ClientControl::Leave),
        Some(_) => Ok(ClientControl::Unknown),
        None => Err(WireError::Control),
    }
}

/// A control frame for `note`.
#[must_use]
pub fn control_frame(note: Uuid, message: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(message).unwrap_or_default();
    encode_frame(FrameKind::Control, note, &payload)
}

/// `{"t":"joined","role":…,"read_only":…,"doc_version":…}`.
#[must_use]
pub fn joined(role: SpaceRole, read_only: bool, doc_version: i64) -> Value {
    json!({"t": "joined", "role": role.as_str(), "read_only": read_only, "doc_version": doc_version})
}

/// `{"t":"persisted","upto":…}`.
#[must_use]
pub fn persisted(upto: u64) -> Value {
    json!({"t": "persisted", "upto": upto})
}

/// `{"t":"read_only","reason":…}`.
#[must_use]
pub fn read_only(reason: ReadOnlyReason) -> Value {
    json!({"t": "read_only", "reason": reason.as_str()})
}

/// `{"t":"warning","reason":"large"}`.
#[must_use]
pub fn warning() -> Value {
    json!({"t": "warning", "reason": "large"})
}

/// `{"t":"closed","reason":…}`.
#[must_use]
pub fn closed(reason: ClosedReason) -> Value {
    json!({"t": "closed", "reason": reason.as_str()})
}

/// `{"t":"error","code":…}` (informational).
#[must_use]
pub fn error(code: &str) -> Value {
    json!({"t": "error", "code": code})
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn var_uints_round_trip_and_reject_overlong_input() {
        for n in [
            0_u64,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ] {
            let mut out = Vec::new();
            write_var_uint(&mut out, n);
            let mut input = out.as_slice();
            assert_eq!(read_var_uint(&mut input).unwrap(), n);
            assert!(input.is_empty());
        }
        let mut overlong: &[u8] = &[0x80; 11];
        assert_eq!(read_var_uint(&mut overlong), Err(WireError::Malformed));
        let mut truncated: &[u8] = &[0x80];
        assert_eq!(read_var_uint(&mut truncated), Err(WireError::Malformed));
        // 2^64 does not fit.
        let mut too_big: &[u8] = &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02];
        assert_eq!(read_var_uint(&mut too_big), Err(WireError::Malformed));
    }

    #[test]
    fn frames_carry_the_note_in_rfc_4122_byte_order() {
        let note = Uuid::parse_str("0192f000-0000-7000-8000-000000000001").unwrap();
        let bytes = encode_frame(FrameKind::Sync, note, &[9, 9]);
        assert_eq!(bytes[0], 0);
        assert_eq!(
            &bytes[1..17],
            &[
                0x01, 0x92, 0xf0, 0x00, 0x00, 0x00, 0x70, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x01
            ]
        );
        let frame = parse_frame(&bytes).unwrap();
        assert_eq!(
            (frame.kind, frame.note, frame.payload),
            (FrameKind::Sync, note, &[9, 9][..])
        );
        assert_eq!(parse_frame(&bytes[..16]).unwrap_err(), WireError::Short);
        let mut bad = bytes.clone();
        bad[0] = 3;
        assert_eq!(parse_frame(&bad).unwrap_err(), WireError::Kind);
    }

    #[test]
    fn sync_payloads_match_y_protocols() {
        // y-protocols writes: varUint(type) varUint8Array(data).
        let payload = encode_sync(&SyncOut::Update(vec![1, 2, 3]));
        assert_eq!(payload, vec![2, 3, 1, 2, 3]);
        assert_eq!(
            decode_sync(&payload).unwrap(),
            Inbound::Update(vec![1, 2, 3])
        );
        assert_eq!(decode_sync(&[0, 0]).unwrap(), Inbound::Step1(vec![]));
        assert_eq!(decode_sync(&[1, 1, 7]).unwrap(), Inbound::Step2(vec![7]));
        assert_eq!(decode_sync(&[2, 2, 7]).unwrap_err(), WireError::Malformed);
        assert_eq!(
            decode_sync(&[2, 1, 7, 8]).unwrap_err(),
            WireError::Malformed
        );
        assert_eq!(decode_sync(&[3, 0]).unwrap_err(), WireError::SyncType);
    }

    #[test]
    fn awareness_round_trips() {
        let entries = vec![AwarenessEntry {
            client: 42,
            clock: 3,
            json: r#"{"user":{"id":"u"}}"#.to_owned(),
        }];
        let decoded = decode_awareness(&encode_awareness(&entries)).unwrap();
        assert_eq!(decoded, entries);
        assert!(decode_awareness(&[5]).is_err());
    }

    #[test]
    fn control_messages_parse() {
        assert_eq!(
            parse_control(br#"{"t":"join"}"#).unwrap(),
            ClientControl::Join
        );
        assert_eq!(
            parse_control(br#"{"t":"leave"}"#).unwrap(),
            ClientControl::Leave
        );
        assert_eq!(
            parse_control(br#"{"t":"zzz"}"#).unwrap(),
            ClientControl::Unknown
        );
        assert!(parse_control(b"[]").is_err());
        assert!(parse_control(b"{}").is_err());
        assert!(parse_control(b"\xff").is_err());
    }
}
