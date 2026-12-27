//! Tool arguments use the same AST and DSL as the Tasks collection.

use schemars::{Schema, json_schema};
use serde::Deserialize;
use wrapt_core::query::{Filter, SortKey};
use wrapt_tasks_api::CompletedWindow;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    pub q: Option<String>,
    pub filter: Option<Filter>,
    pub text: Option<String>,
    pub view: Option<String>,
    pub sort: Option<Vec<SortKey>>,
    pub include_completed: Option<bool>,
    pub completed_window: Option<CompletedWindow>,
    pub include_suggested: Option<bool>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub project: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Get {
    pub key: String,
    pub description_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Branch {
    pub key: String,
}

pub(super) fn search() -> Schema {
    json_schema!({
        "type":"object",
        "properties": {
            "q":{"type":["string","null"],"description":"Tasks DSL: status:todo assignee:@me checkout; ANDed with the view and filter."},
            "filter":{"anyOf":[{"$ref":"#/$defs/filter"},{"type":"null"}]},
            "text":{"type":["string","null"],"description":"Text in the title or description; ANDed with the view's text and q."},
            "view":{"type":["string","null"],"description":"Built-in view id, or a readable saved Tasks view's exact name or UUID."},
            "sort":{"type":["array","null"],"maxItems":3,"items":{"type":"object","properties":{
                "field":{"type":"string"},"dir":{"enum":["asc","desc"]}
            },"required":["field","dir"],"additionalProperties":false}},
            "include_completed":{"type":["boolean","null"],"description":"True includes all completed work; false uses the default 14-day window."},
            "completed_window":{"enum":["1d","7d","14d","30d","all",null],"description":"Overrides the view's closed-task window; explicit status/date filters still apply."},
            "include_suggested":{"type":["boolean","null"],"description":"Overrides the view's suggestion default; explicit suggested filters still apply."},
            "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
            "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384,"description":"The preceding next_cursor, with the same query and view."},
            "project":{"type":["string","null"],"minLength":1,"description":"Workspace project, slug or id, or all. An agent bound to a project always works in that project."}
        },
        "additionalProperties":false,
        "$defs": {
            "filter":{"oneOf":[
                {"type":"object","properties":{"and":{"type":"array","items":{"$ref":"#/$defs/filter"}}},"required":["and"],"additionalProperties":false},
                {"type":"object","properties":{"or":{"type":"array","items":{"$ref":"#/$defs/filter"}}},"required":["or"],"additionalProperties":false},
                {"type":"object","properties":{
                    "field":{"type":"string"},
                    "op":{"enum":["eq","neq","lt","lte","gt","gte","between","in","not_in","contains","starts_with","contains_any","contains_all","contains_none","is_null","is_empty","has"]},
                    "value":{}
                },"required":["field","op"],"additionalProperties":false}
            ]}
        }
    })
}

pub(super) fn get() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","minLength":1,"description":"Task key, such as T-205, or its UUID."},
        "description_cursor":{"type":["string","null"],"minLength":1,"maxLength":200,
            "description":"Continue the same description revision exactly after the preceding window."}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn branch() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","minLength":1,"description":"A readable task's key or UUID."}
    },"required":["key"],"additionalProperties":false})
}
