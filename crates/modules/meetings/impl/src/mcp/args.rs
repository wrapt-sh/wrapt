//! Bounded inputs and their JSON Schemas. Unknown members are refused by both.

use schemars::{Schema, json_schema};
use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::Date;
use wrapt_meetings_api::{
    ActionItemState, MeetingCategory, MeetingKind, MeetingPlatform, WhenFilter,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    pub project: Option<String>,
    pub query: String,
    pub participant: Option<String>,
    pub theme: Option<String>,
    pub topic: Option<String>,
    pub kind: Option<MeetingKind>,
    pub category: Option<MeetingCategory>,
    pub platform: Option<MeetingPlatform>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub company: Option<String>,
    pub series: Option<Uuid>,
    pub language: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    pub project: Option<String>,
    pub company: Option<String>,
    pub series: Option<Uuid>,
    pub language: Option<String>,
    pub kind: Option<MeetingKind>,
    pub category: Option<MeetingCategory>,
    pub platform: Option<MeetingPlatform>,
    pub participant: Option<String>,
    pub when: Option<WhenFilter>,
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
pub(super) struct GetTranscript {
    pub key: String,
    pub from_ms: Option<i64>,
    pub speaker: Option<String>,
    pub capture: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListDecisions {
    pub project: Option<String>,
    pub meeting: Option<String>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListActionItems {
    pub project: Option<String>,
    pub state: Option<ActionItemState>,
    pub owner: Option<String>,
    pub meeting: Option<String>,
    pub from: Option<Date>,
    pub to: Option<Date>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub(super) fn search() -> Schema {
    json_schema!({"type":"object","properties":{
        "project":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A project slug or id; omit for your only project, or all for every project you can see."},
        "query":{"type":"string","minLength":1,"maxLength":200,"pattern":"\\S","description":"Words to find, or a key such as M-41."},
        "participant":{"type":["string","null"],"minLength":1,"description":"me or a user id."},
        "theme":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A theme slug."},
        "topic":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A free topic slug."},
        "kind":{"enum":["internal","external",null]},
        "category":{"enum":["company_wide","one_on_one","team","candidate","unknown",null]},
        "platform":{"enum":["meet","zoom","other","unknown",null]},
        "company":{"type":["string","null"],"pattern":"^[Cc]-[0-9]+$","description":"A CRM company key such as C-12."},
        "series":{"type":["string","null"],"format":"uuid","description":"A series id."},
        "language":{"type":["string","null"],"minLength":2,"maxLength":16,"description":"A language code such as en."},
        "from":{"type":["string","null"],"format":"date","description":"First day, with to; at most 50 days."},
        "to":{"type":["string","null"],"format":"date","description":"Last day, with from."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384}
    },"required":["query"],"additionalProperties":false})
}

pub(super) fn list() -> Schema {
    json_schema!({"type":"object","properties":{
        "project":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A project slug or id; omit for your only project, or all for every project you can see."},
        "kind":{"enum":["internal","external",null]},
        "category":{"enum":["company_wide","one_on_one","team","candidate","unknown",null]},
        "platform":{"enum":["meet","zoom","other","unknown",null]},
        "company":{"type":["string","null"],"pattern":"^[Cc]-[0-9]+$","description":"A CRM company key such as C-12."},
        "series":{"type":["string","null"],"format":"uuid","description":"A series id."},
        "language":{"type":["string","null"],"minLength":2,"maxLength":16,"description":"A language code such as en."},
        "participant":{"type":["string","null"],"minLength":1,"description":"me, a user id or an address."},
        "when":{"enum":["past","upcoming",null],"default":"past"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":4096}
    },"additionalProperties":false})
}

pub(super) fn get() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","minLength":1,"description":"The meeting key, such as M-41."}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn get_transcript() -> Schema {
    json_schema!({"type":"object","properties":{
        "key":{"type":"string","minLength":1},
        "from_ms":{"type":["integer","null"],"minimum":0,"default":0,"description":"Where the window starts, in milliseconds from the start of the transcript."},
        "speaker":{"type":["string","null"],"minLength":1,"description":"A speaker's name or id as listed in speakers."},
        "capture":{"type":["string","null"],"format":"uuid","description":"An alternative note of the meeting (default: the primary one)."}
    },"required":["key"],"additionalProperties":false})
}

pub(super) fn list_decisions() -> Schema {
    json_schema!({"type":"object","properties":{
        "project":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A project slug or id; omit for your only project, or all for every project you can see."},
        "meeting":{"type":["string","null"],"minLength":1},
        "from":{"type":["string","null"],"format":"date"},
        "to":{"type":["string","null"],"format":"date"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":4096}
    },"additionalProperties":false})
}

pub(super) fn list_action_items() -> Schema {
    json_schema!({"type":"object","properties":{
        "project":{"type":["string","null"],"minLength":1,"maxLength":64,"description":"A project slug or id; omit for your only project, or all for every project you can see."},
        "state":{"enum":["suggested","accepted","dismissed","superseded","external",null]},
        "owner":{"type":["string","null"],"minLength":1,"description":"me or a user id."},
        "meeting":{"type":["string","null"],"minLength":1},
        "from":{"type":["string","null"],"format":"date"},
        "to":{"type":["string","null"],"format":"date"},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":4096}
    },"additionalProperties":false})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetRecording {
    pub target: String,
    pub action: crate::recording::Act,
    pub reason: Option<String>,
    pub confidence: Option<f64>,
    pub idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddDraft {
    pub meeting: String,
    pub title: String,
    pub body_md: String,
    pub reason: Option<String>,
    pub confidence: Option<f64>,
    pub idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Share {
    pub meeting: String,
    /// The destination project; named apart from `project`, which the gateway reserves for the
    /// project an agent is bound to.
    pub target_project: String,
    pub reason: Option<String>,
    pub confidence: Option<f64>,
    pub idempotency_key: String,
}

pub(super) fn share() -> Schema {
    json_schema!({"type":"object","properties":{
        "meeting":{"type":"string","minLength":1,"description":"The meeting key, such as M-41."},
        "target_project":{"type":"string","minLength":1,"maxLength":120,"description":"The project to share the meeting with: a slug or an id. You must reach it, Meetings must be on there, and the meeting must be a standard one."},
        "reason":{"type":["string","null"],"maxLength":2000,"description":"Why, for the person who reviews it."},
        "confidence":{"type":["number","null"],"minimum":0,"maximum":1},
        "idempotency_key":{"type":"string","minLength":1,"maxLength":120,"description":"Reuse only with the identical request."}
    },"required":["meeting","target_project","idempotency_key"],"additionalProperties":false})
}

pub(super) fn set_recording() -> Schema {
    json_schema!({"type":"object","properties":{
        "target":{"type":"string","minLength":1,"description":"A meeting key such as M-41, or a series id (a UUID)."},
        "action":{"enum":["import","private","skip"],"description":"import: import under the rules (there is no bot; a skip is taken back); private: import as a private meeting; skip: do not import (imported content is purged)."},
        "reason":{"type":["string","null"],"maxLength":2000,"description":"Why, for the person who reviews it."},
        "confidence":{"type":["number","null"],"minimum":0,"maximum":1},
        "idempotency_key":{"type":"string","minLength":1,"maxLength":120,"description":"Reuse only with the identical request."}
    },"required":["target","action","idempotency_key"],"additionalProperties":false})
}

pub(super) fn add_draft() -> Schema {
    json_schema!({"type":"object","properties":{
        "meeting":{"type":"string","minLength":1,"description":"The meeting key, such as M-41."},
        "title":{"type":"string","minLength":1,"maxLength":255},
        "body_md":{"type":"string","minLength":1,"maxLength":20000,"description":"The follow-up draft, in Markdown."},
        "reason":{"type":["string","null"],"maxLength":2000,"description":"Why, for the person who reviews it."},
        "confidence":{"type":["number","null"],"minimum":0,"maximum":1},
        "idempotency_key":{"type":"string","minLength":1,"maxLength":120,"description":"Reuse only with the identical request."}
    },"required":["meeting","title","body_md","idempotency_key"],"additionalProperties":false})
}
