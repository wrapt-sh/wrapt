//! The Meetings search provider (CC2a G5.4, plan D16): documents per part, the ACL of D11, no
//! documents without imported content, triggers, and a trigger for every searchable mutation.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings::search_provider;
use wrapt_meetings_api::SkipReason;
use wrapt_meetings_api::dto::{PatchMeeting, SkipRequest};
use wrapt_search_api::{Anchor, EntityDocs, Part, SearchProvider, Visibility};

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::{ADA, BEN, NoteSpec, PAT};
use super::support::{Fx, user};

const ADA_N: u128 = 1;

fn provider(f: &Fx) -> std::sync::Arc<dyn SearchProvider> {
    search_provider(f.test.db().clone())
}

async fn docs(f: &Fx, id: Uuid) -> Option<EntityDocs> {
    provider(f)
        .documents(&f.cx(), id)
        .await
        .expect("the provider reads")
}

async fn processed() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    (f, id)
}

fn of(set: &EntityDocs, part: Part) -> Vec<&wrapt_search_api::SearchDoc> {
    set.docs.iter().filter(|d| d.part == part).collect()
}

#[test]
fn the_provider_declares_every_trigger() {
    for trigger in [
        "meetings.meeting.transcribed",
        "meetings.meeting.summarized",
        "meetings.meeting.updated",
        "meetings.meeting.acl_changed",
        "meetings.meeting.recording_skipped",
    ] {
        assert!(
            wrapt_meetings::SEARCH_TRIGGERS.contains(&trigger),
            "{trigger}"
        );
    }
}

#[tokio::test]
async fn a_standard_meeting_has_main_segment_topic_and_decision_documents() {
    let (f, id) = processed().await;
    let p = provider(&f);
    assert_eq!(p.module(), "meetings");
    assert_eq!(p.kinds(), ["meeting"]);
    assert_eq!(p.prefixes(), ["M"]);
    let set = docs(&f, id).await.expect("documents");
    assert_eq!(set.reference.to_string(), "M-1");
    assert_eq!(set.kind, "meeting");
    assert_eq!(of(&set, Part::Main).len(), 1);
    assert_eq!(of(&set, Part::Topic).len(), 2, "one per chapter");
    assert_eq!(of(&set, Part::Decision).len(), 1);
    let segments = of(&set, Part::Segment);
    assert!(!segments.is_empty());

    let topics: Vec<_> = of(&set, Part::Topic);
    assert_eq!(topics[0].title, "Pricing page");
    assert_eq!(topics[0].anchor, Some(Anchor::Topic { t_ms: 0 }));
    assert_eq!(topics[1].title, "Launch checklist");
    assert!(matches!(topics[1].anchor, Some(Anchor::Topic { t_ms }) if t_ms > 0));

    let decision = of(&set, Part::Decision)[0];
    assert_eq!(decision.title, "Ship the pricing page this week");
    assert!(matches!(decision.anchor, Some(Anchor::Decision { .. })));

    // Segments are windows over the transcript with a time anchor and a speaker.
    let first = segments[0];
    assert!(first.body.contains("pricing page"), "{}", first.body);
    match &first.anchor {
        Some(Anchor::Segment { t_ms, end_ms, .. }) => {
            assert_eq!(*t_ms, 0);
            assert!(end_ms > t_ms);
        }
        other => panic!("{other:?}"),
    }
    // Every document carries the organisation ACL of a standard meeting.
    for doc in &set.docs {
        assert_eq!(doc.acl.visibility, Visibility::Org);
        assert!(doc.acl.data_classes.is_empty());
        assert!(doc.occurred_at.is_some());
    }
}

#[tokio::test]
async fn the_main_document_holds_the_searchable_text_keywords_and_facets() {
    let (f, id) = processed().await;
    let set = docs(&f, id).await.unwrap();
    let main = of(&set, Part::Main)[0];
    assert_eq!(main.title, "Fictional growth sync");
    let body = main.body.to_lowercase();
    for want in [
        "ship the pricing page",       // Granola summary and the decision
        "update the launch checklist", // an action item
        "ben example",                 // a participant
        "cleo example",
    ] {
        assert!(body.contains(want), "missing {want:?} in {body}");
    }
    let keywords: Vec<String> = main.keywords.iter().map(|k| k.to_lowercase()).collect();
    for want in ["m-1", "ben@wrapt.example", "ada@wrapt.example"] {
        assert!(keywords.contains(&want.to_owned()), "{want}: {keywords:?}");
    }
    assert_eq!(main.facets["kind"], json!("internal"));
    assert_eq!(main.facets["category"], json!("team"));
    assert_eq!(main.facets["platform"], json!("unknown"));
    assert_eq!(main.facets["date"], json!("2026-10-20"));
    // A person is a flat flag facet: the index keeps no lists.
    let ben = format!("p_{}", &user(2).as_uuid().simple().to_string()[2..]);
    assert_eq!(main.facets[&ben], json!(true), "{:?}", main.facets);
    assert!(main.affinity.contains(&user(1).as_uuid()));
    // Facets are on every part so a filter keeps transcript hits.
    for doc in &set.docs {
        assert_eq!(doc.facets["kind"], json!("internal"));
        assert_eq!(doc.facets[&ben], json!(true));
    }
}

#[tokio::test]
async fn an_edited_summary_replaces_granolas_and_a_dismissed_decision_leaves_the_index() {
    let (f, id) = processed().await;
    let ada = f.session(ADA_N, Role::Member);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    f.svc
        .edit_summary(
            &ada,
            "M-1",
            wrapt_meetings_api::dto::PatchSummary {
                markdown: "Edited notes about the zeppelin rollout.".into(),
            },
            None,
        )
        .await
        .unwrap();
    let set = docs(&f, id).await.unwrap();
    let body = of(&set, Part::Main)[0].body.to_lowercase();
    assert!(body.contains("zeppelin"));
    assert!(!body.contains("the team agreed to ship the pricing page"));
    f.svc
        .dismiss_decision(&ada, "M-1", detail.decisions[0].id, None, None)
        .await
        .unwrap();
    let set = docs(&f, id).await.unwrap();
    assert!(of(&set, Part::Decision).is_empty());
}

#[tokio::test]
async fn a_private_meeting_restricts_every_document_to_the_participants_with_the_class() {
    let (f, id) = processed().await;
    f.svc
        .update_meeting(
            &f.session_with(ADA_N, Role::Member, &[DataClass::RecordingsPrivate]),
            "M-1",
            PatchMeeting {
                visibility: Some(wrapt_meetings_api::MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    let set = docs(&f, id).await.unwrap();
    assert!(set.docs.len() >= 4);
    let mut people = vec![user(1).as_uuid(), user(2).as_uuid(), user(3).as_uuid()];
    people.sort_unstable();
    for doc in &set.docs {
        assert_eq!(doc.acl.visibility, Visibility::Restricted);
        assert_eq!(doc.acl.principals, people);
        assert_eq!(doc.acl.data_classes, vec![DataClass::RecordingsPrivate]);
    }
}

#[tokio::test]
async fn a_meeting_without_imported_content_has_no_documents() {
    let f = Fx::new().await;
    // Only on the calendar.
    let calendar = f
        .calendar_meeting("Fictional planning", "2026-10-20T10:00:00Z")
        .await;
    assert!(docs(&f, calendar).await.is_none());
    // Imported, then skipped and purged.
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    let id = f.meeting_of_note("not_aaa").await;
    assert!(docs(&f, id).await.is_some());
    f.svc
        .skip(
            &f.session(ADA_N, Role::Member),
            "M-2",
            SkipRequest {
                reason: SkipReason::ManualSkip,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(docs(&f, id).await.is_none());
    // The list for a backfill names neither.
    let ids = provider(&f)
        .list_ids(&f.cx(), "meeting", None, 100)
        .await
        .unwrap();
    assert!(ids.is_empty(), "{ids:?}");
}

#[tokio::test]
async fn a_merged_or_purged_meeting_has_no_documents_and_list_ids_pages_the_rest() {
    let (f, id) = processed().await;
    let other = f
        .process(&NoteSpec::earlier("not_bbb", "evt-2"), growth_insights())
        .await;
    let p = provider(&f);
    let mut all = p.list_ids(&f.cx(), "meeting", None, 100).await.unwrap();
    all.sort_unstable();
    let mut want = vec![id, other];
    want.sort_unstable();
    assert_eq!(all, want);
    assert!(
        p.list_ids(&f.cx(), "note", None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    let first = p.list_ids(&f.cx(), "meeting", None, 1).await.unwrap();
    assert_eq!(first, vec![want[0]]);
    let next = p
        .list_ids(&f.cx(), "meeting", Some(want[0]), 1)
        .await
        .unwrap();
    assert_eq!(next, vec![want[1]]);

    sqlx::query("UPDATE meetings.meeting SET merged_into = $2 WHERE id = $1")
        .bind(other)
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(docs(&f, other).await.is_none());
    sqlx::query("UPDATE meetings.meeting SET merged_into = NULL, purged_at = now() WHERE id = $1")
        .bind(other)
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(docs(&f, other).await.is_none());
    assert_eq!(
        p.list_ids(&f.cx(), "meeting", None, 100).await.unwrap(),
        vec![id]
    );
}

async fn updated_events(f: &Fx) -> Vec<serde_json::Value> {
    f.outbox("meetings.meeting.updated").await
}

#[tokio::test]
async fn participants_changing_on_import_emit_updated() {
    let (f, _) = processed().await;
    let before = updated_events(&f).await.len();
    // The same transcript, one more attendee in the note.
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.attendees.push(PAT);
    spec.updated = "2026-10-20T12:00:00Z";
    f.put_and_sync(&spec).await;
    let events = updated_events(&f).await;
    assert_eq!(events.len(), before + 1, "{events:?}");
    assert!(
        events.last().unwrap()["fields"]
            .as_array()
            .unwrap()
            .contains(&json!("participants"))
    );
    // An import that changes nothing emits nothing.
    f.put_and_sync(&spec).await;
    assert_eq!(updated_events(&f).await.len(), before + 1);
}

#[tokio::test]
async fn a_primary_capture_change_emits_updated() {
    let (f, id) = processed().await;
    // Ben also took notes of the same event.
    let mut second = NoteSpec::growth("not_bbb", "evt-1");
    second.owner = BEN;
    second.created = "2026-10-20T10:05:00Z";
    f.put_and_sync(&second).await;
    let before = updated_events(&f).await.len();
    // Ada's note disappears from Granola: Ben's becomes the primary one.
    f.notes
        .set("not_aaa", super::support::notes::Answer::NotFound);
    f.emit_synced_at("not_aaa", super::support::notes::ts("2026-10-20T13:00:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    let events = updated_events(&f).await;
    assert_eq!(events.len(), before + 1, "{events:?}");
    assert!(
        events.last().unwrap()["fields"]
            .as_array()
            .unwrap()
            .contains(&json!("primary_capture"))
    );
    let _ = (ADA, id);
}

/// MTG-FR-89: a note removed from Granola whose content was kept still has its summary and
/// transcript in the search documents.
#[tokio::test]
async fn a_note_removed_from_granola_with_content_kept_keeps_its_summary_and_transcript_in_search()
{
    let (f, id) = processed().await;
    let before = docs(&f, id).await.unwrap();
    let lines = |set: &EntityDocs| set.docs.iter().filter(|d| d.part != Part::Main).count();
    assert!(lines(&before) > 0);
    sqlx::query("UPDATE meetings.capture SET status = 'removed', content_kept = true")
        .execute(f.test.admin())
        .await
        .unwrap();
    let set = docs(&f, id).await.unwrap();
    let body = of(&set, Part::Main)[0].body.to_lowercase();
    assert!(body.contains("ship the pricing page"), "{body}");
    assert_eq!(lines(&set), lines(&before));
    assert_eq!(set.docs.len(), before.docs.len());
}
