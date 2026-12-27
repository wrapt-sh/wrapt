//! The Granola import path (CC2a G3 tasks 1, 3 and 4): consumer, job, transcript, summary,
//! primary capture, events and the `meetings.process` start. Fictional notes only.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_integrations_api::IntegrationsError;
use wrapt_testkit::jobs::DrainReport;

use super::support::notes::{Answer, NoteSpec, ts};
use super::support::{Fx, user};

const CONSUMER: &str = "meetings.granola_import";
const IMPORT: &str = "meetings.import_note";

fn millis(s: &str) -> i64 {
    ts(s).as_jiff().as_millisecond()
}

async fn transcripts(f: &Fx, meeting: Uuid) -> Vec<(i64, bool)> {
    sqlx::query("SELECT version, is_current FROM meetings.transcript WHERE meeting_id = $1 ORDER BY version")
        .bind(meeting)
        .fetch_all(f.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("version"), r.get("is_current")))
        .collect()
}

async fn runs(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.workflow_run WHERE kind = 'meetings.process'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn assert_clean(payload: &Value) {
    let text = payload.to_string();
    for needle in [
        "pricing page",
        "launch checklist",
        "Sounds good",
        "agreed to ship",
    ] {
        assert!(!text.contains(needle), "payload leaks content: {text}");
    }
}

// ---- consumer and job ------------------------------------------------------------------------

#[tokio::test]
async fn an_event_enqueues_one_job_per_note_version_with_its_keys() {
    let f = Fx::new().await;
    let spec = NoteSpec::growth("not_aaa", "evt-1");
    f.notes.put(spec.build());
    f.emit_synced("not_aaa").await;
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    let jobs = f.jobs_of(IMPORT).await;
    assert_eq!(jobs.len(), 1, "two events of one version make one job");
    let version = millis("2026-10-20T10:35:00Z");
    assert_eq!(
        jobs[0].unique_key.as_deref(),
        Some(format!("import:not_aaa:{version}").as_str())
    );
    assert_eq!(jobs[0].ordering_key.as_deref(), Some("note:not_aaa"));
    assert_eq!(
        jobs[0].args,
        json!({"note_id": "not_aaa", "version": version})
    );
    let seen: i64 =
        sqlx::query_scalar("SELECT seen_version FROM meetings.note_sync WHERE note_id = 'not_aaa'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(seen, version);
}

#[tokio::test]
async fn a_replayed_event_is_deduplicated_through_processed_event() {
    let f = Fx::new().await;
    f.notes.put(NoteSpec::growth("not_aaa", "evt-1").build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    f.drain_jobs().await;
    assert_eq!(f.jobs_of(IMPORT).await.len(), 1);
    wrapt_testkit::events::replay(&f.events, f.test.db(), CONSUMER)
        .await
        .unwrap();
    f.drain_jobs().await;
    assert_eq!(
        f.jobs_of(IMPORT).await.len(),
        1,
        "the replay enqueued nothing"
    );
    assert_eq!(f.count("processed_event").await, 1);
}

#[tokio::test]
async fn a_new_version_gets_its_own_job_and_an_older_one_after_a_newer_changes_nothing() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    spec.updated = "2026-10-20T10:50:00Z";
    f.put_and_sync(&spec).await;
    assert_eq!(f.jobs_of(IMPORT).await.len(), 2);
    let newest = millis("2026-10-20T10:50:00Z");
    // An event of an older version arrives after the newer one was seen.
    f.emit_synced_at("not_aaa", ts("2026-10-20T10:40:00Z"))
        .await;
    f.drain_events().await;
    let report = f.drain_jobs().await;
    assert_eq!(
        f.jobs_of(IMPORT).await.len(),
        2,
        "no job for the older version"
    );
    assert_eq!(report.completed, 0);
    let (seen, imported): (i64, Option<i64>) = sqlx::query_as(
        "SELECT seen_version, imported_version FROM meetings.note_sync WHERE note_id = 'not_aaa'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!((seen, imported), (newest, Some(newest)));
}

#[tokio::test]
async fn a_version_that_arrives_while_the_first_job_runs_is_imported_by_its_own_job() {
    let f = Fx::new().await;
    let v1 = NoteSpec::growth("not_aaa", "evt-1");
    let mut v2 = v1.clone();
    v2.updated = "2026-10-20T10:50:00Z";
    v2.lines.push(super::support::notes::Line {
        who: super::support::notes::Who::Named("Ben Example"),
        text: "One more thing about the newsletter.",
        at: "2026-10-20T10:02:00Z",
        secs: 4,
    });
    f.notes.put(v1.build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    // After the first job has fetched version 1, the note changes and its event arrives; no
    // further provider event follows.
    let (notes, handles, updated) = (f.notes.clone(), f.handles(), ts(v2.updated));
    f.notes.after_next_fetch(move || {
        Box::pin(async move {
            notes.put(v2.build());
            handles.emit_synced_at("not_aaa", updated).await;
            handles.drain_events().await;
        })
    });
    let report = f.drain_jobs().await;
    assert_eq!(report.by_kind.get(IMPORT), Some(&2), "{report:?}");
    assert_eq!(f.jobs_of(IMPORT).await.len(), 2);
    let meeting = f.meeting_of_note("not_aaa").await;
    assert_eq!(transcripts(&f, meeting).await, [(1, false), (2, true)]);
    assert_eq!(f.notes.calls(), 2);
}

#[tokio::test]
async fn a_disabled_module_imports_nothing() {
    let f = Fx::new().await;
    f.gate(false).await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    assert_eq!(f.notes.calls(), 0);
    assert_eq!(f.count("meeting").await, 0);
}

#[tokio::test]
async fn not_configured_is_a_no_op() {
    let f = Fx::new().await;
    f.notes.set("not_aaa", Answer::NotConfigured);
    f.emit_synced_at("not_aaa", ts("2026-10-20T10:35:00Z"))
        .await;
    f.drain_events().await;
    let report = f.drain_jobs().await;
    assert_eq!(
        (report.completed, report.discarded, report.retried),
        (1, 0, 0)
    );
    assert_eq!(f.count("meeting").await, 0);
}

#[tokio::test]
async fn not_found_marks_an_existing_capture_removed_and_keeps_what_was_imported() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    f.notes.set("not_aaa", Answer::NotFound);
    spec.updated = "2026-10-20T11:30:00Z";
    f.emit_synced_at("not_aaa", ts(spec.updated)).await;
    f.drain_events().await;
    f.drain_jobs().await;
    let status: String = sqlx::query_scalar("SELECT status FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "removed");
    assert_eq!(f.count("transcript").await, 1, "nothing is deleted");
    let events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.capture_event WHERE status = 'removed'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn not_found_without_a_capture_does_nothing() {
    let f = Fx::new().await;
    f.emit_synced_at("not_zzz", ts("2026-10-20T10:35:00Z"))
        .await;
    f.drain_events().await;
    let report = f.drain_jobs().await;
    assert_eq!(report.completed, 1);
    assert_eq!(f.count("capture").await, 0);
}

#[tokio::test]
async fn a_transient_error_snoozes_and_the_import_succeeds_later() {
    let f = Fx::new().await;
    let spec = NoteSpec::growth("not_aaa", "evt-1");
    f.notes.set(
        "not_aaa",
        Answer::Error(IntegrationsError::ProviderUnavailable),
    );
    f.emit_synced_at("not_aaa", ts(spec.updated)).await;
    f.drain_events().await;
    let report: DrainReport = f.drain_jobs_now().await;
    assert_eq!((report.snoozed, report.discarded), (1, 0), "{report:?}");
    assert_eq!(f.count("meeting").await, 0);
    f.notes.put(spec.build());
    let report = f.drain_jobs().await;
    assert_eq!(report.by_kind.get(IMPORT), Some(&1), "{report:?}");
    assert_eq!(f.count("meeting").await, 1);
}

#[tokio::test]
async fn a_permanent_error_marks_the_capture_failed_emits_and_tells_the_owner() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    f.notes.set(
        "not_aaa",
        Answer::Error(IntegrationsError::ProviderRejected(
            "fictional refusal".into(),
        )),
    );
    spec.updated = "2026-10-20T11:30:00Z";
    f.emit_synced_at("not_aaa", ts(spec.updated)).await;
    f.drain_events().await;
    f.drain_jobs().await;
    let row = sqlx::query("SELECT status, failure_reason FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(
        row.get::<Option<String>, _>("failure_reason").as_deref(),
        Some("provider_rejected")
    );
    // The first sync also started a processing run, which fails without a scripted model
    // answer (stage `insights`, G4); this test is about the import failure.
    let failed: Vec<Value> = f
        .outbox(wrapt_meetings_api::events::CAPTURE_FAILED)
        .await
        .into_iter()
        .filter(|p| p["stage"].is_null())
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["reason"], "provider_rejected");
    assert_eq!(failed[0]["owner_id"], json!(user(1)));
    assert!(!failed[0].to_string().contains("fictional refusal"));
    // The Inbox describer turns the event into one item for the meeting owner.
    let rows = f
        .outbox_rows(wrapt_meetings_api::events::CAPTURE_FAILED)
        .await;
    let row = rows
        .iter()
        .find(|r| r.get::<Value, _>("payload")["stage"].is_null())
        .unwrap();
    let view = event_view(row);
    let describers = wrapt_meetings::inbox_describers();
    let (_, describer) = describers
        .iter()
        .find(|(kind, _)| *kind == wrapt_meetings_api::events::CAPTURE_FAILED)
        .unwrap();
    let drafts = describer.describe(&view);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "meetings.recording_failed");
    assert_eq!(drafts[0].recipients, [user(1)]);
    assert!(
        wrapt_meetings::inbox_types()
            .iter()
            .any(|t| t.id == "meetings.recording_failed")
    );
    // What was imported stays: a standard meeting keeps its organisation-wide ACL.
    let meeting = f.meeting_of_note("not_aaa").await;
    let (visibility, ..) = f.graph_acl(meeting).await;
    assert_eq!(visibility, "org");
}

pub fn event_view(row: &sqlx::postgres::PgRow) -> wrapt_shell_api::EventView {
    wrapt_shell_api::EventView {
        event_type: row.get("type"),
        schema_version: row.get("schema_version"),
        occurred_at: row.get("occurred_at"),
        actor: serde_json::from_value(row.get::<Value, _>("actor")).unwrap(),
        subject_ref: row.get::<String, _>("subject_ref").parse().unwrap(),
        subject_id: row.get("subject_id"),
        subject_version: None,
        payload: row.get("payload"),
        facets: None,
    }
}

#[tokio::test]
async fn a_permanent_error_without_a_capture_discards_the_job() {
    let f = Fx::new().await;
    f.notes.set(
        "not_aaa",
        Answer::Error(IntegrationsError::ProviderRejected(
            "fictional refusal".into(),
        )),
    );
    f.emit_synced_at("not_aaa", ts("2026-10-20T10:35:00Z"))
        .await;
    f.drain_events().await;
    let report = f.drain_jobs().await;
    assert_eq!(report.discarded, 1, "{report:?}");
    assert_eq!(f.count("meeting").await, 0);
    assert!(
        f.outbox(wrapt_meetings_api::events::CAPTURE_FAILED)
            .await
            .is_empty()
    );
}

// ---- transcript, summary, primary, events --------------------------------------------------

#[tokio::test]
async fn the_first_import_stores_transcript_speakers_summary_and_emits_without_text() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    assert_eq!(transcripts(&f, meeting).await, [(1, true)]);
    let segs = sqlx::query(
        "SELECT seq, start_ms, end_ms, text, rule FROM meetings.transcript_segment ORDER BY seq",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(segs.len(), 4);
    assert_eq!(segs[0].get::<i64, _>("start_ms"), 0);
    assert_eq!(segs[0].get::<i64, _>("end_ms"), 6_000);
    assert_eq!(segs[1].get::<i64, _>("start_ms"), 15_000);
    assert_eq!(segs[0].get::<String, _>("rule"), "granola_me");
    assert_eq!(segs[1].get::<String, _>("rule"), "granola_name");
    assert_eq!(segs[3].get::<String, _>("rule"), "other");
    let speakers: Vec<(String, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT s.label, s.rule, s.participant_id FROM meetings.transcript_speaker s ORDER BY s.label",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    let labels: Vec<_> = speakers.iter().map(|s| s.0.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Ada Example",
            "Ben Example",
            "Cleo Example",
            "Other participant"
        ]
    );
    assert!(speakers[0].2.is_some() && speakers[1].2.is_some() && speakers[3].2.is_none());
    let capture =
        sqlx::query("SELECT status, summary_md, web_url, owner_email FROM meetings.capture")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(capture.get::<String, _>("status"), "imported");
    assert_eq!(
        capture.get::<Option<String>, _>("summary_md").as_deref(),
        Some("## Summary\n\nThe team agreed to ship the pricing page.")
    );
    assert_eq!(capture.get::<String, _>("owner_email"), "ada@wrapt.example");

    for kind in [
        "meetings.capture.imported",
        "meetings.meeting.transcribed",
        "meetings.meeting.held",
    ] {
        let rows = f.outbox_rows(kind).await;
        assert_eq!(rows.len(), 1, "{kind}");
        let payload: Value = rows[0].get("payload");
        assert_clean(&payload);
        assert_eq!(
            payload["title"], "Fictional growth sync",
            "standard meetings carry the title"
        );
        assert_eq!(payload["visibility"], "standard");
        let acl: Value = rows[0].get("acl");
        assert_eq!(acl["visibility"], "org", "{kind}");
    }
    let held = &f.outbox("meetings.meeting.held").await[0];
    assert_eq!(held["evidence"], "capture");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT held_evidence FROM meetings.meeting")
            .fetch_one(f.test.admin())
            .await
            .unwrap(),
        "capture"
    );
}

#[tokio::test]
async fn a_new_transcript_version_only_when_the_content_hash_changes() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    // Same content, later updated_at, new summary: no new transcript.
    spec.updated = "2026-10-20T10:40:00Z";
    spec.summary = "The team agreed to ship the pricing page and the newsletter.";
    f.put_and_sync(&spec).await;
    assert_eq!(transcripts(&f, meeting).await, [(1, true)]);
    assert_eq!(f.outbox("meetings.meeting.transcribed").await.len(), 1);
    let summary: String = sqlx::query_scalar("SELECT summary_md FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(
        summary.contains("newsletter"),
        "the summary follows the note"
    );
    // Changed content: version 2, version 1 no longer current, held still once.
    spec.updated = "2026-10-20T10:50:00Z";
    spec.lines[1].text = "I can ship the pricing page by Thursday.";
    f.put_and_sync(&spec).await;
    assert_eq!(transcripts(&f, meeting).await, [(1, false), (2, true)]);
    assert_eq!(f.outbox("meetings.meeting.transcribed").await.len(), 2);
    assert_eq!(
        f.outbox("meetings.meeting.held").await.len(),
        1,
        "held is emitted once"
    );
}

#[tokio::test]
async fn an_edited_summary_is_never_overwritten() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    sqlx::query("UPDATE meetings.capture SET summary_edited_md = 'Edited by Ada.'")
        .execute(f.test.admin())
        .await
        .unwrap();
    spec.updated = "2026-10-20T10:40:00Z";
    spec.summary = "Granola wrote something new.";
    f.put_and_sync(&spec).await;
    let row = sqlx::query("SELECT summary_md, summary_edited_md FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        row.get::<Option<String>, _>("summary_edited_md").as_deref(),
        Some("Edited by Ada.")
    );
    assert!(row.get::<String, _>("summary_md").contains("something new"));
}

#[tokio::test]
async fn the_primary_capture_is_the_owners_note_else_the_earliest() {
    // The organiser (Ada) is the meeting owner: her note is primary although it came later.
    let f = Fx::new().await;
    let mut ben = NoteSpec::growth("not_ben", "evt-1");
    ben.owner = super::support::notes::BEN;
    ben.created = "2026-10-20T09:58:00Z";
    ben.updated = "2026-10-20T10:31:00Z";
    let ada = NoteSpec::growth("not_ada", "evt-1");
    f.put_and_sync(&ben).await;
    f.put_and_sync(&ada).await;
    let meeting = f.meeting_of_note("not_ada").await;
    let row = f.meeting(meeting).await;
    let primary: Uuid = row.get("primary_capture_id");
    let owner_note: Uuid =
        sqlx::query_scalar("SELECT id FROM meetings.capture WHERE provider_ref = 'not_ada'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(primary, owner_note);
    assert_eq!(
        row.get::<Option<Uuid>, _>("owner_user_id"),
        Some(user(1).as_uuid())
    );

    // Hosted outside, nobody owns it: the earliest note is primary.
    let f = Fx::new().await;
    let mut a = NoteSpec::growth("not_b1", "evt-2");
    let mut b = NoteSpec::growth("not_b2", "evt-2");
    for (spec, owner, created) in [
        (&mut a, super::support::notes::BEN, "2026-10-20T10:05:00Z"),
        (&mut b, super::support::notes::CLEO, "2026-10-20T10:02:00Z"),
    ] {
        spec.owner = owner;
        spec.created = created;
        let event = spec.event.as_mut().unwrap();
        event.organiser = "pat@northwind.example";
        event.invitees = vec![
            "pat@northwind.example",
            "ben@wrapt.example",
            "cleo@wrapt.example",
        ];
        spec.attendees = vec![super::support::notes::PAT, owner];
    }
    f.put_and_sync(&a).await;
    f.put_and_sync(&b).await;
    let meeting = f.meeting_of_note("not_b1").await;
    let primary: Uuid = f.meeting(meeting).await.get("primary_capture_id");
    let earliest: Uuid =
        sqlx::query_scalar("SELECT id FROM meetings.capture WHERE provider_ref = 'not_b2'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(primary, earliest);
}

// ---- rules and the skip decision -----------------------------------------------------------

#[tokio::test]
async fn a_skipped_decision_stores_the_capture_without_content() {
    let f = Fx::new().await;
    f.set_setting("meetings.rules.opt_out_action", json!("skip"))
        .await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.title = Some("[no-record] Fictional hiring chat");
    spec.event.as_mut().unwrap().title = "[no-record] Fictional hiring chat";
    f.put_and_sync(&spec).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    let capture = sqlx::query("SELECT status, summary_md FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(capture.get::<String, _>("status"), "skipped");
    assert_eq!(capture.get::<Option<String>, _>("summary_md"), None);
    assert_eq!(f.count("transcript").await, 0);
    assert_eq!(f.count("transcript_segment").await, 0);
    let row = f.meeting(meeting).await;
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("opt_out_marker")
    );
    let skipped = f.outbox("meetings.meeting.recording_skipped").await;
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["reason"], "opt_out_marker");
    assert_clean(&skipped[0]);
    assert!(f.outbox("meetings.capture.imported").await.is_empty());
    assert!(f.outbox("meetings.meeting.transcribed").await.is_empty());
    assert_eq!(runs(&f).await, 0);
    let (visibility, principals, class) = f.graph_acl(meeting).await;
    assert_eq!((visibility.as_str(), class), ("restricted", None));
    assert!(!principals.is_empty());
}

#[tokio::test]
async fn an_opt_out_marker_imports_privately_by_default() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.title = Some("Fictional reorg [no-record]");
    f.put_and_sync(&spec).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    let row = f.meeting(meeting).await;
    assert_eq!(row.get::<String, _>("record_decision"), "import_private");
    assert_eq!(f.count("transcript").await, 1);
    let (visibility, principals, class) = f.graph_acl(meeting).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    for u in [1, 2, 3] {
        assert!(principals.contains(&user(u).as_uuid()));
    }
    assert!(!principals.contains(&user(4).as_uuid()));
    for kind in [
        "meetings.capture.imported",
        "meetings.meeting.transcribed",
        "meetings.meeting.held",
    ] {
        let rows = f.outbox_rows(kind).await;
        let payload: Value = rows[0].get("payload");
        assert_eq!(payload["visibility"], "private");
        assert!(
            payload.get("title").is_none_or(Value::is_null),
            "no title for private meetings"
        );
        let acl: Value = rows[0].get("acl");
        assert_eq!(acl["visibility"], "restricted");
        assert_eq!(acl["data_class"], "recordings.private");
    }
}

#[tokio::test]
async fn a_meeting_hosted_outside_is_skipped_when_importing_those_is_off() {
    let f = Fx::new().await;
    f.set_setting("meetings.rules.import_hosted_by_others", json!(false))
        .await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.event.as_mut().unwrap().organiser = "pat@northwind.example";
    f.put_and_sync(&spec).await;
    let meeting = f.meeting_of_note("not_aaa").await;
    let row = f.meeting(meeting).await;
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("hosted_by_others")
    );
    assert!(!row.get::<bool, _>("hosted_by_us"));
}

// ---- workflow start (task 4) ----------------------------------------------------------------

#[tokio::test]
async fn a_new_current_transcript_starts_exactly_one_process_run() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    let report = f.put_and_sync(&spec).await;
    assert_eq!(runs(&f).await, 1);
    let meeting = f.meeting_of_note("not_aaa").await;
    let row = f.meeting(meeting).await;
    assert_eq!(row.get::<i64, _>("processing_generation"), 1);
    let pr =
        sqlx::query("SELECT generation, reason, run_id, transcript_id FROM meetings.process_run")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(pr.get::<i64, _>("generation"), 1);
    assert!(pr.get::<Option<Uuid>, _>("run_id").is_some());
    let step_jobs = report.by_kind.get("meetings.process").copied().unwrap_or(0);
    assert!(step_jobs >= 1, "the workflow steps ran: {report:?}");
    let state: String =
        sqlx::query_scalar("SELECT state FROM jobs.workflow_run WHERE kind = 'meetings.process'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "completed");

    // The same content again starts nothing.
    spec.updated = "2026-10-20T10:40:00Z";
    f.put_and_sync(&spec).await;
    assert_eq!(runs(&f).await, 1);
    assert_eq!(f.count("process_run").await, 1);
    // New content starts the next generation.
    spec.updated = "2026-10-20T10:50:00Z";
    spec.lines[2].text = "Then I will update the launch plan.";
    f.put_and_sync(&spec).await;
    assert_eq!(runs(&f).await, 2);
    assert_eq!(
        f.meeting(meeting)
            .await
            .get::<i64, _>("processing_generation"),
        2
    );
}

#[tokio::test]
async fn a_second_note_that_is_not_primary_starts_no_run() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_ada", "evt-1")).await;
    let mut ben = NoteSpec::growth("not_ben", "evt-1");
    ben.owner = super::support::notes::BEN;
    ben.created = "2026-10-20T10:01:00Z";
    f.put_and_sync(&ben).await;
    assert_eq!(f.count("capture").await, 2);
    assert_eq!(
        runs(&f).await,
        1,
        "insights run on the primary's transcript only"
    );
}

#[tokio::test]
async fn private_skipped_and_pending_meetings_start_no_run() {
    // Private: waiting for an EU route (D10).
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.title = Some("Fictional reorg [no-record]");
    f.put_and_sync(&spec).await;
    assert_eq!(runs(&f).await, 0);
    let meeting = f.meeting_of_note("not_aaa").await;
    assert_eq!(
        f.meeting(meeting).await.get::<String, _>("insights_state"),
        "waiting_eu_route"
    );

    // Skipped.
    let f = Fx::new().await;
    f.set_setting("meetings.rules.opt_out_action", json!("skip"))
        .await;
    f.put_and_sync(&spec).await;
    assert_eq!(runs(&f).await, 0);

    // Classification pending (a connected invitee, the event not cached).
    let f = Fx::new().await;
    f.presence.connect(true);
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt-1"))
        .await;
    assert_eq!(runs(&f).await, 0);
    let meeting = f.meeting_of_note("not_aaa").await;
    assert_eq!(
        f.meeting(meeting).await.get::<String, _>("insights_state"),
        "awaiting_classification"
    );
}
