//! ADR-0009 authorization and the ADR-0045 section 4 access matrix, as pure rows.

use std::path::Path;

use wrapt_authz::{Action, decide};
use wrapt_testkit::authz::run_matrix;

#[test]
fn the_matrix_holds_and_covers_every_action() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let actions: Vec<_> = Action::ALL.iter().map(|a| a.as_str()).collect();
    let report = run_matrix(&path, &actions, |p, action, r| {
        decide(p, action.parse::<Action>().unwrap(), r)
    })
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.rows >= 26, "{report:?}");
    assert_eq!(report.checks, report.rows * actions.len());
}

// ---- the service applies the matrix (ADR-0045 section 4) --------------------------------------

use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{ListMeetings, TranscriptQuery};

use super::support::ai::{growth_insights, quiet_insights};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;
const GINA: u128 = 5;
const CLASS: &[DataClass] = &[DataClass::RecordingsPrivate];

/// M-1 is an ordinary meeting; M-2 is private (an opt-out marker) with Ada, Ben and Cleo.
async fn standard_and_private() -> Fx {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    f.process(
        &NoteSpec::earlier("not_bbb", "evt-2").titled("Fictional board prep [no-record]"),
        quiet_insights(),
    )
    .await;
    f
}

async fn can_get(f: &Fx, cx: &wrapt_core::Ctx, key: &str) -> bool {
    match f.svc.get(cx, key).await {
        Ok(_) => true,
        Err(MeetingsError::NotFound) => false,
        Err(other) => panic!("{key}: {other:?}"),
    }
}

async fn can_read_transcript(f: &Fx, cx: &wrapt_core::Ctx, key: &str) -> bool {
    match f.svc.transcript(cx, key, TranscriptQuery::default()).await {
        Ok(_) => true,
        Err(MeetingsError::NotFound) => false,
        Err(other) => panic!("{key}: {other:?}"),
    }
}

#[tokio::test]
async fn a_standard_meeting_is_open_to_members_admins_and_scoped_agents_but_not_to_strangers() {
    let f = standard_and_private().await;
    for (who, cx, allowed) in [
        (
            "member who did not attend",
            f.session(DEV, Role::Member),
            true,
        ),
        ("admin", f.session(DEV, Role::Admin), true),
        (
            "agent with meetings:read",
            f.agent(DEV, &["meetings:read"], &[]),
            true,
        ),
        (
            "agent scoped to tasks",
            f.agent(DEV, &["tasks:read"], &[]),
            false,
        ),
    ] {
        assert_eq!(can_get(&f, &cx, "M-1").await, allowed, "{who}");
        assert_eq!(can_read_transcript(&f, &cx, "M-1").await, allowed, "{who}");
    }
}

#[tokio::test]
async fn a_guest_reads_only_meetings_they_attended() {
    let f = standard_and_private().await;
    let m1 = f.meeting_of_note("not_aaa").await;
    let guest = f.session(GINA, Role::Guest);
    assert!(!can_get(&f, &guest, "M-1").await, "a stranger");
    assert!(
        f.svc
            .list(&guest, ListMeetings::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Invited, did not attend.
    f.add_participant(
        m1,
        "Gina Example",
        "gina@partner.example",
        Some(GINA),
        false,
    )
    .await;
    assert!(!can_get(&f, &guest, "M-1").await, "invited but absent");

    // Attended.
    sqlx::query(
        "UPDATE meetings.participant SET attended = true WHERE meeting_id = $1 AND user_id = $2",
    )
    .bind(m1)
    .bind(user(GINA).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    assert!(can_get(&f, &guest, "M-1").await, "attended");
    assert!(can_read_transcript(&f, &guest, "M-1").await);
    let listed = f.svc.list(&guest, ListMeetings::default()).await.unwrap();
    assert_eq!(listed.items.len(), 1);
    // Never the private one, attended or not.
    assert!(!can_get(&f, &guest, "M-2").await);
}

#[tokio::test]
async fn a_private_meeting_needs_participation_and_the_recordings_private_class() {
    let f = standard_and_private().await;
    for (who, cx, allowed) in [
        (
            "participant with the class",
            f.session_with(BEN, Role::Member, CLASS),
            true,
        ),
        (
            "owner with the class",
            f.session_with(ADA, Role::Member, CLASS),
            true,
        ),
        (
            "participant without the class",
            f.session(BEN, Role::Member),
            false,
        ),
        (
            "member with the class, not a participant",
            f.session_with(DEV, Role::Member, CLASS),
            false,
        ),
        (
            "admin, not a participant, with the class",
            f.session_with(DEV, Role::Admin, CLASS),
            false,
        ),
        (
            "admin who is a participant, without the grant",
            f.session(ADA, Role::Admin),
            false,
        ),
        (
            "admin who is a participant, with the grant",
            f.session_with(ADA, Role::Admin, CLASS),
            true,
        ),
        (
            "agent with meetings:read and the class scope",
            f.agent(BEN, &["meetings:read", "dc:recordings.private"], CLASS),
            true,
        ),
        (
            "agent without the class scope",
            f.agent(BEN, &["meetings:read"], CLASS),
            false,
        ),
        (
            "agent whose user lacks the class",
            f.agent(BEN, &["meetings:read", "dc:recordings.private"], &[]),
            false,
        ),
        (
            "agent without meetings:read",
            f.agent(BEN, &["dc:recordings.private"], CLASS),
            false,
        ),
    ] {
        assert_eq!(can_get(&f, &cx, "M-2").await, allowed, "get: {who}");
        assert_eq!(
            can_read_transcript(&f, &cx, "M-2").await,
            allowed,
            "transcript: {who}"
        );
        let listed = f.svc.list(&cx, ListMeetings::default()).await;
        let sees_in_list = listed.is_ok_and(|p| p.items.iter().any(|m| m.key == "M-2"));
        assert_eq!(sees_in_list, allowed, "list: {who}");
    }
}

#[tokio::test]
async fn reading_a_private_transcript_is_audited_and_an_ordinary_one_is_not() {
    let f = standard_and_private().await;
    let count = |key: &'static str| {
        let admin = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit.entry WHERE category = 'sensitive_read' \
                 AND action = 'meetings.transcript.read' AND subject_ref = $1",
            )
            .bind(key)
            .fetch_one(&admin)
            .await
            .unwrap()
        }
    };
    let ben = f.session_with(BEN, Role::Member, CLASS);
    f.svc
        .transcript(&ben, "M-1", TranscriptQuery::default())
        .await
        .unwrap();
    assert_eq!(count("M-1").await, 0, "an ordinary meeting is not audited");

    f.svc
        .transcript(&ben, "M-2", TranscriptQuery::default())
        .await
        .unwrap();
    assert_eq!(count("M-2").await, 1);
    // A refused read leaves no entry of a read that did not happen.
    let _ = f
        .svc
        .transcript(
            &f.session(DEV, Role::Member),
            "M-2",
            TranscriptQuery::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(count("M-2").await, 1);

    // The entry names ids and counts, never words of the transcript.
    let row: (String, serde_json::Value, uuid::Uuid) = sqlx::query_as(
        "SELECT outcome, details, actor_user_id FROM audit.entry \
         WHERE action = 'meetings.transcript.read'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, "success");
    assert_eq!(row.2, user(BEN).as_uuid());
    let text = row.1.to_string();
    assert!(
        !text.contains("Welcome") && !text.contains("pricing"),
        "{text}"
    );
    assert!(text.contains("segments"), "{text}");
}
