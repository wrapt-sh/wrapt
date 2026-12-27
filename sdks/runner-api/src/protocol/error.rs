//! The typed error mapping between `SandboxError` and the JSON-RPC error object.

use serde_json::{Value, json};

use super::rpc::{INVALID_PARAMS, RpcError, UNSUPPORTED_PROTOCOL};
use crate::provider::SandboxError;

pub const CODE_INVALID_REQUEST: i64 = -32010;
pub const CODE_NOT_FOUND: i64 = -32011;
pub const CODE_CONFLICT: i64 = -32012;
pub const CODE_BUSY: i64 = -32013;
pub const CODE_CAPACITY_EXHAUSTED: i64 = -32014;
pub const CODE_IMAGE_MISSING: i64 = -32015;
pub const CODE_PLANE_UNAVAILABLE: i64 = -32016;
pub const CODE_NOT_THREADS_VM: i64 = -32017;
pub const CODE_BOOT: i64 = -32018;
pub const CODE_TIMEOUT: i64 = -32019;
pub const CODE_UNSUPPORTED: i64 = -32020;
pub const CODE_BACKEND: i64 = -32021;

const KNOWN_KINDS: [&str; 3] = ["machine", "workspace", "snapshot"];
const KNOWN_FEATURES: [&str; 3] = ["snapshots", "runtime files", "memory suspend"];

fn typed(code: i64, message: impl Into<String>, data: Option<Value>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data,
    }
}

/// Maps an error to its wire form. The message is the variant's inner text; errors never carry
/// file contents.
pub fn rpc_error_from(error: &SandboxError) -> RpcError {
    match error {
        SandboxError::InvalidRequest(text) => typed(CODE_INVALID_REQUEST, text, None),
        SandboxError::NotFound { kind, id } => {
            typed(CODE_NOT_FOUND, id, Some(json!({"kind": kind, "id": id})))
        }
        SandboxError::Conflict(text) => typed(CODE_CONFLICT, text, None),
        SandboxError::Busy(text) => typed(CODE_BUSY, text, None),
        SandboxError::CapacityExhausted { running, max } => typed(
            CODE_CAPACITY_EXHAUSTED,
            error.to_string(),
            Some(json!({"running": running, "max": max})),
        ),
        SandboxError::ImageMissing(text) => typed(CODE_IMAGE_MISSING, text, None),
        SandboxError::PlaneUnavailable(text) => typed(CODE_PLANE_UNAVAILABLE, text, None),
        SandboxError::NotThreadsVm(text) => typed(CODE_NOT_THREADS_VM, text, None),
        SandboxError::Boot { failed_units } => typed(
            CODE_BOOT,
            error.to_string(),
            Some(json!({"failed_units": failed_units})),
        ),
        SandboxError::Timeout(text) => typed(CODE_TIMEOUT, text, None),
        SandboxError::Unsupported(feature) => typed(
            CODE_UNSUPPORTED,
            *feature,
            Some(json!({"feature": feature})),
        ),
        SandboxError::Backend(text) => typed(CODE_BACKEND, text, None),
    }
}

fn data_str<'a>(error: &'a RpcError, key: &str) -> Option<&'a str> {
    error.data.as_ref()?.get(key)?.as_str()
}

fn data_u32(error: &RpcError, key: &str) -> Option<u32> {
    u32::try_from(error.data.as_ref()?.get(key)?.as_u64()?).ok()
}

/// Maps a received error back to a `SandboxError`. Static strings are interned from a known
/// list; everything else, an unknown code or malformed `data` is `Backend`.
pub fn sandbox_error_from(error: &RpcError) -> SandboxError {
    let text = error.message.clone();
    let malformed = || {
        SandboxError::Backend(format!(
            "runner error {} with malformed data: {}",
            error.code, error.message
        ))
    };
    match error.code {
        CODE_INVALID_REQUEST | INVALID_PARAMS => SandboxError::InvalidRequest(text),
        CODE_NOT_FOUND => {
            let (Some(kind), Some(id)) = (data_str(error, "kind"), data_str(error, "id")) else {
                return malformed();
            };
            let kind = KNOWN_KINDS
                .iter()
                .find(|known| **known == kind)
                .copied()
                .unwrap_or("resource");
            SandboxError::NotFound {
                kind,
                id: id.to_owned(),
            }
        }
        CODE_CONFLICT => SandboxError::Conflict(text),
        CODE_BUSY => SandboxError::Busy(text),
        CODE_CAPACITY_EXHAUSTED => {
            let (Some(running), Some(max)) = (data_u32(error, "running"), data_u32(error, "max"))
            else {
                return malformed();
            };
            SandboxError::CapacityExhausted { running, max }
        }
        CODE_IMAGE_MISSING => SandboxError::ImageMissing(text),
        CODE_PLANE_UNAVAILABLE => SandboxError::PlaneUnavailable(text),
        CODE_NOT_THREADS_VM => SandboxError::NotThreadsVm(text),
        CODE_BOOT => {
            let units = error
                .data
                .as_ref()
                .and_then(|data| data.get("failed_units"))
                .and_then(Value::as_array)
                .and_then(|items| {
                    items
                        .iter()
                        .map(|item| item.as_str().map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                });
            match units {
                Some(failed_units) => SandboxError::Boot { failed_units },
                None => malformed(),
            }
        }
        CODE_TIMEOUT => SandboxError::Timeout(text),
        CODE_UNSUPPORTED => {
            let Some(feature) = data_str(error, "feature") else {
                return malformed();
            };
            SandboxError::Unsupported(
                KNOWN_FEATURES
                    .iter()
                    .find(|known| **known == feature)
                    .copied()
                    .unwrap_or("runner operation"),
            )
        }
        CODE_BACKEND => SandboxError::Backend(text),
        code => SandboxError::Backend(format!("runner error {code}: {}", error.message)),
    }
}

/// The `-32001` answer to an `initialize` that offers no version the runner speaks.
pub fn unsupported_protocol_error(supported: &[u32]) -> RpcError {
    typed(
        UNSUPPORTED_PROTOCOL,
        "unsupported protocol version",
        Some(json!({"supported": supported})),
    )
}
