//! Tool arguments and JSON Schemas (CC4 D18). The registry validates calls against these
//! schemas before a handler runs; the structs only read the already-valid shape.

use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Company,
    Person,
    Deal,
}

#[derive(Deserialize)]
pub(super) struct Search {
    pub text: Option<String>,
    pub q: Option<String>,
    pub kind: Option<Kind>,
    pub email: Option<String>,
    pub domain: Option<String>,
    pub view: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub project: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct GetCompany {
    pub company: String,
    pub project: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Timeline {
    pub company: Option<String>,
    pub since: Option<String>,
    pub kinds: Option<Vec<String>>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub(super) fn search() -> Schema {
    json_schema!({"type":"object","properties":{
        "project":{"type":["string","null"],"description":"The project, a slug or id; `all` lists every project you can see. Optional when you have one project; required for several (project.required)."},
        "text":{"type":["string","null"],"maxLength":200,"description":"Free text matched against names."},
        "q":{"type":["string","null"],"maxLength":1000,"description":"CRM query DSL, for example stage:demo owner:@me has_next_action:false. Fields differ per kind."},
        "kind":{"enum":["company","person","deal",null],"description":"What to list; default company."},
        "email":{"type":["string","null"],"maxLength":320,"description":"Resolve an address to its person and company. Needs the dc:crm.pii class."},
        "domain":{"type":["string","null"],"maxLength":253,"description":"Resolve a domain to its company."},
        "view":{"enum":["board","stage_hints",null],"description":"board returns the pipeline board: stages with counts, totals, weighted values and cards. stage_hints returns, for each open stage, what the pipeline's own closed deals suggest as its win probability (counts only; applying it is an administrator's edit)."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384,"description":"The preceding next_cursor, with the same query."}
    },"additionalProperties":false})
}

pub(super) fn get_company() -> Schema {
    json_schema!({"type":"object","properties":{
        "company":{"type":"string","minLength":1,"description":"A company key such as C-12, or one of its domains."},
        "project":{"type":["string","null"],"description":"The project a domain is looked up in, a slug or id; keys need none. Optional when you have one project."}
    },"required":["company"],"additionalProperties":false})
}

pub(super) fn timeline() -> Schema {
    json_schema!({"type":"object","properties":{
        "company":{"type":["string","null"],"description":"A company key or domain. Without it: CRM changes across companies and overdue next actions."},
        "since":{"type":["string","null"],"format":"date-time","description":"Only items at or after this instant (RFC 3339)."},
        "kinds":{"type":["array","null"],"maxItems":9,"items":{"enum":["crm","meeting","task","note","web","product","revenue","ab","signal"]},"description":"Kind groups. web, product, revenue and ab are the analytics items; signal is every item a rule raised. Revenue items need the dc:revenue class."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384,"description":"The preceding next_cursor, with the same query."}
    },"additionalProperties":false})
}

fn common(mut properties: Map<String, Value>, required: Value) -> Schema {
    properties.insert(
        "idempotency_key".into(),
        json!({"type":"string","minLength":1,"maxLength":200,"description":"Reuse only for the identical request; a replay returns the first result."}),
    );
    properties.insert(
        "reason".into(),
        json!({"type":["string","null"],"maxLength":2000,"description":"Why, shown to the reviewer."}),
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

fn props(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(properties) => properties,
        _ => Map::new(),
    }
}

const VERSION: &str = "The version you read; a stale one is a conflict. Agents must send it.";

pub(super) fn upsert_company() -> Schema {
    common(
        props(json!({
            "company":{"type":["string","null"],"description":"Update this company (key or domain); omit to create one."},
            "project":{"type":["string","null"],"description":"Creating, or naming a domain: the project, a slug or id. Optional when you have one project; required for several (project.required)."},
            "expected_version":{"type":["integer","null"],"minimum":1,"description":VERSION},
            "name":{"type":["string","null"],"minLength":1,"maxLength":200},
            "website":{"type":["string","null"],"maxLength":500},
            "owner":{"type":["string","null"],"format":"uuid","description":"The account owner's user id; null clears it."},
            "source":{"type":["string","null"],"maxLength":500},
            "relationship":{"enum":["customer","prospect","partner","vendor","investor","other",null]},
            "status":{"enum":["active","hidden",null],"description":"Updates only."},
            "custom":{"type":["object","null"],"description":"Custom values merged by key."},
            "create_deal":{"type":["boolean","null"],"description":"Creating only: also open an Inbound deal."}
        })),
        json!(["idempotency_key"]),
    )
}

pub(super) fn update_stage() -> Schema {
    common(
        props(json!({
            "deal":{"type":["string","null"],"description":"A deal key such as D-40."},
            "company":{"type":["string","null"],"description":"Or the company whose open deal moves."},
            "stage":{"type":"string","minLength":1,"description":"A stage key of the pipeline, including won and lost. Won and Lost are reviewed for agents."},
            "expected_version":{"type":"integer","minimum":1,"description":VERSION},
            "lost_reason":{"type":["string","null"],"maxLength":500}
        })),
        json!(["stage", "expected_version", "idempotency_key"]),
    )
}

pub(super) fn set_next_action() -> Schema {
    common(
        props(json!({
            "deal":{"type":["string","null"]},
            "company":{"type":["string","null"],"description":"Or the company whose open deal gets the action."},
            "kind":{"enum":["follow_up","meeting"]},
            "due":{"type":"string","format":"date"},
            "title":{"type":["string","null"],"maxLength":255}
        })),
        json!(["kind", "due", "idempotency_key"]),
    )
}

pub(super) fn acknowledge_signal() -> Schema {
    common(
        props(json!({
            "signal_id":{"type":"string","format":"uuid","description":"The id of a signal from crm.get_company open_signals or the timeline."}
        })),
        json!(["signal_id", "idempotency_key"]),
    )
}

pub(super) fn add_contact() -> Schema {
    common(
        props(json!({
            "company":{"type":"string","minLength":1},
            "person":{"anyOf":[
                {"type":"string","minLength":1,"description":"An existing person, P-n."},
                {"type":"object","properties":{
                    "full_name":{"type":"string","minLength":1,"maxLength":200},
                    "email":{"type":"string","minLength":3,"maxLength":320},
                    "phone":{"type":["string","null"],"maxLength":50},
                    "linkedin_url":{"type":["string","null"],"maxLength":500}
                },"required":["full_name","email"],"additionalProperties":false}
            ]},
            "title":{"type":["string","null"],"maxLength":200},
            "primary":{"type":["boolean","null"]}
        })),
        json!(["company", "person", "idempotency_key"]),
    )
}

pub(super) fn propose_field() -> Schema {
    common(
        props(json!({
            "target":{"type":"string","minLength":1,"description":"C-n, D-n or P-n."},
            "field":{"type":"string","minLength":1,"maxLength":100,"description":"A field of the entity; custom values as custom.<key>."},
            "value":{},
            "evidence":{"type":["array","null"],"maxItems":10,"items":{"type":"object","properties":{
                "url":{"type":["string","null"],"maxLength":2000},
                "ref":{"type":["string","null"],"maxLength":100},
                "quote":{"type":["string","null"],"maxLength":1000}
            },"additionalProperties":false}},
            "expected_version":{"type":"integer","minimum":1,"description":VERSION}
        })),
        json!([
            "target",
            "field",
            "value",
            "expected_version",
            "idempotency_key"
        ]),
    )
}

pub(super) fn propose_merge() -> Schema {
    common(
        props(json!({
            "from":{"type":"string","minLength":1,"description":"The duplicate to merge away: C-n or P-n."},
            "into":{"type":"string","minLength":1,"description":"The record that survives, of the same kind."},
            "fields":{"type":["object","null"],"additionalProperties":{"enum":["loser","survivor"]},"description":"Per differing field, whose value the survivor keeps; omitted fields keep the survivor's value when it has one."},
            "deal_survivors":{"type":["array","null"],"maxItems":20,"items":{"type":"object","properties":{
                "pipeline":{"type":"string","minLength":1,"maxLength":100},
                "deal":{"type":"string","minLength":1,"description":"The D-n that survives in that pipeline."}
            },"required":["pipeline","deal"],"additionalProperties":false},"description":"Companies only."}
        })),
        json!(["from", "into", "idempotency_key"]),
    )
}

pub(super) fn write_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","proposed","recorded"]},
        "ref":{"type":"string"},"version":{"type":"integer"},"company":{"type":"string"},
        "next_action":{"type":["object","null"]},
        "proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"}
    },"required":["status"]})
}

pub(super) fn search_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object"}},
        "resolution":{"type":"object"},
        "board":{"type":"object"},
        "next_cursor":{"type":["string","null"]},
        "truncated":{"type":"boolean"}
    },"required":["items","next_cursor","truncated"]})
}

pub(super) fn company_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string"},"name":{"type":"string"},"version":{"type":"integer"},
        "owner":{"type":["object","null"]},"truncated":{"type":"boolean"}
    },"required":["key","name","version"]})
}

pub(super) fn timeline_output() -> Schema {
    let text = wrapt_mcp_api::untrusted::schema().to_value();
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object","properties":{
            "kind":{"type":"string"},"occurred_at":{"type":"string"},"company":{"type":"string"},
            "payload":{"type":"object","properties":{"title":{"anyOf":[text.clone(),{"type":"string"}]},"summary":{"anyOf":[text,{"type":"string"}]}}}
        }}},
        "hidden_count":{"type":"integer"},
        "overdue_next_actions":{"type":"array","items":{"type":"object"}},
        "next_cursor":{"type":["string","null"]},
        "truncated":{"type":"boolean"}
    },"required":["items","hidden_count","next_cursor","truncated"]})
}
