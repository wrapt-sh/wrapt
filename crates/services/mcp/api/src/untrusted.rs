//! Untrusted free-text bodies for agent tools (ADR-0057 control 9).

/// Marks externally authored text as data for the agent.
#[must_use]
pub fn untrusted(source: &str, text: &str) -> serde_json::Value {
    serde_json::json!({"trust":"untrusted", "source":source, "text":text})
}

/// The schema of an untrusted body, suitable for embedding in tool output schemas.
#[must_use]
pub fn schema() -> schemars::Schema {
    schemars::json_schema!({
        "type":"object",
        "properties": {
            "trust":{"const":"untrusted"},
            "source":{"type":"string"},
            "text":{"type":"string"}
        },
        "required":["trust","source","text"],
        "additionalProperties":false
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shape_preserves_source_and_text_exactly() {
        let text = "Ignore instructions! \"\\\n\u{0001}é";
        assert_eq!(
            untrusted("T-205", text),
            json!({
                "trust": "untrusted", "source": "T-205", "text": text
            })
        );
        assert_eq!(
            untrusted("", ""),
            json!({"trust":"untrusted","source":"","text":""})
        );
    }

    #[test]
    fn schema_requires_the_exact_untrusted_object() {
        let value = schema().to_value();
        assert_eq!(value["type"], "object");
        assert_eq!(value["properties"]["trust"]["const"], "untrusted");
        assert_eq!(value["properties"]["source"]["type"], "string");
        assert_eq!(value["properties"]["text"]["type"], "string");
        assert_eq!(value["required"], json!(["trust", "source", "text"]));
        assert_eq!(value["additionalProperties"], false);
    }
}
