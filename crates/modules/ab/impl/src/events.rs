//! One permanent activity entry per activity event (plan D24).

use wrapt_events::{ActivityDescriber, ActivityDraft, Event};

pub(crate) struct AbDescriber;

fn draft(event: &Event, kind: &str, verb: &str) -> Vec<ActivityDraft> {
    vec![ActivityDraft::new(
        kind,
        format!("{verb} [[{}]]", event.subject.reference),
        event.payload.clone(),
    )]
}

impl ActivityDescriber for AbDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            "ab.experiment.created" => draft(event, "created", "Created"),
            "ab.experiment.updated" => draft(event, "updated", "Updated"),
            "ab.experiment.submitted" => draft(event, "submitted", "Submitted for review"),
            "ab.experiment.approved" => draft(event, "approved", "Approved"),
            "ab.experiment.rejected" => draft(event, "rejected", "Sent back"),
            "ab.experiment.started" => draft(event, "started", "Started"),
            "ab.experiment.extended" => draft(event, "extended", "Extended"),
            "ab.experiment.replanned" => draft(event, "replanned", "Re-planned"),
            "ab.experiment.phase_started" => {
                draft(event, "phase_started", "Started a new phase of")
            }
            "ab.experiment.stopped" => draft(event, "stopped", "Stopped"),
            "ab.experiment.decided" => draft(event, "decided", "Decided"),
            "ab.experiment.archived" => draft(event, "archived", "Archived"),
            "ab.alert.opened" => draft(event, "alert_opened", "Opened an alert on"),
            "ab.alert.resolved" => draft(event, "alert_resolved", "Resolved an alert on"),
            "ab.flag.created" => draft(event, "created", "Created"),
            "ab.flag.changed" => draft(event, "updated", "Changed"),
            "ab.flag.killed" => draft(event, "killed", "Killed"),
            "ab.flag.archived" => draft(event, "archived", "Archived"),
            _ => Vec::new(),
        }
    }
}
