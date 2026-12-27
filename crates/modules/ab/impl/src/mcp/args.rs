//! Tool input schemas and the output shapes (plan D19, ADR-0012). The registry validates a call
//! against its input schema before a handler runs; the handlers then read the already-valid
//! shape.

use schemars::{Schema, json_schema};
use serde_json::{Map, Value, json};

const STATUS: [&str; 6] = [
    "draft", "review", "running", "stopped", "decided", "archived",
];

pub(super) fn search_experiments() -> Schema {
    json_schema!({"type":"object","properties":{
        "text":{"type":["string","null"],"maxLength":200,"description":"Free text matched against titles and hypotheses."},
        "status":{"type":["array","null"],"items":{"enum":STATUS},"maxItems":6,"description":"Only these statuses."},
        "view":{"enum":["running","drafts","past","all",null],"description":"running; drafts (draft and review); past (stopped, decided, archived); default all."},
        "owner":{"type":["string","null"],"description":"A user id, or @me."},
        "surface":{"enum":["web","product",null]},
        "property":{"type":["string","null"],"maxLength":100,"description":"An analytics property slug."},
        "metric":{"type":["string","null"],"maxLength":100,"description":"A metric key or name the test uses."},
        "decision":{"enum":["ship","rollback","iterate",null]},
        "has_alert":{"type":["boolean","null"],"description":"Only tests with an open alert."},
        "needs_decision":{"type":["boolean","null"],"description":"Only stopped tests waiting for a decision."},
        "origin_task":{"type":["string","null"],"maxLength":40,"description":"The task key that proposed the test, such as T-120."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384,"description":"The preceding next_cursor, with the same query."}
    },"additionalProperties":false})
}

pub(super) fn get_experiment() -> Schema {
    json_schema!({"type":"object","properties":{
        "experiment":{"type":"string","minLength":1,"description":"An experiment key such as AB-14."}
    },"required":["experiment"],"additionalProperties":false})
}

pub(super) fn get_results() -> Schema {
    json_schema!({"type":"object","properties":{
        "experiment":{"type":"string","minLength":1,"description":"An experiment key such as AB-14."}
    },"required":["experiment"],"additionalProperties":false})
}

pub(super) fn plan_sample() -> Schema {
    json_schema!({"type":"object","properties":{
        "metric_type":{"enum":["conversion","mean",null],"description":"Required without a catalog metric."},
        "baseline":{"type":["number","null"],"description":"The control conversion rate (0 to 1), or the control mean."},
        "variance":{"type":["number","null"],"description":"Per-unit variance, for mean metrics."},
        "mde_rel":{"type":["number","null"],"description":"The smallest relative lift to detect, such as 0.13; give this or units_per_arm."},
        "units_per_arm":{"type":["integer","null"],"minimum":1,"description":"A units-per-arm budget; the plan answers with the detectable lift."},
        "alpha":{"type":["number","null"]},
        "power":{"type":["number","null"]},
        "weights":{"type":["array","null"],"items":{"type":"number"},"maxItems":4,"description":"Allocation weights, control first."},
        "arms":{"type":["integer","null"],"minimum":2,"maximum":4},
        "eligible_units_per_day":{"type":["number","null"],"description":"Eligible units arriving per day; gives the duration."},
        "cuped_correlation":{"type":["number","null"]},
        "metric":{"type":["object","null"],"description":"A catalog metric instead of baseline and variance: {key, version}."},
        "audience":{"type":["string","null"]}
    },"additionalProperties":false})
}

pub(super) fn get_flags() -> Schema {
    json_schema!({"type":"object","properties":{
        "flag":{"type":["string","null"],"description":"A flag key (FF-3) or slug; omit to list flags."},
        "environment":{"type":["string","null"],"description":"Only this environment's rules and kill state."},
        "state":{"enum":["active","archived",null],"description":"Listing only."},
        "text":{"type":["string","null"],"maxLength":200,"description":"Listing only: a substring of the slug or description."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20,"description":"Listing only."}
    },"additionalProperties":false})
}

fn props(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(properties) => properties,
        _ => Map::new(),
    }
}

fn common(mut properties: Map<String, Value>, required: Value) -> Schema {
    properties.insert(
        "idempotency_key".into(),
        json!({"type":"string","minLength":1,"maxLength":200,"description":"Reuse only for the identical request; a replay returns the first result."}),
    );
    properties.insert(
        "reason".into(),
        json!({"type":["string","null"],"maxLength":2000,"description":"Why. For propose_change it becomes the reviewer's rationale and the reason of an extension, re-plan, decision or kill."}),
    );
    properties.insert(
        "confidence".into(),
        json!({"type":["number","null"],"minimum":0,"maximum":1,"description":"Your confidence, 0 to 1; shown to the reviewer of a proposal."}),
    );
    let mut schema = json_schema!({"type":"object","additionalProperties":false});
    schema.insert("properties".into(), Value::Object(properties));
    schema.insert("required".into(), required);
    schema
}

const VERSION: &str = "The version you read; a stale one is a conflict. Agents must send it.";

pub(super) fn propose_experiment() -> Schema {
    common(
        props(json!({
            "experiment":{"type":["string","null"],"description":"Update this draft (AB-n, with expected_version); omit to create one."},
            "expected_version":{"type":["integer","null"],"minimum":1,"description":VERSION},
            "title":{"type":["string","null"],"minLength":1,"maxLength":200},
            "hypothesis":{"type":["string","null"],"description":"If ... then ... because ..."},
            "origin_task":{"type":["string","null"],"description":"The accepted task that proposes the test (T-n). Required to create."},
            "surface":{"enum":["web","product",null]},
            "unit_type":{"enum":["visitor","user","account",null]},
            "delivery":{"enum":["server_render","client_side","server_sdk",null]},
            "property":{"type":["string","null"],"description":"An analytics property slug."},
            "variants":{"type":["array","null"],"minItems":2,"maxItems":4,"items":{"type":"object","properties":{
                "key":{"enum":["A","B","C","D"]},"name":{"type":"string"},"description":{"type":"string"},"weight":{"type":"number"}
            },"required":["key","name","weight"],"additionalProperties":false}},
            "metrics":{"type":["array","null"],"items":{"type":"object","properties":{
                "key":{"type":["string","null"]},"version":{"type":["integer","null"]},"name":{"type":["string","null"]},
                "role":{"enum":["primary","secondary","guardrail"]},"direction":{"enum":["increase","decrease",null]},
                "ni_margin":{"type":["number","null"]},"capping":{"type":["object","null"]}
            },"required":["role"],"additionalProperties":false}},
            "audience_id":{"type":["string","null"]},
            "condition":{"type":["object","null"],"description":"An inline targeting condition."},
            "coverage":{"type":["number","null"]},
            "results_mode":{"enum":["automatic","manual",null]},
            "analysis_mode":{"enum":["fixed","sequential",null]},
            "planned_units_per_arm":{"type":["integer","null"],"minimum":1},
            "mde_rel":{"type":["number","null"]},
            "alpha":{"type":["number","null"]},
            "power":{"type":["number","null"]},
            "max_duration_days":{"type":["integer","null"]},
            "cuped":{"type":["boolean","null"]},
            "auto_stop_on_breach":{"type":["boolean","null"]},
            "sticky_bucketing":{"type":["boolean","null"]},
            "end_at":{"type":["string","null"],"format":"date-time","description":"Updates only: the planned end."},
            "environment":{"type":["string","null"]}
        })),
        json!(["idempotency_key"]),
    )
}

pub(super) fn submit_review() -> Schema {
    common(
        props(json!({
            "experiment":{"type":"string","minLength":1,"description":"The draft to send to review (AB-n)."},
            "expected_version":{"type":["integer","null"],"minimum":1,"description":VERSION}
        })),
        json!(["experiment", "idempotency_key"]),
    )
}

pub(super) fn propose_change() -> Schema {
    common(
        props(json!({
            "op":{"enum":["extend","replan","stop","decide","flag_rules","flag_state"],"description":"extend: move the planned end (end_at). replan: a new planned_units_per_arm. stop: stop a running test (stop_reason). decide: record the decision (outcome). flag_rules: replace a flag's hand-written rules in one environment (rules). flag_state: kill or restore a flag in one environment (action)."},
            "experiment":{"type":["string","null"],"description":"extend, replan, stop and decide: the experiment (AB-n)."},
            "flag":{"type":["string","null"],"description":"flag_rules and flag_state: the flag key (FF-n) or slug."},
            "expected_version":{"type":"integer","minimum":1,"description":"The experiment's or flag's version you read; a stale one is a conflict."},
            "end_at":{"type":["string","null"],"format":"date-time","description":"extend: the new planned end."},
            "planned_units_per_arm":{"type":["integer","null"],"minimum":1,"description":"replan: the new planned units per arm."},
            "stop_reason":{"enum":["reached_plan","end_date","guardrail","srm","invalid","business",null],"description":"stop."},
            "text":{"type":["string","null"],"maxLength":2000,"description":"stop: free text."},
            "outcome":{"enum":["ship","rollback","iterate",null],"description":"decide."},
            "variant_key":{"enum":["B","C","D",null],"description":"decide with ship: the variant to ship."},
            "early_decision_reason":{"type":["string","null"],"description":"decide: required while no decision-grade result exists."},
            "meeting_ref":{"type":["string","null"]},
            "note_ref":{"type":["string","null"]},
            "environment":{"type":["string","null"],"description":"flag_rules and flag_state: the environment, such as production."},
            "rules":{"type":["array","null"],"maxItems":50,"items":{"type":"object","properties":{
                "kind":{"enum":["force","rollout"]},"condition":{"type":["object","null"]},
                "value":{},"coverage":{"type":["number","null"],"minimum":0,"maximum":1}
            },"required":["kind","value"],"additionalProperties":false},"description":"flag_rules: the new hand-written rules in order; experiment rules are kept."},
            "action":{"enum":["kill","restore",null],"description":"flag_state."},
            "value":{"description":"flag_state kill: the safe value served to everyone; the flag's default when absent."}
        })),
        json!(["op", "expected_version", "idempotency_key"]),
    )
}

pub(super) fn read_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "truncated":{"type":"boolean"},"next_cursor":{"type":["string","null"]}
    }})
}

pub(super) fn write_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","proposed","recorded"]},
        "ref":{"type":"string"},"version":{"type":"integer"},
        "experiment_status":{"type":"string"},"ai_drafted":{"type":"boolean"},
        "proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"}
    },"required":["status"]})
}
