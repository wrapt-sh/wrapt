//! The Weekly work digest (AG7 §5.4, D10, D15): what it reads, what it lists and counts, what it
//! writes through the run writer and how it ends.

use jiff::SignedDuration;
use serde_json::{Value, json};
use wrapt_core::Clock;
use wrapt_core::time::Timestamp;
use wrapt_loops_api::LoopDefinition;
use wrapt_notes_api::{NoteChange, NotesError};
use wrapt_tasks_api::TaskChange;

use super::support::runs::{col, outputs, published, run_and_drain, run_test, status};
use super::support::{Fx, member, real_digest_def, user};

const SPACE: &str = "019a0000-0000-7000-8000-0000000000a1";

fn ago(f: &Fx, hours: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_sub(SignedDuration::from_hours(hours))
            .unwrap(),
    )
}

#[allow(clippy::too_many_arguments)]
fn task(
    f: &Fx,
    key: &str,
    status: &str,
    category: &str,
    visibility: &str,
    class: Option<&str>,
    created_hours_ago: i64,
    updated_hours_ago: i64,
    done: bool,
) -> TaskChange {
    serde_json::from_value(json!({
        "key": key,
        "title": format!("Secret title of {key}"),
        "status": status,
        "status_category": category,
        "visibility": visibility,
        "data_class": class,
        "assignee_id": null,
        "created_at": ago(f, created_hours_ago),
        "updated_at": ago(f, updated_hours_ago),
        "completed_at": done.then(|| ago(f, updated_hours_ago)),
    }))
    .unwrap()
}

fn note(
    f: &Fx,
    key: &str,
    visibility: &str,
    class: Option<&str>,
    created_hours_ago: i64,
    updated_hours_ago: i64,
) -> NoteChange {
    serde_json::from_value(json!({
        "key": key,
        "title": format!("Secret title of {key}"),
        "space_id": SPACE,
        "visibility": visibility,
        "data_class": class,
        "created_at": ago(f, created_hours_ago),
        "updated_at": ago(f, updated_hours_ago),
    }))
    .unwrap()
}

async fn digest(f: &Fx) -> String {
    published(f, real_digest_def(SPACE)).await
}

/// A week of work: three listed tasks, two listed notes, three restricted rows the owner can see
/// and one task the owner cannot see at all.
fn script_week(f: &Fx) {
    let all = |t| f.tasks.script_change(t, None);
    all(task(
        f,
        "T-1",
        "done",
        "completed",
        "org",
        None,
        400,
        30,
        true,
    ));
    all(task(
        f,
        "T-2",
        "in_progress",
        "started",
        "org",
        None,
        400,
        20,
        false,
    ));
    all(task(
        f,
        "T-3",
        "todo",
        "unstarted",
        "org",
        None,
        10,
        10,
        false,
    ));
    all(task(
        f,
        "T-4",
        "todo",
        "unstarted",
        "restricted",
        None,
        10,
        10,
        false,
    ));
    all(task(
        f,
        "T-5",
        "in_progress",
        "started",
        "org",
        Some("revenue"),
        400,
        10,
        false,
    ));
    f.tasks.script_change(
        task(
            f,
            "T-6",
            "done",
            "completed",
            "restricted",
            None,
            100,
            5,
            true,
        ),
        Some(user(2)),
    );
    f.notes
        .script_change(note(f, "N-1", "org", None, 5, 5), None);
    f.notes
        .script_change(note(f, "N-2", "org", None, 900, 8), None);
    f.notes
        .script_change(note(f, "N-3", "restricted", None, 5, 5), None);
}

#[tokio::test]
async fn the_digest_is_available_because_its_body_is_registered() {
    let f = Fx::new().await;
    let all = f.service.templates(&f.cx(member(1))).await.unwrap();
    let digest = all.iter().find(|t| t.id == "weekly_digest").unwrap();
    assert!(digest.available, "{:?}", digest.missing);
    assert!(f.deps.bodies.ids().contains("weekly_digest"));
    // The scripted fixture has its own id and is not a listed template.
    assert!(f.deps.bodies.ids().contains("test_fixture"));
    assert!(all.iter().all(|t| t.id != "test_fixture"));
}

#[tokio::test]
async fn nothing_changed_ends_the_run_skipped_and_writes_nothing() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "skipped");
    assert_eq!(f.notes.call_count(), 0);
    assert!(outputs(&f, &key, n).await.is_empty());
    // A change older than the period does not count either.
    f.tasks.script_change(
        task(&f, "T-9", "done", "completed", "org", None, 900, 900, true),
        None,
    );
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "skipped");
    // One inside the period does.
    f.notes
        .script_change(note(&f, "N-9", "org", None, 1, 1), None);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.notes.created(), 1);
}

#[tokio::test]
async fn a_run_creates_one_note_with_sections_and_chips_as_the_agent() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    script_week(&f);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.notes.created(), 1);
    assert_eq!(f.notes.call_count(), 1);
    let (input, who) = f.notes.calls.lock().unwrap()[0].clone();
    // The run's agent (actor `L-n/run-m`), into the chosen space.
    assert_eq!(who, format!("{key}/run-{n}"));
    assert_eq!(input.space_id.to_string(), SPACE);
    assert_eq!(input.parent, None);
    assert_eq!(
        input.title.as_deref(),
        Some("Weekly work digest, 2026-10-13 \u{2013} 2026-10-20")
    );
    let idem = input.idempotency_key.clone().unwrap();
    assert_eq!(idem.len(), 64);
    let md = input.markdown.unwrap();
    for heading in [
        "## Tasks done (1)",
        "## Tasks in progress (1)",
        "## New tasks (1)",
        "## New notes (1)",
        "## Updated notes (1)",
    ] {
        assert!(md.contains(heading), "{heading} in\n{md}");
    }
    for chip in ["[[T-1]]", "[[T-2]]", "[[T-3]]", "[[N-1]]", "[[N-2]]"] {
        assert!(md.contains(chip), "{chip} in\n{md}");
    }
    // No titles are copied: the chips render them.
    assert!(!md.contains("Secret title"), "{md}");
    // Restricted and classed rows the owner can see are counted, not listed; rows the owner
    // cannot see are neither listed nor counted.
    for hidden in ["T-4", "T-5", "T-6", "N-3"] {
        assert!(!md.contains(hidden), "{hidden} in\n{md}");
    }
    assert!(md.contains("3 restricted items not listed"), "{md}");
    // Recorded: the note output with its key, then the report.
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].kind, "entity_create");
    assert_eq!(rows[0].state, "applied");
    assert_eq!(rows[0].target_ref.as_deref(), Some("N-300"));
    assert_eq!(rows[0].tool.as_deref(), Some("notes.create_note"));
    assert_eq!(rows[1].kind, "run_report");
    assert_eq!(col(&f, &key, n, "summary").await, "3 tasks, 2 notes");
    assert_eq!(col(&f, &key, n, "result").await["note"], "N-300");
}

#[tokio::test]
async fn the_parent_input_places_the_note_under_a_page() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        inputs: json!({"space": SPACE, "parent": "N-12", "period_days": 1})
            .as_object()
            .unwrap()
            .clone(),
        ..real_digest_def(SPACE)
    };
    let key = published(&f, def).await;
    f.notes
        .script_change(note(&f, "N-1", "org", None, 2, 2), None);
    f.notes
        .script_change(note(&f, "N-2", "org", None, 40, 30), None);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    let (input, _) = f.notes.calls.lock().unwrap()[0].clone();
    assert_eq!(input.parent.as_deref(), Some("N-12"));
    // A one-day period lists only the last day's note.
    let md = input.markdown.unwrap();
    assert!(md.contains("[[N-1]]") && !md.contains("[[N-2]]"), "{md}");
}

#[tokio::test]
async fn a_section_lists_fifty_and_counts_the_rest_and_the_state_stays_small() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    for i in 0..120 {
        f.tasks.script_change(
            task(
                &f,
                &format!("T-{}", 1000 + i),
                "in_progress",
                "started",
                "org",
                None,
                400,
                3,
                false,
            ),
            None,
        );
    }
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    let (input, _) = f.notes.calls.lock().unwrap()[0].clone();
    let md = input.markdown.unwrap();
    assert!(md.contains("## Tasks in progress (120)"), "{md}");
    assert_eq!(md.matches("- [[T-").count(), 50);
    assert!(md.contains("- and 70 more"), "{md}");
    assert_eq!(col(&f, &key, n, "summary").await, "120 tasks, 0 notes");
}

#[tokio::test]
async fn a_retried_write_step_does_not_create_a_second_note() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    script_week(&f);
    // Notes commits the page and the answer is lost: the step fails transiently, is retried and
    // asks again with the same key, which Notes answers with the original page.
    f.notes.lose_next_answer();
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "succeeded");
    assert_eq!(f.notes.call_count(), 2, "asked twice");
    assert_eq!(f.notes.created(), 1, "one page");
    let calls = f.notes.calls.lock().unwrap().clone();
    assert_eq!(calls[0].0.idempotency_key, calls[1].0.idempotency_key);
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.iter().filter(|r| r.kind == "entity_create").count(), 1);
    assert_eq!(rows[0].target_ref.as_deref(), Some("N-300"));
    // Charged once.
    assert_eq!(col(&f, &key, n, "writes").await, 1);
}

#[tokio::test]
async fn a_test_run_creates_no_note_and_records_a_test_output_with_the_preview() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    script_week(&f);
    let run = run_test(&f, &key).await;
    f.drain().await;
    assert_eq!(f.notes.call_count(), 0);
    assert_eq!(status(&f, &key, run.number).await, "test");
    let rows = outputs(&f, &key, run.number).await;
    let created = rows.iter().find(|r| r.kind == "entity_create").unwrap();
    assert_eq!(created.state, "test");
    assert_eq!(created.target_ref, None);
    let preview = created.preview.clone().unwrap();
    assert_eq!(preview["op"], "create_note");
    assert!(
        preview["title"]
            .as_str()
            .unwrap()
            .starts_with("Weekly work digest, "),
        "{preview}"
    );
    assert!(preview["markdown"].as_str().unwrap().contains("[[T-1]]"));
}

#[tokio::test]
async fn a_destination_that_refuses_agents_fails_the_run_with_a_failed_output() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    script_week(&f);
    // A `review` or `read_only` space (or parent): Notes answers `not_for_agents`.
    f.notes.fail_next(NotesError::NotForAgents);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "executor_error");
    assert_eq!(f.notes.created(), 0);
    assert_eq!(f.notes.call_count(), 1, "a refusal is not retried");
    let rows = outputs(&f, &key, n).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, "failed");
    assert_eq!(
        rows[0].reason.as_deref(),
        Some("notes refused the write: the destination does not accept agent writes")
    );
    let message: Value = col(&f, &key, n, "error_message").await;
    assert!(
        message.as_str().unwrap().contains("destination"),
        "{message}"
    );
}

/// Revokes the calling agent's grant when Tasks is read for the `at`th time.
fn revoke_during_tasks_read(f: &Fx, at: usize) {
    let identity = f.deps.identity.clone();
    let clock = f.clock.clone();
    *f.tasks.on_changed_since.lock().unwrap() = Some(std::sync::Arc::new(move |n, grant| {
        let (identity, clock) = (identity.clone(), clock.clone());
        Box::pin(async move {
            if n == at {
                identity
                    .agent_grants()
                    .revoke(
                        &wrapt_core::Ctx::system("loops.tests", clock),
                        grant,
                        "revoked in the test",
                    )
                    .await
                    .unwrap();
            }
        })
    }));
}

#[tokio::test]
async fn a_grant_revoked_during_the_tasks_read_stops_the_notes_read_in_collect() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    // A task in the period makes the precondition pass without reading Notes; `collect` is the
    // second Tasks read.
    f.tasks.script_change(
        task(
            &f,
            "T-1",
            "in_progress",
            "started",
            "org",
            None,
            400,
            3,
            false,
        ),
        None,
    );
    revoke_during_tasks_read(&f, 2);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(
        f.notes
            .changed_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "Notes was read with a stale context"
    );
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "permission_revoked");
    assert_eq!(f.notes.call_count(), 0);
}

#[tokio::test]
async fn a_grant_revoked_during_the_tasks_read_stops_the_notes_read_in_the_precondition() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    revoke_during_tasks_read(&f, 1);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(
        f.notes
            .changed_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "Notes was read with a stale context"
    );
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(col(&f, &key, n, "error_class").await, "permission_revoked");
}
