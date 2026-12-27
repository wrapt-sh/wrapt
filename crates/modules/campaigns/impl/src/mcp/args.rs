//! Bounded MCP inputs and their schemas. The service validates and authorizes; these shapes only
//! refuse what cannot be read.

use schemars::{Schema, json_schema};
use serde::Deserialize;
use wrapt_campaigns_api::{Basis, CampaignStatus, LeadModel};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    #[serde(default)]
    pub status: Vec<CampaignStatus>,
    #[serde(default)]
    pub mine: bool,
    pub q: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
    pub project: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Key {
    pub key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Leads {
    pub key: String,
    pub basis: Option<Basis>,
    pub model: Option<LeadModel>,
    #[serde(default)]
    pub include_retracted: bool,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spend {
    pub key: String,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Partners {
    pub key: String,
    pub stage: Option<wrapt_campaigns_api::PartnerStage>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub(super) fn partners() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^MC-[1-9][0-9]*$"},
        "stage":{"enum":["researching","contacted","replied","access_granted","review_published","followed_up","declined"]},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn list() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"type":"array","maxItems":8,"items":{"enum":["draft","planned","live","paused","stopped","completed","measuring","closed"]}},
        "mine":{"type":"boolean","default":false},
        "q":{"type":["string","null"],"minLength":1,"maxLength":200},
        "project":{"type":["string","null"],"description":"The project, a slug or id; `all` lists every project you can see. Optional when you have one project; required for several (project.required)."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"additionalProperties":false})
}

pub(super) fn get() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^MC-[1-9][0-9]*$"}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn leads() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^MC-[1-9][0-9]*$"},
        "basis":{"enum":["touch","self_reported","event_import","code","manual"]},
        "model":{"enum":["sourced","influenced","last_non_direct"]},
        "include_retracted":{"type":"boolean","default":false},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn spend() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","pattern":"^MC-[1-9][0-9]*$"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["key"],"additionalProperties":false})
}

// ------------------------------------------------------------------------------ write tools

const KEY: &str = "^MC-[1-9][0-9]*$";

/// The two members every write tool takes besides its own: the replay key and the reported
/// confidence, which a proposal carries to the reviewer.
fn options() -> serde_json::Value {
    serde_json::json!({
        "idempotency_key": {"type":"string","minLength":1,"maxLength":120},
        "reason": {"type":"string","minLength":1,"maxLength":2000},
        "confidence": {"type":"number","minimum":0,"maximum":1}
    })
}

/// Builds an object schema: `own` members plus the options, `required` plus the key.
fn write_schema(own: serde_json::Value, required: &[&str], extra_options: bool) -> Schema {
    let mut properties = match own {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    if let serde_json::Value::Object(opts) = options() {
        properties.extend(opts);
    }
    let mut required: Vec<&str> = required.to_vec();
    required.push("idempotency_key");
    let value = serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": extra_options,
    });
    Schema::try_from(value).unwrap_or_else(|_| json_schema!({"type":"object"}))
}

fn key_member() -> serde_json::Value {
    serde_json::json!({"type":"string","pattern":KEY})
}

/// The `plan` member of `campaigns.create`.
fn plan_member() -> serde_json::Value {
    let message = serde_json::json!({
        "type":"object",
        "properties":{"channel":{"type":"string"},"text":{"type":"string"}},
        "required":["channel","text"]
    });
    let mut plan = serde_json::json!({
        "type":"object",
        "description":"A whole draft as one proposal. Send it instead of the fields above.",
        "required":["name"],
        "additionalProperties":false
    });
    let mut props = serde_json::Map::new();
    for (k, v) in [
        (
            "name",
            serde_json::json!({"type":"string","minLength":1,"maxLength":200}),
        ),
        ("type", serde_json::json!({"type":"string"})),
        (
            "owner",
            serde_json::json!({"type":"string","format":"uuid"}),
        ),
        (
            "start",
            serde_json::json!({"type":["string","null"],"format":"date"}),
        ),
        (
            "end",
            serde_json::json!({"type":["string","null"],"format":"date"}),
        ),
        (
            "audience",
            serde_json::json!({"type":"string","maxLength":2000}),
        ),
        (
            "channels",
            serde_json::json!({"type":"array","maxItems":20,"items":{"type":"string","maxLength":50}}),
        ),
        ("description", serde_json::json!({"type":"object"})),
        (
            "project",
            serde_json::json!({"type":["string","null"],"description":"The project to create in, a slug or id."}),
        ),
        (
            "visibility",
            serde_json::json!({"enum":["org","restricted"]}),
        ),
        ("budget_planned", serde_json::json!({"type":"object"})),
        ("goal", serde_json::json!({"type":"object"})),
        (
            "tasks",
            serde_json::json!({"type":"array","maxItems":30,"items":{"type":"object"}}),
        ),
        (
            "links",
            serde_json::json!({"type":"array","maxItems":20,"items":{"type":"object"}}),
        ),
        (
            "messages",
            serde_json::json!({"type":"array","maxItems":30,"items":message}),
        ),
        (
            "measurement_plan",
            serde_json::json!({"type":"string","maxLength":4000}),
        ),
    ] {
        props.insert(k.to_owned(), v);
    }
    plan["properties"] = serde_json::Value::Object(props);
    plan
}

pub(super) fn create_campaign() -> Schema {
    write_schema(
        serde_json::json!({
            "name": {"type":"string","minLength":1,"maxLength":200},
            "type": {"type":"string"},
            "start": {"type":["string","null"],"format":"date"},
            "end": {"type":["string","null"],"format":"date"},
            "audience": {"type":"string","maxLength":2000},
            "channels": {"type":"array","maxItems":20,"items":{"type":"string","maxLength":50}},
            "slug": {"type":"string"},
            "description": {"type":"object"},
            "visibility": {"enum":["org","restricted"]},
            "template_id": {"type":"string","format":"uuid"},
            "links": {"type":"array","items":{"type":"object"}},
            "owner": {"type":"string","format":"uuid"},
            "budget_planned": {"type":"object"},
            "goal": {"type":"object"},
            "seed_tasks": {"type":"boolean"},
            "project": {"type":["string","null"],"description":"The project to create in, a slug or id. Optional when you have one project; required for several (project.required)."},
            "plan": plan_member()
        }),
        &[],
        false,
    )
}

pub(super) fn update_campaign() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "version": {"type":"integer","minimum":1},
            "name": {"type":"string","maxLength":200},
            "type": {"type":"string"},
            "owner": {"type":"string","format":"uuid"},
            "team": {"type":"array","items":{"type":"string","format":"uuid"}},
            "start": {"type":["string","null"],"format":"date"},
            "end": {"type":["string","null"],"format":"date"},
            "budget_planned": {"type":["object","null"]},
            "audience": {"type":"string","maxLength":2000},
            "channels": {"type":"array","maxItems":20,"items":{"type":"string","maxLength":50}},
            "description": {"type":["object","null"]},
            "links": {"type":"array","maxItems":50,"items":{"type":"object"}},
            "visibility": {"enum":["org","restricted"]},
            "slug": {"type":"string"},
            "not_trackable_reason": {"type":["string","null"],"maxLength":500},
            "goal": {"type":"object"}
        }),
        &["key", "version"],
        false,
    )
}

pub(super) fn launch_campaign() -> Schema {
    write_schema(
        serde_json::json!({"key": key_member(), "version": {"type":"integer","minimum":1}}),
        &["key", "version"],
        false,
    )
}

pub(super) fn stop_campaign() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "version": {"type":"integer","minimum":1},
            "stop_reason": {"enum":["goal_met_early","not_performing","budget","out_of_capacity","strategy_change","other"]},
            "note": {"type":["string","null"],"maxLength":2000},
            "open_tasks": {"enum":["keep","cancel"]}
        }),
        &["key", "version", "stop_reason", "open_tasks"],
        false,
    )
}

pub(super) fn add_tasks() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "tasks": {"type":"array","minItems":1,"items":{
                "type":"object",
                "properties":{
                    "title":{"type":"string","minLength":1,"maxLength":255},
                    "type":{"type":"string"},
                    "assignee_id":{"type":"string","format":"uuid"},
                    "due_date":{"type":"string","format":"date"},
                    "mode":{"enum":["create","suggest"]},
                    "description":{"type":"string","maxLength":4000}
                },
                "required":["title"],"additionalProperties":false
            }}
        }),
        &["key", "tasks"],
        false,
    )
}

pub(super) fn create_links() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "links": {"type":"array","minItems":1,"items":{
                "type":"object",
                "properties":{
                    "destination_url":{"type":"string"},
                    "utm_source":{"type":"string"},
                    "utm_medium":{"type":"string"},
                    "utm_term":{"type":["string","null"]},
                    "channel":{"type":["string","null"]},
                    "placement":{"type":["string","null"]},
                    "partner_ref":{"type":["string","null"]},
                    "code":{"type":["string","null"]}
                },
                "required":["destination_url","utm_source","utm_medium"],"additionalProperties":false
            }}
        }),
        &["key", "links"],
        false,
    )
}

pub(super) fn record_readout() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "window": {"enum":["launch_30","launch_90","stop_30","stop_90"]},
            "text": {"type":"string","minLength":1,"maxLength":20000}
        }),
        &["key", "window", "text"],
        false,
    )
}

pub(super) fn record_spend() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "date": {"type":"string","format":"date"},
            "amount": {"type":"object","properties":{
                "amount_minor":{"type":"integer","minimum":0},
                "currency":{"type":"string","pattern":"^[A-Z]{3}$"}},
                "required":["amount_minor","currency"],"additionalProperties":false},
            "channel": {"type":["string","null"],"maxLength":100},
            "note": {"type":["string","null"],"maxLength":2000},
            "invoice_url": {"type":["string","null"],"maxLength":2048}
        }),
        &["key", "date", "amount"],
        false,
    )
}

pub(super) fn link_lead() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "person_key": {"type":"string","pattern":"^P-[1-9][0-9]*$"},
            "company_key": {"type":["string","null"],"pattern":"^C-[1-9][0-9]*$"},
            "evidence_text": {"type":["string","null"],"maxLength":2000},
            "evidence_url": {"type":["string","null"],"maxLength":2048},
            "evidence_quote": {"type":["string","null"],"maxLength":2000}
        }),
        &["key", "person_key"],
        false,
    )
}

pub(super) fn unlink_lead() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "person_key": {"type":"string","pattern":"^P-[1-9][0-9]*$"},
            "retract_reason": {"type":"string","minLength":1,"maxLength":500}
        }),
        &["key", "person_key", "retract_reason"],
        false,
    )
}

const STAGES: [&str; 7] = [
    "researching",
    "contacted",
    "replied",
    "access_granted",
    "review_published",
    "followed_up",
    "declined",
];

fn uuid_member() -> serde_json::Value {
    serde_json::json!({"type":"string","format":"uuid"})
}

pub(super) fn upsert_partner() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "partner_id": uuid_member(),
            "version": {"type":"integer","minimum":1},
            "person_key": {"type":"string","pattern":"^P-[1-9][0-9]*$"},
            "new_person": {"type":"object","properties":{
                "full_name":{"type":"string","minLength":1,"maxLength":200},
                "email":{"type":["string","null"],"maxLength":320},
                "linkedin_url":{"type":["string","null"],"maxLength":2048}},
                "required":["full_name"],"additionalProperties":false},
            "company_key": {"type":["string","null"],"pattern":"^C-[1-9][0-9]*$"},
            "outlet": {"type":"string","minLength":1,"maxLength":200},
            "outlet_url": {"type":["string","null"],"maxLength":2048},
            "notes": {"type":"string","maxLength":5000},
            "stage": {"enum": STAGES},
            "stage_note": {"type":["string","null"],"maxLength":500}
        }),
        &["key"],
        false,
    )
}

pub(super) fn log_feedback() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "partner_id": uuid_member(),
            "quote": {"type":"string","minLength":1,"maxLength":2000},
            "source": {"type":["string","null"],"maxLength":500},
            "feedback_id": uuid_member(),
            "route": {"enum":["task","product"]},
            "title": {"type":["string","null"],"minLength":1,"maxLength":255}
        }),
        &["key", "partner_id"],
        false,
    )
}

pub(super) fn propose_access() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "partner_id": uuid_member(),
            "version": {"type":"integer","minimum":1},
            "access": {"type":"object","properties":{
                "kind":{"type":"string"},
                "length_days":{"type":["integer","null"],"minimum":1,"maximum":3650},
                "workspace":{"type":["string","null"],"maxLength":200},
                "note":{"type":["string","null"],"maxLength":2000},
                "granted_at":{"type":"string","format":"date"},
                "expires_at":{"type":["string","null"],"format":"date"}},
                "required":["kind","granted_at"],"additionalProperties":false}
        }),
        &["key", "partner_id", "version", "access"],
        false,
    )
}

pub(super) fn import_attendees() -> Schema {
    write_schema(
        serde_json::json!({
            "key": key_member(),
            "csv": {"type":"string","minLength":1,"maxLength":1048576},
            "source_label": {"type":"string","minLength":1,"maxLength":200},
            "url": {"type":["string","null"],"maxLength":2000},
            "dry_run": {"type":"boolean","default":false}
        }),
        &["key", "csv", "source_label"],
        false,
    )
}
