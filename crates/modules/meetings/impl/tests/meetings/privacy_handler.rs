//! The Meetings C15 handler (CC3 G4, plan D9): `find`, `export`, `erase` in both modes, holds,
//! the scrub of every text and JSON store and the erasure lock against a later
//! version of the same note or event. The data subject is Pat Example, an external
//! guest of a growth sync; everyone is fictional.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_privacy_api::{EraseAction, EraseMode, PrivacyHandler, RowVisibility};

use super::support::google::Cal;
use super::support::privacy::{PAT_EMAIL, PAT_NAME, pat, pat_email_only, pat_spec};
use super::support::{Fx, user};

async fn participants(f: &Fx, meeting: Uuid) -> Vec<(String, Option<String>, Option<i32>)> {
    sqlx::query(
        "SELECT display_name, email, external_n FROM meetings.participant \
         WHERE meeting_id = $1 ORDER BY display_name",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect()
}

async fn speakers(f: &Fx, meeting: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT sp.label FROM meetings.transcript_speaker sp \
         JOIN meetings.transcript t ON t.id = sp.transcript_id WHERE t.meeting_id = $1 ORDER BY 1",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn segments(f: &Fx, meeting: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT s.text FROM meetings.transcript_segment s \
         JOIN meetings.transcript t ON t.id = s.transcript_id WHERE t.meeting_id = $1 \
         ORDER BY s.seq",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

fn entry<'a>(
    report: &'a wrapt_privacy_api::EraseReport,
    store: &str,
    action: &EraseAction,
) -> Option<&'a wrapt_privacy_api::EraseEntry> {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
}

fn legal_hold() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

// ---- find ---------------------------------------------------------------------------------

#[tokio::test]
async fn find_by_email_user_and_person_ref() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    sqlx::query(
        "UPDATE meetings.participant SET person_ref = 'P-12' WHERE meeting_id = $1 AND email = $2",
    )
    .bind(meeting)
    .bind(PAT_EMAIL)
    .execute(f.test.admin())
    .await
    .unwrap();
    let h = f.handler();
    let cx = f.pcx(&[]);
    let count = |found: &[wrapt_privacy_api::Finding], store: &str, relation: &str| {
        found
            .iter()
            .find(|x| x.store == store && x.relation == relation)
            .map_or(0, |x| x.count)
    };

    let by_email = h.find(&cx, &pat_email_only()).await.unwrap();
    assert_eq!(count(&by_email, "meetings.participant", "participant"), 1);
    assert!(
        count(&by_email, "meetings.capture", "text") >= 1,
        "the summary names the address"
    );

    let mut by_ref =
        wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::ExternalPerson);
    by_ref.person_refs = vec!["P-12".to_owned()];
    let found = h.find(&cx, &by_ref).await.unwrap();
    assert_eq!(count(&found, "meetings.participant", "participant"), 1);

    // Ada is a user, the note owner and the meeting owner; Ben is a participant.
    let mut ada = wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    ada.user_ids = vec![user(1).as_uuid()];
    let found = h.find(&cx, &ada).await.unwrap();
    assert_eq!(count(&found, "meetings.participant", "participant"), 1);
    assert_eq!(count(&found, "meetings.meeting", "owner"), 1);
    assert_eq!(count(&found, "meetings.capture", "owner"), 1);
    let mut ben = wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    ben.user_ids = vec![user(2).as_uuid()];
    let found = h.find(&cx, &ben).await.unwrap();
    assert_eq!(count(&found, "meetings.participant", "participant"), 1);
    assert_eq!(count(&found, "meetings.meeting", "owner"), 0);
}

#[tokio::test]
async fn find_name_matches_flagged_for_review() {
    let f = Fx::new().await;
    f.pat_meeting("not_pat", "evt-pat").await;
    // Only the name is known: speech and speakers that carry it are name matches for an admin to
    // review, not certain matches.
    let mut by_name =
        wrapt_privacy_api::SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::ExternalPerson);
    by_name.names = vec![PAT_NAME.to_owned()];
    let found = f.handler().find(&f.pcx(&[]), &by_name).await.unwrap();
    let has = |store: &str, relation: &str| {
        found
            .iter()
            .any(|x| x.store == store && x.relation == relation && x.count > 0)
    };
    assert!(has("meetings.transcript_segment", "name_match_review"));
    assert!(has("meetings.transcript_speaker", "name_match_review"));
    assert!(
        !found.iter().any(|x| x.relation == "participant"),
        "a name alone is not an exact match: {found:?}"
    );
}

#[tokio::test]
async fn find_matches_identifiers_only_in_summary_or_calendar_cache() {
    let f = Fx::new().await;
    // A meeting Pat did not attend: the address appears only in the summary and in a cached
    // calendar copy.
    let id = f
        .process(
            &super::support::notes::NoteSpec::growth("not_aaa", "evt-1"),
            super::support::ai::growth_insights(),
        )
        .await;
    sqlx::query("UPDATE meetings.capture SET summary_md = 'Forward the notes to pat@northwind.example' WHERE meeting_id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.calendar_event (id, owner_user_id, event_id, attendees) \
         VALUES ($1, $2, 'cache-1', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .bind(json!([{"email": PAT_EMAIL, "response_status": "accepted"}]))
    .execute(f.test.admin())
    .await
    .unwrap();
    let found = f
        .handler()
        .find(&f.pcx(&[]), &pat_email_only())
        .await
        .unwrap();
    let has = |store: &str| {
        found
            .iter()
            .any(|x| x.store == store && x.relation == "text" && x.count > 0)
    };
    assert!(has("meetings.capture"), "{found:?}");
    assert!(has("meetings.calendar_event"), "{found:?}");
    assert!(
        !found.iter().any(|x| x.relation == "participant"),
        "Pat is no participant: {found:?}"
    );
}

// ---- export -------------------------------------------------------------------------------

#[tokio::test]
async fn export_has_metadata_own_segments_and_7_day_links_with_row_acl() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let rec = f
        .insert_recording(
            meeting,
            1,
            "stored",
            Some(Uuid::now_v7()),
            "2026-10-20T10:30:00Z",
        )
        .await;
    sqlx::query(
        "UPDATE meetings.recording SET package_state = 'ready', \
           package_prefix = 'meetings/meeting/M-1/package/a1/' WHERE id = $1",
    )
    .bind(rec)
    .execute(f.test.admin())
    .await
    .unwrap();

    let bundle = f.handler().export(&f.pcx(&[]), &pat()).await.unwrap();
    assert_eq!(bundle.module, "meetings");
    let section = |store: &str| bundle.sections.iter().find(|s| s.store == store).unwrap();

    let meetings = section("meetings.meeting");
    assert_eq!(meetings.rows.len(), 1);
    let row = &meetings.rows[0];
    assert_eq!(row.data["ref"], "M-1");
    assert_eq!(row.data["title"], "Fictional growth sync");
    assert_eq!(row.data["participant"]["display_name"], PAT_NAME);
    let acl = row.acl.as_ref().expect("a row ACL");
    assert_eq!(acl.visibility, RowVisibility::Org);
    assert_eq!(acl.entity_id, Some(meeting));

    // Only what Pat said.
    let lines = section("meetings.transcript_segment");
    assert_eq!(lines.rows.len(), 1);
    assert_eq!(
        lines.rows[0].data["text"],
        "I will send the contract by Monday."
    );
    assert!(lines.rows[0].acl.is_some());

    // A link per packaged part, valid seven days.
    let links = section("meetings.recording");
    assert_eq!(links.rows.len(), 1);
    assert!(
        links.rows[0].data["link"]
            .as_str()
            .unwrap()
            .ends_with("master.m3u8")
    );
    assert!(links.rows[0].acl.is_some());
    let grants = f.files.grants.lock().unwrap().clone();
    assert_eq!(grants.len(), 1);
    assert_eq!(
        grants[0].2,
        std::time::Duration::from_secs(7 * 24 * 60 * 60)
    );
}

// ---- erase(Delete) ------------------------------------------------------------------------

#[tokio::test]
async fn erase_delete_deletes_participant_meetings_and_reports_pending_media() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let other = f
        .process(
            &super::support::notes::NoteSpec::earlier("not_other", "evt-2"),
            super::support::ai::quiet_insights(),
        )
        .await;
    let file = Uuid::now_v7();
    f.insert_recording(meeting, 1, "stored", Some(file), "2026-10-20T10:30:00Z")
        .await;
    // Files is down: the bytes cannot leave yet.
    *f.files.purge_failures.lock().unwrap() = 100;

    f.insert_draft(meeting, "Follow-up", "Thanks for joining.")
        .await;
    let h = f.handler();
    let report = h
        .erase(&f.pcx(&[]), &pat(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        entry(&report, "meetings.meeting", &EraseAction::Deleted).map(|e| e.count),
        Some(1)
    );
    assert_eq!(f.count("meeting_draft").await, 0, "the drafts went with it");
    assert_eq!(
        f.meeting(meeting)
            .await
            .get::<Option<String>, _>("deletion_reason")
            .as_deref(),
        Some("privacy_request")
    );
    assert!(
        f.meeting(meeting)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("deleted_at")
            .is_some()
    );
    assert!(
        f.meeting(other)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("deleted_at")
            .is_none(),
        "a meeting Pat was not in stays"
    );
    assert!(participants(&f, meeting).await.is_empty());
    assert!(
        report.has_pending(),
        "the video is not gone yet: {report:?}"
    );
    assert_eq!(report.pending[0].store, "meetings.recording");
    assert!(f.files.purged_ids().is_empty());

    // Files answers again: the sweep pays the owed purge, and a repeat finds nothing pending.
    *f.files.purge_failures.lock().unwrap() = 0;
    f.run_sweep().await;
    assert_eq!(f.files.purged_ids(), vec![file]);
    let again = h
        .erase(&f.pcx(&[]), &pat(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(!again.has_pending(), "{again:?}");
    assert_eq!(again.total_changed(), 0, "idempotent: {again:?}");
}

#[tokio::test]
async fn erase_delete_retains_held_meeting() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let report = f
        .handler()
        .erase(&f.pcx(&[meeting]), &pat(), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        entry(&report, "meetings.meeting", &legal_hold()).map(|e| e.count),
        Some(1),
        "{report:?}"
    );
    assert_eq!(report.total_changed(), 0);
    assert!(
        f.meeting(meeting)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("deleted_at")
            .is_none()
    );
    assert_eq!(
        participants(&f, meeting).await.len(),
        4,
        "nothing was touched"
    );
}

// ---- erase(Pseudonymize) ------------------------------------------------------------------

#[tokio::test]
async fn erase_pseudonymize_labels_participant_and_speaker_external_participant_n() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let report = f
        .handler()
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry(&report, "meetings.participant", &EraseAction::Pseudonymized).map(|e| e.count),
        Some(1)
    );
    assert_eq!(
        entry(
            &report,
            "meetings.transcript_speaker",
            &EraseAction::Pseudonymized
        )
        .map(|e| e.count),
        Some(1)
    );
    let people = participants(&f, meeting).await;
    assert!(
        people
            .iter()
            .any(|p| p.0 == "External participant #1" && p.1.is_none() && p.2 == Some(1)),
        "{people:?}"
    );
    assert!(
        !people
            .iter()
            .any(|p| p.0 == PAT_NAME || p.1.as_deref() == Some(PAT_EMAIL))
    );
    let labels = speakers(&f, meeting).await;
    assert!(
        labels.contains(&"External participant #1".to_owned()),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|l| l.contains("Pat")));
    // The line itself is Pat's own record and stays, under the new label.
    assert!(
        segments(&f, meeting)
            .await
            .contains(&"I will send the contract by Monday.".to_owned())
    );
}

#[tokio::test]
async fn erase_pseudonymize_redacts_mentions_and_clears_task_excerpts() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    // The two items became suggested tasks; the one citing Pat's words (s0003) owes a clearing.
    assert_eq!(f.tasks.tasks(), 2);
    let cites_pat: String = sqlx::query_scalar(
        "SELECT task_ref FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE 'Send the contract%'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let cites_ben: String = sqlx::query_scalar(
        "SELECT task_ref FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE 'Review the pricing%'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();

    let draft = f
        .insert_draft(
            meeting,
            "Note for Pat Example",
            "Pat Example asked for the contract.",
        )
        .await;

    f.handler()
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();

    // A follow-up draft naming the subject is scrubbed too.
    let (title, body): (String, String) =
        sqlx::query_as("SELECT title, body_md FROM meetings.meeting_draft WHERE id = $1")
            .bind(draft)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(
        !title.contains("Pat") && !body.contains("Pat"),
        "{title} / {body}"
    );

    // Mentions in other people's speech are "a person".
    let lines = segments(&f, meeting).await;
    assert!(
        lines.contains(&"a person asked about the pricing page.".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"Thanks a person, that helps.".to_owned()),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("Pat")));
    // Tasks was told, through C1, to clear the excerpt of the task citing Pat's speech only.
    let cleared = f.tasks.cleared.lock().unwrap().clone();
    assert!(cleared.contains(&cites_pat), "{cleared:?}");
    assert!(!cleared.contains(&cites_ben), "{cleared:?}");
    let pending: Option<String> =
        sqlx::query_scalar("SELECT c1_pending FROM meetings.action_item WHERE task_ref = $1")
            .bind(&cites_pat)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(pending, None, "the clearing was paid");
}

#[tokio::test]
async fn erase_is_idempotent() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let h = f.handler();
    let first = h
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(first.total_changed() > 0);
    let version: i64 = f.meeting(meeting).await.get("version");
    let after_first = f.everything_of(meeting).await;
    let second = h
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(second.total_changed(), 0, "{second:?}");
    assert!(!second.has_pending());
    assert_eq!(
        f.meeting(meeting).await.get::<i64, _>("version"),
        version,
        "a rerun touches nothing"
    );
    assert_eq!(f.everything_of(meeting).await, after_first);
}

#[tokio::test]
async fn erase_pseudonymize_retains_held_meeting_by_id_or_company() {
    let f = Fx::new().await;
    let by_id = f.pat_meeting("not_pat1", "evt-pat1").await;
    let by_company = f.pat_meeting("not_pat2", "evt-pat2").await;
    let company = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
         VALUES ($1, 'C-7', $2, 'Northwind Example')",
    )
    .bind(by_company)
    .bind(company)
    .execute(f.test.admin())
    .await
    .unwrap();
    let report = f
        .handler()
        .erase(&f.pcx(&[by_id, company]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry(&report, "meetings.meeting", &legal_hold()).map(|e| e.count),
        Some(2),
        "{report:?}"
    );
    assert_eq!(report.total_changed(), 0, "{report:?}");
    for id in [by_id, by_company] {
        assert!(
            f.everything_of(id).await.contains(PAT_EMAIL),
            "held data stays whole"
        );
        assert!(
            participants(&f, id)
                .await
                .iter()
                .any(|p| p.1.as_deref() == Some(PAT_EMAIL))
        );
    }
}

#[tokio::test]
async fn pseudonymize_scrubs_summary_calendar_cache_historical_output_and_titles() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    // Stores the first pass did not reach: an edited summary, a title, the organiser, a stored
    // model answer and its stats, a cached calendar copy and the series.
    sqlx::query(
        "UPDATE meetings.capture SET summary_edited_md = 'Edited: Pat Example agreed', \
           owner_email = 'pat@northwind.example' WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET title = 'Call with Pat Example', organiser_email = 'pat@northwind.example' WHERE id = $1")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.insight_run SET output = $2, stats = $3 WHERE meeting_id = $1")
        .bind(meeting)
        .bind(json!({"decisions": [{"text": "Pat Example signs"}], "who": "pat@northwind.example"}))
        .bind(json!({"note": "about Pat Example"}))
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.feedback SET note = NULL WHERE meeting_id = $1")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.feedback (id, meeting_id, subject_kind, action, note) \
         VALUES ($1, $2, 'summary', 'edited', 'Pat Example was misquoted')",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let event = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.calendar_event (id, owner_user_id, event_id, title, organiser_email, attendees) \
         VALUES ($1, $2, 'cache-pat', 'Pat Example intro', 'pat@northwind.example', $3)",
    )
    .bind(event)
    .bind(user(1).as_uuid())
    .bind(json!([{"email": PAT_EMAIL, "displayName": PAT_NAME}]))
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO meetings.calendar_event_link (calendar_event_id, meeting_id) VALUES ($1, $2)",
    )
    .bind(event)
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let series = Uuid::now_v7();
    sqlx::query("INSERT INTO meetings.series (id, ical_uid, title, organiser_email, project_id) VALUES ($1, 'ical-pat', 'Pat Example weekly', 'pat@northwind.example', '01930000-0000-7000-8000-00000000de01')")
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $2 WHERE id = $1")
        .bind(meeting)
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();

    let report = f
        .handler()
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    for store in [
        "meetings.capture",
        "meetings.chapter",
        "meetings.decision",
        "meetings.action_item",
        "meetings.feedback",
        "meetings.insight_run",
        "meetings.calendar_event",
        "meetings.series",
        "meetings.meeting",
        "meetings.transcript_segment",
    ] {
        assert!(
            entry(&report, store, &EraseAction::Redacted).is_some_and(|e| e.count > 0),
            "{store} was not redacted: {report:?}"
        );
    }
    let all = f.everything_of(meeting).await.to_lowercase();
    assert!(!all.contains("pat example"), "{all}");
    assert!(!all.contains("northwind"), "{all}");
    let stats: serde_json::Value =
        sqlx::query_scalar("SELECT stats FROM meetings.insight_run WHERE meeting_id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!stats.to_string().contains("Pat Example"));
    let note: String =
        sqlx::query_scalar("SELECT note FROM meetings.feedback WHERE meeting_id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!note.contains("Pat"));
    let (series_title, series_organiser): (String, Option<String>) =
        sqlx::query_as("SELECT title, organiser_email FROM meetings.series WHERE id = $1")
            .bind(series)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!series_title.contains("Pat"));
    assert_eq!(series_organiser, None);
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_email FROM meetings.capture WHERE meeting_id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(owner, None);
    // Search reads the meeting again, and insights run again over the scrubbed transcript.
    assert!(!f.outbox("meetings.meeting.updated").await.is_empty());
    assert!(
        !f.jobs_of("meetings.process").await.is_empty()
            || f.count("meetings.process_run").await >= 2,
        "insights are regenerated"
    );
}

// ---- the erasure lock ---------------------------------------------------------

#[tokio::test]
async fn updated_granola_version_after_pseudonymize_is_withheld() {
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    f.handler()
        .erase(&f.pcx(&[]), &pat(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    // The regeneration the erasure queued runs over the scrubbed transcript.
    f.script_run(
        super::support::ai::quiet_insights(),
        super::support::ai::no_topics(),
    );
    f.drain_jobs().await;
    let before = f.everything_of(meeting).await;
    assert!(!before.contains("Pat"), "{before}");

    // Granola sends a later version of the same note: it still names Pat everywhere. No model
    // answer is scripted: nothing of it is imported, so nothing runs.
    let mut later = pat_spec("not_pat", "evt-pat");
    later.updated = "2026-10-20T12:00:00Z";
    later.summary = "Pat Example confirmed; write to pat@northwind.example.";
    f.put_and_sync(&later).await;

    assert_eq!(
        f.everything_of(meeting).await,
        before,
        "nothing of the new version was stored"
    );
    assert!(
        !participants(&f, meeting)
            .await
            .iter()
            .any(|p| p.1.as_deref() == Some(PAT_EMAIL)),
        "the address did not come back through the participants"
    );
    let withheld: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.capture_event e JOIN meetings.capture c ON c.id = e.capture_id \
         WHERE c.meeting_id = $1 AND e.status = 'withheld_after_erasure'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(withheld, 1, "the version is recorded, without content");
    // The same version again records nothing more.
    f.sync("not_pat").await;
    let again: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.capture_event WHERE status = 'withheld_after_erasure'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(again, 1);
}

#[tokio::test]
async fn calendar_attendee_change_after_erasure_ignored() {
    let f = Fx::new().await;
    f.cal(&Cal::new(
        "evt-cal",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    ))
    .await;
    let meeting = f.meeting_for_event("evt-cal").await.expect("a meeting");
    assert!(
        participants(&f, meeting)
            .await
            .iter()
            .any(|p| p.1.as_deref() == Some(PAT_EMAIL))
    );

    f.handler()
        .erase(&f.pcx(&[]), &pat_email_only(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    let locked: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.calendar_event_link WHERE meeting_id = $1 AND erasure_locked_at IS NOT NULL")
        .bind(meeting)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(locked, 1);
    assert!(
        !participants(&f, meeting)
            .await
            .iter()
            .any(|p| p.1.as_deref() == Some(PAT_EMAIL))
    );

    // Google sends the event again, newer, with Pat among the attendees.
    f.cal(
        &Cal::new("evt-cal", "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
            .updated("2026-10-20T09:00:00Z")
            .respond(PAT_EMAIL, "tentative"),
    )
    .await;
    assert!(
        !participants(&f, meeting)
            .await
            .iter()
            .any(|p| p.1.as_deref() == Some(PAT_EMAIL)),
        "the attendee change was ignored: {:?}",
        participants(&f, meeting).await
    );
    let cached: String = sqlx::query_scalar(
        "SELECT attendees::text FROM meetings.calendar_event WHERE event_id = 'evt-cal'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(!cached.contains("northwind"), "{cached}");
}

#[tokio::test]
async fn find_and_erase_cover_a_subject_only_in_a_draft() {
    for mode in [EraseMode::Pseudonymize, EraseMode::Delete] {
        let f = Fx::new().await;
        // A meeting Pat did not attend: the address occurs only in a follow-up draft.
        let id = f
            .process(
                &super::support::notes::NoteSpec::growth("not_aaa", "evt-1"),
                super::support::ai::growth_insights(),
            )
            .await;
        let draft = f
            .insert_draft(
                id,
                "Follow up",
                "Send the recap to pat@northwind.example tomorrow.",
            )
            .await;
        let text_of = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT title || ' ' || body_md FROM meetings.meeting_draft WHERE id = $1",
            )
            .bind(draft)
            .fetch_one(f.test.admin())
            .await
            .unwrap()
        };

        let found = f
            .handler()
            .find(&f.pcx(&[]), &pat_email_only())
            .await
            .unwrap();
        assert!(
            found.iter().any(|x| x.store == "meetings.meeting_draft"
                && x.relation == "text"
                && x.count == 1),
            "{mode:?}: discovery misses the draft: {found:?}"
        );

        f.handler()
            .erase(&f.pcx(&[]), &pat_email_only(), mode)
            .await
            .unwrap();
        let after = text_of().await;
        assert!(
            !after.contains("northwind"),
            "{mode:?}: the draft still holds the address: {after}"
        );
    }
}

#[tokio::test]
async fn delete_mode_erasure_then_newer_calendar_event_does_not_restore_the_cache() {
    let f = Fx::new().await;
    f.cal(&Cal::new(
        "evt-cal",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    ))
    .await;
    let meeting = f.meeting_for_event("evt-cal").await.expect("a meeting");

    // Pat took part: the meeting is deleted, and the link to the cached event goes with it.
    f.handler()
        .erase(&f.pcx(&[]), &pat_email_only(), EraseMode::Delete)
        .await
        .unwrap();
    let deleted: bool =
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(deleted, "the meeting was deleted");
    let cache = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT coalesce(title, '') || ' ' || coalesce(organiser_email, '') || ' ' || \
                    attendees::text FROM meetings.calendar_event WHERE event_id = 'evt-cal'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert!(!cache().await.contains("northwind"), "{}", cache().await);

    // Google sends the event again, newer, with Pat among the attendees and in the title.
    f.cal(
        &Cal::new("evt-cal", "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
            .updated("2026-10-20T09:00:00Z")
            .titled("Sync with pat@northwind.example")
            .organised_by(PAT_EMAIL)
            .respond(PAT_EMAIL, "tentative"),
    )
    .await;
    let after = cache().await;
    assert!(
        !after.contains("northwind"),
        "the newer event restored the erased subject into the cache: {after}"
    );
}
