//! The activity describer for loop events (ADR-0006): one timeline entry per change, with
//! `[[L-n]]` mentions and never loop content.

use serde_json::json;
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};
use wrapt_loops_api::{
    LoopCreatedV1, LoopPausedV2, LoopUpdatedV1, LoopVersionPublishedV1, RunEventV2,
};

pub(crate) const LOOP_CREATED: &str = "loops.loop.created";
pub(crate) const LOOP_UPDATED: &str = "loops.loop.updated";
pub(crate) const LOOP_VERSION_PUBLISHED: &str = "loops.loop.version_published";
pub(crate) const LOOP_PAUSED: &str = "loops.loop.paused";
pub(crate) const LOOP_RESUMED: &str = "loops.loop.resumed";
pub(crate) const LOOP_ARCHIVED: &str = "loops.loop.archived";
pub(crate) const RUN_QUEUED: &str = "loops.run.queued";
pub(crate) const RUN_STARTED: &str = "loops.run.started";
pub(crate) const RUN_SKIPPED: &str = "loops.run.skipped";
pub(crate) const RUN_SUCCEEDED: &str = "loops.run.succeeded";
pub(crate) const RUN_NEEDS_REVIEW: &str = "loops.run.needs_review";
pub(crate) const RUN_FAILED: &str = "loops.run.failed";
pub(crate) const RUN_CANCELLED: &str = "loops.run.cancelled";

/// Writes the summaries of ADR-0006 for the loop events and for failed runs.
pub(crate) struct LoopDescriber;

impl ActivityDescriber for LoopDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let reference = &event.subject.reference;
        let payload = event.payload.clone();
        match event.event_type.as_str() {
            LOOP_CREATED => {
                let Ok(p) = serde_json::from_value::<LoopCreatedV1>(payload) else {
                    return Vec::new();
                };
                vec![ActivityDraft::new(
                    "created",
                    format!("Created [[{reference}]]"),
                    json!({ "number": p.number, "class": p.class, "template": p.template }),
                )]
            }
            LOOP_UPDATED => {
                let Ok(p) = serde_json::from_value::<LoopUpdatedV1>(payload) else {
                    return Vec::new();
                };
                p.changes
                    .iter()
                    .map(|(field, change)| {
                        let summary = match field.as_str() {
                            "name" => format!("Renamed [[{reference}]]"),
                            "owner" => format!("Changed the owner of [[{reference}]]"),
                            "task" => format!("Changed the linked task of [[{reference}]]"),
                            "draft_version" => format!("Saved a draft of [[{reference}]]"),
                            other => format!("Changed {other} of [[{reference}]]"),
                        };
                        ActivityDraft::new(
                            "field_changed",
                            summary,
                            json!({ "field": field, "from": change.from, "to": change.to }),
                        )
                    })
                    .collect()
            }
            LOOP_VERSION_PUBLISHED => {
                let Ok(p) = serde_json::from_value::<LoopVersionPublishedV1>(payload) else {
                    return Vec::new();
                };
                vec![
                    ActivityDraft::new(
                        "published",
                        format!("Published version {} of [[{reference}]]", p.version),
                        json!({
                            "version": p.version,
                            "class": p.class,
                            "template": p.template,
                            "previous_version": p.previous_version,
                            "activated": p.activated,
                        }),
                    )
                    .notable(),
                ]
            }
            LOOP_PAUSED => {
                let Ok(p) = serde_json::from_value::<LoopPausedV2>(payload) else {
                    return Vec::new();
                };
                vec![
                    ActivityDraft::new(
                        "paused",
                        format!("Paused [[{reference}]] ({})", p.cause),
                        json!({ "cause": p.cause, "reason": p.reason }),
                    )
                    .notable(),
                ]
            }
            LOOP_RESUMED => vec![ActivityDraft::new(
                "resumed",
                format!("Resumed [[{reference}]]"),
                payload,
            )],
            LOOP_ARCHIVED => vec![ActivityDraft::new(
                "archived",
                format!("Archived [[{reference}]]"),
                json!({}),
            )],
            RUN_FAILED => {
                let Ok(p) = serde_json::from_value::<RunEventV2>(payload) else {
                    return Vec::new();
                };
                if p.mode != wrapt_loops_api::RunMode::Normal {
                    return Vec::new();
                }
                let class = p
                    .error_class
                    .map_or_else(|| "an error".to_owned(), |c| c.to_string());
                vec![
                    ActivityDraft::new(
                        "run_failed",
                        format!("Run [[{reference}]] of [[{}]] failed ({class})", p.loop_key),
                        json!({
                            "run_number": p.run_number,
                            "status": p.status,
                            "error_class": p.error_class,
                        }),
                    )
                    .related(p.loop_id)
                    .notable(),
                ]
            }
            _ => Vec::new(),
        }
    }
}
