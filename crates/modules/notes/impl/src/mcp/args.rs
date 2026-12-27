//! Small bounded MCP inputs; the service owns authorization and content cursor validation.

use schemars::{Schema, json_schema};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    pub query: String,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub project: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Get {
    pub key: String,
    pub section: Option<String>,
    #[serde(default)]
    pub include_block_ids: bool,
    pub min_version: Option<i64>,
    pub cursor: Option<String>,
    #[serde(default)]
    pub include: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    pub space_id: Option<uuid::Uuid>,
    pub parent: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub project: Option<String>,
}

pub(super) fn search() -> Schema {
    json_schema!({"type":"object","properties":{
        "query":{"type":"string","minLength":1,"maxLength":200,"pattern":"\\S"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384},
        "project":{"type":["string","null"],"minLength":1,"description":"Workspace project, slug or id, or all. An agent bound to a project always works in that project."}
    },"required":["query"],"additionalProperties":false})
}

pub(super) fn get() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","minLength":1},
        "section":{"type":["string","null"],"minLength":1},
        "include_block_ids":{"type":"boolean","default":false},
        "min_version":{"type":["integer","null"],"minimum":0},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384},
        "include":{"type":"array","uniqueItems":true,"items":{"enum":["comments","backlinks"]}}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn list() -> Schema {
    json_schema!({"type":"object","properties":{
        "space_id":{"type":["string","null"],"format":"uuid"},
        "parent":{"type":["string","null"],"minLength":1},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384},
        "project":{"type":["string","null"],"minLength":1,"description":"With neither space_id nor parent: the project whose spaces to list, slug or id, or all. An agent bound to a project always works in that project."}
    },"not":{"required":["space_id","parent"],"properties":{"space_id":{"type":"string"},"parent":{"type":"string"}}},"additionalProperties":false})
}
