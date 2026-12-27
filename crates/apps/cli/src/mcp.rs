//! The MCP request of ADR-0012 / plan D15: one pure function builds exactly the envelope that
//! rmcp 3.7.0 validates for protocol 2026-07-28, and one decoder reads every answer.

use serde_json::{Map, Value, json};

use crate::exit::CliError;

/// Metadata shared by the named write commands.
#[derive(Debug, clap::Args)]
pub struct WriteOptions {
    /// A key to reuse only when retrying this exact request (otherwise a fresh UUIDv7).
    #[arg(long, value_name = "K")]
    pub idempotency_key: Option<String>,
    /// Why the change is needed.
    #[arg(long, value_name = "R")]
    pub reason: Option<String>,
}

impl WriteOptions {
    pub(crate) fn apply(&self, args: &mut Map<String, Value>) {
        optional(args, "idempotency_key", self.idempotency_key.as_deref());
        args.entry("idempotency_key")
            .or_insert_with(|| Value::from(uuid::Uuid::now_v7().to_string()));
        optional(args, "reason", self.reason.as_deref());
    }
}

pub(crate) const WRITE: crate::output::Shape = crate::output::Shape::Fields(&[
    ("status", "status"),
    ("ref", "ref"),
    ("version", "version"),
    ("proposal", "proposal"),
    ("review URL", "review_url"),
]);

pub(crate) fn optional(args: &mut Map<String, Value>, key: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        args.insert(key.to_owned(), value.into());
    }
}

pub(crate) fn source(
    path: &str,
    input: &mut (dyn std::io::Read + Send),
) -> Result<String, CliError> {
    if path == "-" {
        let mut text = String::new();
        input
            .read_to_string(&mut text)
            .map_err(|e| CliError::usage(format!("cannot read stdin: {e}")))?;
        Ok(text)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| CliError::usage(format!("cannot read `{path}`: {e}")))
    }
}

pub(crate) fn json_source(
    path: &str,
    input: &mut (dyn std::io::Read + Send),
) -> Result<Value, CliError> {
    serde_json::from_str(&source(path, input)?)
        .map_err(|e| CliError::usage(format!("`{path}` is not valid JSON: {e}")))
}

pub(crate) fn argument_object(
    path: Option<&str>,
    input: &mut (dyn std::io::Read + Send),
) -> Result<Map<String, Value>, CliError> {
    match path {
        Some(path) => match json_source(path, input)? {
            Value::Object(map) => Ok(map),
            _ => Err(CliError::usage("the tool arguments must be a JSON object")),
        },
        None => Ok(Map::new()),
    }
}

/// The protocol version the CLI speaks.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// A stateless JSON-RPC `POST /mcp`: headers and body.
#[derive(Debug, Clone, PartialEq)]
pub struct McpRequest {
    /// Header names and values.
    pub headers: Vec<(&'static str, String)>,
    /// The JSON-RPC body.
    pub body: Value,
}

/// The wire form of a tool name: `wrapt.whoami` is `wrapt_whoami`. Names in wire form pass
/// unchanged.
#[must_use]
pub fn wire_name(name: &str) -> String {
    name.replace('.', "_")
}

/// The envelope for `method` with `params`. `Mcp-Name` is set for `tools/call` from
/// `params.name`, in wire form (and `params.name` is rewritten to match).
#[must_use]
pub fn request(id: u64, method: &str, params: Value) -> McpRequest {
    let mut params = match params {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let mut headers = vec![
        ("Content-Type", "application/json".to_owned()),
        ("Accept", "application/json, text/event-stream".to_owned()),
        ("MCP-Protocol-Version", PROTOCOL_VERSION.to_owned()),
        ("Mcp-Method", method.to_owned()),
    ];
    if method == "tools/call"
        && let Some(name) = params.get("name").and_then(Value::as_str)
    {
        let wire = wire_name(name);
        headers.push(("Mcp-Name", wire.clone()));
        params.insert("name".to_owned(), Value::from(wire));
    }
    params.insert(
        "_meta".to_owned(),
        json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities": {}
        }),
    );
    McpRequest {
        headers,
        body: json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}),
    }
}

/// Decodes an HTTP answer to an MCP request: the `result` object of a successful call.
///
/// A non-2xx answer with a problem body is mapped by the code table, exactly like `wrapt api`;
/// a tool result with `isError` is mapped by its `code`; a JSON-RPC error or anything else
/// exits 1.
///
/// # Errors
/// [`CliError`] as above.
pub fn decode(status: u16, body: &[u8]) -> Result<Value, CliError> {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    if !(200..300).contains(&status) {
        return Err(crate::http::problem_error(status, parsed));
    }
    let Some(document) = parsed else {
        return Err(CliError::failure(format!(
            "the server answered {status} with a body that is not JSON"
        )));
    };
    if let Some(error) = document.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the MCP call failed");
        return Err(CliError::failure(format!("JSON-RPC error: {message}")));
    }
    let Some(result) = document.get("result") else {
        return Err(CliError::failure(
            "the answer has neither a result nor an error",
        ));
    };
    if result.get("isError") == Some(&Value::Bool(true)) {
        let content = result
            .get("structuredContent")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| {
                json!({
                    "code": "tool_error",
                    "message": "the tool failed",
                    "retryable": false,
                    "hint": null
                })
            });
        return Err(
            CliError::from_document(content.clone()).unwrap_or(CliError {
                exit: 1,
                body: content,
            }),
        );
    }
    Ok(result.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tools_call_envelope_is_exact() {
        let r = request(
            7,
            "tools/call",
            json!({"name": "wrapt.whoami", "arguments": {}}),
        );
        assert_eq!(
            r.headers,
            vec![
                ("Content-Type", "application/json".to_owned()),
                ("Accept", "application/json, text/event-stream".to_owned()),
                ("MCP-Protocol-Version", "2026-07-28".to_owned()),
                ("Mcp-Method", "tools/call".to_owned()),
                ("Mcp-Name", "wrapt_whoami".to_owned()),
            ]
        );
        assert_eq!(
            r.body,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "wrapt_whoami",
                    "arguments": {},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            })
        );
    }

    #[test]
    fn tools_list_has_no_name_header_and_a_wire_name_stays() {
        let r = request(1, "tools/list", json!({}));
        assert!(r.headers.iter().all(|(k, _)| *k != "Mcp-Name"));
        assert_eq!(
            r.body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        let r = request(
            1,
            "tools/call",
            json!({"name": "links_list", "arguments": {}}),
        );
        assert!(r.headers.contains(&("Mcp-Name", "links_list".to_owned())));
    }

    #[test]
    fn the_decoder_maps_every_shape() {
        let ok = br#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"a":1}}}"#;
        assert_eq!(decode(200, ok).unwrap()["structuredContent"]["a"], 1);
        let tool = br#"{"jsonrpc":"2.0","id":1,"result":{"isError":true,"structuredContent":{"code":"forbidden","message":"no","retryable":false,"hint":null}}}"#;
        assert_eq!(decode(200, tool).unwrap_err().exit, 5);
        let rpc = br#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"bad"}}"#;
        assert_eq!(decode(200, rpc).unwrap_err().exit, 1);
        let problem = br#"{"type":"/problems/unauthenticated","title":"x","status":401,"code":"unauthenticated"}"#;
        assert_eq!(decode(401, problem).unwrap_err().exit, 3);
        assert_eq!(decode(502, b"<html>").unwrap_err().exit, 1);
        assert_eq!(decode(200, b"nope").unwrap_err().exit, 1);
    }
}
