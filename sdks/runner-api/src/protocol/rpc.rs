//! JSON-RPC 2.0 envelopes and framing for `runner.v1`: one JSON object per line.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::MAX_FRAME_BYTES;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const UNSUPPORTED_PROTOCOL: i64 = -32001;
pub const NOT_INITIALIZED: i64 = -32002;
pub const ALREADY_INITIALIZED: i64 = -32003;

/// A request id: a number or a string.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

/// The JSON-RPC error object.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// One decoded line.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    Request {
        id: Id,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// `id` is `None` only for an error the sender could not attribute to a request.
    Response {
        id: Option<Id>,
        outcome: Result<Value, RpcError>,
    },
}

/// A line that is not a usable frame. `code` is `PARSE_ERROR` or `INVALID_REQUEST`; `id` is set
/// when the line carried one, so the receiver can answer it before closing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameError {
    pub code: i64,
    pub id: Option<Id>,
    pub message: &'static str,
}

impl FrameError {
    fn new(code: i64, id: Option<Id>, message: &'static str) -> Self {
        Self { code, id, message }
    }

    /// The error response to send for this failure.
    pub fn into_response(self) -> Frame {
        Frame::Response {
            id: self.id,
            outcome: Err(RpcError::new(self.code, self.message)),
        }
    }
}

/// Decodes one line (without its newline).
pub fn parse_frame(line: &[u8]) -> Result<Frame, FrameError> {
    if line.len() > MAX_FRAME_BYTES {
        return Err(FrameError::new(
            INVALID_REQUEST,
            None,
            "frame exceeds 4 MiB",
        ));
    }
    let text = std::str::from_utf8(line)
        .map_err(|_| FrameError::new(PARSE_ERROR, None, "frame is not UTF-8"))?;
    let value: Value = serde_json::from_str(text)
        .map_err(|_| FrameError::new(PARSE_ERROR, None, "frame is not JSON"))?;
    let Value::Object(mut object) = value else {
        return Err(FrameError::new(
            INVALID_REQUEST,
            None,
            "frame is not a JSON-RPC object (batches are not supported)",
        ));
    };
    let id = match object.get("id") {
        None | Some(Value::Null) => None,
        Some(value) => serde_json::from_value::<Id>(value.clone()).ok(),
    };
    if object.get("jsonrpc") != Some(&Value::String("2.0".into())) {
        return Err(FrameError::new(
            INVALID_REQUEST,
            id,
            "jsonrpc must be \"2.0\"",
        ));
    }
    if let Some(method) = object.remove("method") {
        let Value::String(method) = method else {
            return Err(FrameError::new(
                INVALID_REQUEST,
                id,
                "method must be a string",
            ));
        };
        let params = object.remove("params").unwrap_or(Value::Null);
        if object.contains_key("id") && id.is_none() {
            return Err(FrameError::new(INVALID_REQUEST, None, "invalid id"));
        }
        return Ok(match id {
            Some(id) => Frame::Request { id, method, params },
            None => Frame::Notification { method, params },
        });
    }
    if object.contains_key("id") && id.is_none() && object["id"] != Value::Null {
        return Err(FrameError::new(INVALID_REQUEST, None, "invalid id"));
    }
    match (object.remove("result"), object.remove("error")) {
        (Some(result), None) if id.is_some() => Ok(Frame::Response {
            id,
            outcome: Ok(result),
        }),
        (None, Some(error)) => {
            let error: RpcError = serde_json::from_value(error).map_err(|_| {
                FrameError::new(INVALID_REQUEST, id.clone(), "invalid error object")
            })?;
            Ok(Frame::Response {
                id,
                outcome: Err(error),
            })
        }
        _ => Err(FrameError::new(
            INVALID_REQUEST,
            id,
            "not a request, notification or response",
        )),
    }
}

impl Frame {
    /// Encodes the frame as one line without its newline. Refuses a frame over
    /// `MAX_FRAME_BYTES`.
    pub fn to_line(&self) -> Result<String, FrameError> {
        let mut object = Map::new();
        object.insert("jsonrpc".into(), json!("2.0"));
        match self {
            Self::Request { id, method, params } => {
                object.insert("id".into(), json!(id));
                object.insert("method".into(), json!(method));
                if !params.is_null() {
                    object.insert("params".into(), params.clone());
                }
            }
            Self::Notification { method, params } => {
                object.insert("method".into(), json!(method));
                if !params.is_null() {
                    object.insert("params".into(), params.clone());
                }
            }
            Self::Response { id, outcome } => {
                object.insert("id".into(), json!(id));
                match outcome {
                    Ok(result) => object.insert("result".into(), result.clone()),
                    Err(error) => object.insert("error".into(), json!(error)),
                };
            }
        }
        let line = Value::Object(object).to_string();
        if line.len() > MAX_FRAME_BYTES {
            return Err(FrameError::new(
                INVALID_REQUEST,
                None,
                "frame exceeds 4 MiB",
            ));
        }
        Ok(line)
    }
}
