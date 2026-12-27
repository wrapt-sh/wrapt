//! Write schemas deliberately omit visibility, deletion and lifecycle operations.
use schemars::{Schema, json_schema};
use serde_json::{Value, json};

fn common(mut properties: serde_json::Map<String, Value>, required: Value) -> Schema {
    properties.insert(
        "idempotency_key".into(),
        json!({"type":"string","minLength":1,"maxLength":200}),
    );
    properties.insert(
        "reason".into(),
        json!({"type":["string","null"],"maxLength":2000}),
    );
    properties.insert(
        "confidence".into(),
        json!({"type":["number","null"],"minimum":0,"maximum":1}),
    );
    let mut schema = json_schema!({"type":"object","additionalProperties":false});
    schema.insert("properties".into(), Value::Object(properties));
    schema.insert("required".into(), required);
    schema
}
fn props(value: Value) -> serde_json::Map<String, Value> {
    match value {
        Value::Object(properties) => properties,
        _ => serde_json::Map::new(),
    }
}
fn fields() -> Value {
    json!({
        "title":{"type":"string","minLength":1,"maxLength":255},"type":{"type":"string","minLength":1},
        "status":{"enum":["suggested","backlog","todo","in_progress","in_review","done","canceled"]},
        "cancel_reason":{"enum":["obsolete","duplicate","wont_do",null]},
        "priority":{"enum":["none","low","medium","high","urgent"]},
        "assignee_id":{"type":["string","null"],"format":"uuid"},
        "labels":{"type":"array","maxItems":50,"items":{"type":"string"}},
        "due_date":{"type":["string","null"],"format":"date"},"parent":{"type":["string","null"]},
        "custom":{"type":"object"}
    })
}
pub(super) fn create() -> Schema {
    let mut p = props(fields());
    p.insert("mode".into(), json!({"enum":["suggest","create"]}));
    p.insert(
        "project".into(),
        json!({"type":["string","null"],"minLength":1,"description":"Workspace project, slug or id. An agent bound to a project always works in that project."}),
    );
    p.insert(
        "description_md".into(),
        json!({"type":"string","maxLength":102400}),
    );
    p.insert(
        "assignee_hint".into(),
        json!({"type":["string","null"],"format":"uuid"}),
    );
    p.insert("ai_provenance".into(), json!({"type":["object","null"]}));
    p.insert("source".into(),json!({"type":"object","properties":{"ref":{"type":"string"},"anchor":{"type":["string","null"]},"meta":{"type":["object","null"]},"excerpt":{"type":["string","null"],"maxLength":500},"owner":{"type":["string","null"],"format":"uuid"}},"required":["ref"],"additionalProperties":false}));
    common(p, json!(["title", "idempotency_key"]))
}
pub(super) fn update() -> Schema {
    common(
        props(
            json!({"key":{"type":"string","minLength":1},"expected_version":{"type":"integer","minimum":1},"patch":{"type":"object","properties":fields(),"additionalProperties":false,"minProperties":1}}),
        ),
        json!(["key", "patch", "idempotency_key"]),
    )
}
pub(super) fn description() -> Schema {
    let ops = json!({"type":"array","minItems":1,"maxItems":100,"items":{"oneOf":[
        {"type":"object","properties":{"op":{"const":"str_replace"},"old":{"type":"string","minLength":1},"new":{"type":"string"}},"required":["op","old","new"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"insert"},"after":{"type":"string","minLength":1},"markdown":{"type":"string"}},"required":["op","after","markdown"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"append"},"markdown":{"type":"string"}},"required":["op","markdown"],"additionalProperties":false},
        {"type":"object","properties":{"op":{"const":"replace_all"},"markdown":{"type":"string"},"base_rev":{"type":"integer","minimum":0}},"required":["op","markdown","base_rev"],"additionalProperties":false}
    ]}});
    let mut schema = common(
        props(
            json!({"key":{"type":"string","minLength":1},"ops":ops,"replace_all":{"type":"object","properties":{"markdown":{"type":"string"},"base_rev":{"type":"integer","minimum":0}},"required":["markdown","base_rev"],"additionalProperties":false}}),
        ),
        json!(["key", "idempotency_key"]),
    );
    schema.insert(
        "oneOf".into(),
        json!([{"required":["ops"]},{"required":["replace_all"]}]),
    );
    schema
}
pub(super) fn link() -> Schema {
    common(
        props(
            json!({"key":{"type":"string","minLength":1},"expected_version":{"type":"integer","minimum":1},"op":{"enum":["add","remove"]},"kind":{"enum":["blocks","duplicate_of","relates_to","discussed_in","about","works_on","pull_request"]},"target":{"type":"string","minLength":1},"closing":{"type":"boolean"}}),
        ),
        json!(["key", "op", "kind", "target", "idempotency_key"]),
    )
}
pub(super) fn output() -> Schema {
    json_schema!({"type":"object","properties":{"status":{"enum":["applied","proposed","recorded"]},"ref":{"type":"string"},"version":{"type":"integer"},"description_rev":{"type":"integer"},"proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"}},"required":["status"]})
}
