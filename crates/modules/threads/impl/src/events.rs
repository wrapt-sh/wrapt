//! Thread activity lines: created, finished and handed over (plan D18).

use serde::de::DeserializeOwned;
use wrapt_events::{ActivityDescriber, ActivityDraft, Event};
use wrapt_threads_api::{
    PrLinkedV1, ThreadCreatedV2, ThreadFailedV1, ThreadFinishedV1, ThreadHandedOverV1,
};

pub(crate) struct ThreadDescriber;

fn one<T: DeserializeOwned>(event: &Event, kind: &str, verb: &str) -> Vec<ActivityDraft> {
    if serde_json::from_value::<T>(event.payload.clone()).is_err() {
        return Vec::new();
    }
    vec![ActivityDraft::new(
        kind,
        format!("{verb} [[{}]]", event.subject.reference),
        event.payload.clone(),
    )]
}

impl ActivityDescriber for ThreadDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            "threads.thread.created" => one::<ThreadCreatedV2>(event, "created", "Started thread"),
            "threads.thread.failed" => one::<ThreadFailedV1>(event, "failed", "Thread failed"),
            "threads.thread.finished" => {
                one::<ThreadFinishedV1>(event, "finished", "Finished thread")
            }
            "threads.thread.handed_over" => {
                one::<ThreadHandedOverV1>(event, "handed_over", "Handed over thread")
            }
            "threads.pr.linked" => one::<PrLinkedV1>(event, "pr_linked", "PR linked on"),
            _ => Vec::new(),
        }
    }
}
