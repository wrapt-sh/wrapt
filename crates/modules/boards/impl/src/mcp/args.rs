//! Bounded MCP inputs and their schemas. The service validates batches and authorizes; these
//! shapes only refuse what cannot be read.

use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_boards_api::{
    AGENT_TYPES, BoardFilter, BoardSort, ITEM_TYPES, MAX_BATCH_ITEMS, ReadFormat, Region,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    pub q: Option<String>,
    pub filter: Option<BoardFilter>,
    pub sort: Option<BoardSort>,
    pub project: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Get {
    pub key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadItemsArgs {
    pub key: String,
    #[serde(default)]
    pub ids: Vec<String>,
    pub frame: Option<String>,
    pub region: Option<Region>,
    #[serde(default, rename = "type")]
    pub types: Vec<String>,
    #[serde(default, rename = "tag")]
    pub tags: Vec<String>,
    pub q: Option<String>,
    #[serde(default)]
    pub format: ReadFormat,
    #[serde(default)]
    pub include: Vec<String>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Find {
    pub query: String,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub(super) fn list() -> Schema {
    json_schema!({"type":"object","properties":{
        "q":{"type":["string","null"],"minLength":1,"maxLength":200},
        "filter":{"enum":["all","mine","starred","templates","archived"],"default":"all"},
        "sort":{"enum":["opened","edited","created","title"],"default":"opened"},
        "project":{"type":["string","null"],"minLength":1,"description":"The project slug or id, or `all`. Absent: your only project."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":200,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"additionalProperties":false})
}

pub(super) fn get() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn read_items() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
        "ids":{"type":"array","maxItems":200,"items":{"type":"string","minLength":1}},
        "frame":{"type":["string","null"],"minLength":1},
        "region":{"type":["object","null"],"properties":{"x":{"type":"number"},"y":{"type":"number"},"w":{"type":"number","exclusiveMinimum":0},"h":{"type":"number","exclusiveMinimum":0}},"required":["x","y","w","h"],"additionalProperties":false},
        "type":{"type":"array","items":{"enum":ITEM_TYPES}},
        "tag":{"type":"array","maxItems":10,"items":{"type":"string","minLength":1,"maxLength":24}},
        "q":{"type":["string","null"],"minLength":1,"maxLength":200},
        "format":{"enum":["json","markdown"],"default":"json"},
        "include":{"type":"array","uniqueItems":true,"items":{"enum":["connectors","comments"]}},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn find() -> Schema {
    json_schema!({"type":"object","properties":{
        "query":{"type":"string","minLength":1,"maxLength":200,"pattern":"\\S"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["query"],"additionalProperties":false})
}

fn common(properties: Value, required: Value) -> Schema {
    let Value::Object(mut p) = properties else {
        unreachable!("properties are an object literal");
    };
    p.insert(
        "idempotency_key".into(),
        json!({"type":"string","minLength":1,"maxLength":200}),
    );
    p.insert(
        "reason".into(),
        json!({"type":["string","null"],"maxLength":2000}),
    );
    p.insert(
        "confidence".into(),
        json!({"type":["number","null"],"minimum":0,"maximum":1}),
    );
    let mut schema = json_schema!({"type":"object","additionalProperties":false});
    schema.insert("properties".into(), Value::Object(p));
    schema.insert("required".into(), required);
    schema
}

fn items_schema() -> Value {
    json!({"type":"array","minItems":1,"maxItems":MAX_BATCH_ITEMS,"items":{"type":"object","properties":{
        "id":{"type":"string","pattern":"^tmp:[A-Za-z0-9_-]+$"},
        "t":{"enum":AGENT_TYPES},
        "x":{"type":"number"},"y":{"type":"number"},
        "w":{"type":"number","exclusiveMinimum":0},"h":{"type":"number","exclusiveMinimum":0},
        "r":{"type":"number"},
        "p":{"type":"string","minLength":1},
        "s":{"type":"object","description":"Style. fill, stroke, color take palette names, theme tokens, none or #hex. shape: s.shape is rect, roundrect, ellipse, diamond, triangle, parallelogram, hexagon, star, cylinder, arrow, callout, process, decision, terminator, document or pill. stroke: s.color and s.width 1-24."},
        "d":{"type":"object","description":"Type data. ref_card {ref}; card {title, body}; table {cells: rows of strings, 1-20 rows by 1-20 columns, all rows the same length, a cell at most 500 characters, 8,000 in all; widths: optional positive numbers}; stroke {pts: flat [x0,y0,x1,y1,...], at most 1,000 points, in a bw x bh box; bw, bh}, drawn scaled to w and h; embed {url: http or https, at most 2,000 characters; title, description, site optional}, a link card whose preview a person loads; file {file: the id of an existing files-service file, name, size, mime}. d and s of one item together stay within 16,000 characters."},
        "tags":{"type":"array","maxItems":10,"items":{"type":"string","minLength":1,"maxLength":24}},
        "text":{"type":"string"},
        "c":{"type":"object","properties":{"a":{"type":"object"},"b":{"type":"object"}},"required":["a","b"]}
    },"required":["t"],"additionalProperties":false}})
}

fn layout_schema() -> Value {
    json!({"type":["object","null"],"properties":{
        "near":{"type":"string","minLength":1},
        "grid":{"type":"object","properties":{"cols":{"type":"integer","minimum":1,"maximum":20},"gap":{"type":"number","minimum":0,"maximum":1000}},"required":["cols"],"additionalProperties":false}
    },"additionalProperties":false})
}

pub(super) fn create_board() -> Schema {
    common(
        json!({
            "title":{"type":["string","null"],"minLength":1,"maxLength":255},
            "description":{"type":["string","null"],"maxLength":10000},
            "template":{"type":["string","null"],"minLength":1},
            "project":{"type":["string","null"],"minLength":1,"description":"The project slug or id to create the board in. Absent: your only project."},
            "items":{"type":["object","null"],"properties":{"items":items_schema(),"layout":layout_schema()},"required":["items"],"additionalProperties":false}
        }),
        json!(["idempotency_key"]),
    )
}

pub(super) fn add_items() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "items":items_schema(),
            "layout":layout_schema()
        }),
        json!(["key", "items", "idempotency_key"]),
    )
}

pub(super) fn update_items() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "patches":{"type":"array","minItems":1,"maxItems":MAX_BATCH_ITEMS,"items":{"type":"object","properties":{
                "id":{"type":"string","minLength":1},
                "expect":{"type":"string","pattern":"^[0-9a-f]{12}$"},
                "x":{"type":"number"},"y":{"type":"number"},
                "w":{"type":"number","exclusiveMinimum":0},"h":{"type":"number","exclusiveMinimum":0},
                "r":{"type":"number"},
                "p":{"type":["string","null"]},
                "text":{"type":"string"},
                "s":{"type":"object"},"d":{"type":"object"},
                "tags":{"type":"array","items":{"type":"string"}},
                "z":{"enum":["front","back"]}
            },"required":["id","expect"],"additionalProperties":false}}
        }),
        json!(["key", "patches", "idempotency_key"]),
    )
}

fn item_ref_schema() -> Value {
    json!({"type":"object","properties":{
        "id":{"type":"string","minLength":1},
        "expect":{"type":"string","pattern":"^[0-9a-f]{12}$"}
    },"required":["id","expect"],"additionalProperties":false})
}

fn gap_schema() -> Value {
    json!({"type":"number","minimum":0,"maximum":1000,"default":16})
}

pub(super) fn arrange_items() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "items":{"type":"array","minItems":1,"maxItems":MAX_BATCH_ITEMS,"items":item_ref_schema()},
            "layout":{"type":"object","minProperties":1,"maxProperties":1,"properties":{
                "grid":{"type":"object","properties":{"cols":{"type":"integer","minimum":1,"maximum":20},"gap":gap_schema()},"required":["cols"],"additionalProperties":false},
                "column":{"type":"object","properties":{"gap":gap_schema()},"additionalProperties":false},
                "row":{"type":"object","properties":{"gap":gap_schema()},"additionalProperties":false}
            },"additionalProperties":false}
        }),
        json!(["key", "items", "layout", "idempotency_key"]),
    )
}

pub(super) fn place_item() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "item":item_ref_schema(),
            "near":{"type":"string","minLength":1},
            "side":{"enum":["right","left","above","below"]},
            "gap":gap_schema()
        }),
        json!(["key", "item", "near", "side", "idempotency_key"]),
    )
}

pub(super) fn fit_frame() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "frame":item_ref_schema(),
            "children":{"type":"array","minItems":1,"maxItems":MAX_BATCH_ITEMS - 1,"items":item_ref_schema()},
            "padding":{"type":"number","minimum":0,"maximum":1000,"default":24}
        }),
        json!(["key", "frame", "children", "idempotency_key"]),
    )
}

pub(super) fn revert_edit() -> Schema {
    common(
        json!({
            "key":{"type":"string","pattern":"^B-[1-9][0-9]*$"},
            "revert_token":{"type":"string","minLength":1}
        }),
        json!(["key", "revert_token", "idempotency_key"]),
    )
}

pub(super) fn write_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","proposed","recorded"]},
        "ref":{"type":["string","null"]},
        "title":{"type":["string","null"]},
        "added":{"type":"array","items":{"type":"object"}},
        "changed":{"type":"array","items":{"type":"object"}},
        "skipped":{"type":"array","items":{"type":"string"}},
        "restored":{"type":"array","items":{"type":"string"}},
        "removed":{"type":"array","items":{"type":"string"}},
        "conflicts":{"type":"array","items":{"type":"object"}},
        "already_reverted":{"type":"boolean"},
        "revert_token":{"type":"string"},
        "doc_seq":{"type":["integer","null"]},
        "proposal":{"type":"string"},
        "review_url":{"type":"string"}
    },"required":["status"]})
}

#[cfg(test)]
mod tests {
    use wrapt_boards_api::ITEM_TYPES;

    use super::*;

    #[test]
    fn the_read_filters_come_from_the_item_types() {
        let schema = serde_json::to_value(read_items()).unwrap();
        let types: Vec<&str> = schema["properties"]["type"]["items"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(types, ITEM_TYPES);
        assert!(!types.contains(&"pen"));
        assert!(schema["properties"]["tag"].is_object());
    }

    #[test]
    fn agents_may_create_the_v1_kinds() {
        let schema = serde_json::to_value(add_items()).unwrap();
        let t = schema["properties"]["items"]["items"]["properties"]["t"]["enum"]
            .as_array()
            .unwrap();
        for kind in ["stroke", "table", "embed", "file", "shape"] {
            assert!(t.iter().any(|v| v == kind), "{kind}");
        }
        assert!(schema["properties"]["items"]["items"]["properties"]["tags"].is_object());
    }
}
