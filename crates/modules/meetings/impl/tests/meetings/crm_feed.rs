//! The CRM timeline feed and "Add to CRM" (CC3 plan D6, G3): one snapshot per fact,
//! private meetings, retries; the two custom methods and what the detail shows.

use std::time::Duration;

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_crm_api::{CrmError, MeetingFactKind, Relationship};
use wrapt_meetings::CRM_REMATCH_KIND;
use wrapt_meetings_api::dto::{AddToCrm, DismissCrmSuggestion, PatchMeeting};
use wrapt_meetings_api::{MeetingVisibility, MeetingsError};

use super::support::ai::{growth_insights, no_topics};
use super::support::crm::{company, matches};
use super::support::google::Cal;
use super::support::notes::{ADA, BEN, NoteSpec, PAT};
use super::support::{Fx, user};
use wrapt_crm_api::SuggestedDomain;

const FUT_START: &str = "2026-10-21T10:00:00Z";
const FUT_END: &str = "2026-10-21T10:30:00Z";
const PAST_START: &str = "2026-10-20T10:00:00Z";
const PAST_END: &str = "2026-10-20T10:30:00Z";

fn future(id: &str) -> Cal {
    Cal::new(id, FUT_START, FUT_END)
}

fn past(id: &str) -> Cal {
    Cal::new(id, PAST_START, PAST_END)
}

const NORTHWIND: (&str, &str, Option<Relationship>, u32) =
    ("C-1", "Northwind", Some(Relationship::Customer), 1);

fn customer_note(id: &'static str, event: &'static str) -> NoteSpec {
    let mut spec = NoteSpec::growth(id, event);
    spec.attendees = vec![ADA, BEN, PAT];
    spec.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1, PAT.1];
    spec
}

fn kinds(facts: &[wrapt_crm_api::MeetingFact]) -> Vec<MeetingFactKind> {
    facts.iter().map(|f| f.kind).collect()
}

async fn fact_version(f: &Fx, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT crm_fact_version FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

// ---- the feed ---------------------------------------------------------------------------------

#[tokio::test]
async fn feed_sends_held_summarized_updated_cancelled_with_monotonic_version() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));

    // A meeting known from the calendar: the live state is sent as it stands.
    f.cal(&past("evt1")).await;
    f.settle().await;
    let id = f.live_meetings().await[0];
    let facts = f.crm.facts();
    assert!(!facts.is_empty());
    assert!(
        facts.iter().all(|x| x.kind == MeetingFactKind::Scheduled),
        "{:?}",
        kinds(&facts)
    );
    assert_eq!(facts[0].meeting_ref, "M-1");
    assert_eq!(facts[0].meeting_id, id);
    assert_eq!(facts[0].company_refs, ["C-1"]);
    assert_eq!(facts[0].title.as_deref(), Some("Fictional customer call"));
    assert_eq!(facts[0].participants.len(), 1, "external participants only");
    assert!(!facts[0].private);
    let scheduled_version = facts.last().unwrap().version;

    // The calendar says it was held.
    let seen = facts.len();
    f.run_held().await;
    f.settle().await;
    let facts = f.crm.facts();
    let held = &facts[seen..];
    assert!(
        held.iter().all(|x| x.kind == MeetingFactKind::Held),
        "{:?}",
        kinds(held)
    );
    let held_version = held.last().unwrap().version;
    assert!(
        held_version > scheduled_version,
        "{held_version} > {scheduled_version}"
    );

    // A note arrives and is summarized.
    let seen = facts.len();
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&customer_note("not_aaa", "evt1")).await;
    f.settle().await;
    let facts = f.crm.facts();
    let summarized = &facts[seen..];
    assert!(!summarized.is_empty());
    assert!(
        summarized
            .iter()
            .all(|x| x.kind == MeetingFactKind::Summarized),
        "{:?}",
        kinds(summarized)
    );
    let last = summarized.last().unwrap();
    assert!(last.version > held_version);
    assert_eq!(
        last.summary_first_line.as_deref(),
        Some("The team agreed to ship the pricing page.")
    );

    // A later change (the owner renames the meeting) is sent with a newer version and the title.
    let seen = facts.len();
    let ada = f.session(1, Role::Member);
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            PatchMeeting {
                title: Some("Fictional renewal call".into()),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    f.settle().await;
    let facts = f.crm.facts();
    let renamed = facts[seen..].last().expect("a fact for the rename");
    assert_eq!(renamed.title.as_deref(), Some("Fictional renewal call"));
    assert!(renamed.version > last.version);
    // Versions never go down, whatever the order the facts were sent in.
    assert!(facts.windows(2).all(|w| w[0].version <= w[1].version));
    assert_eq!(renamed.version, fact_version(&f, id).await);

    // Cancellation, on a meeting that has not been held.
    let g = Fx::new().await;
    g.crm.answer(Ok(matches(&[NORTHWIND])));
    g.cal(&future("evt2")).await;
    g.settle().await;
    let seen = g.crm.facts().len();
    g.cal(&future("evt2").cancelled().updated("2026-10-20T09:00:00Z"))
        .await;
    g.settle().await;
    let facts = g.crm.facts();
    let cancelled = facts[seen..].last().expect("a fact for the cancellation");
    assert_eq!(cancelled.kind, MeetingFactKind::Cancelled);
    assert!(
        cancelled.company_refs.is_empty(),
        "a cancelled meeting names no company"
    );
    assert!(cancelled.version > facts[seen - 1].version);
}

#[tokio::test]
async fn feed_private_meeting_has_no_title_or_summary() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&customer_note("not_aaa", "evt1")).await;
    f.settle().await;
    let ada = f.session(1, Role::Member);
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    let seen = f.crm.facts().len();
    f.settle().await;
    let facts = f.crm.facts();
    let private = facts[seen..].last().expect("a fact after the change");
    assert!(private.private);
    assert_eq!(private.title, None);
    assert_eq!(private.summary_first_line, None);
    assert!(private.participants.is_empty());
    // Before it was private the same meeting carried them.
    assert!(
        facts[..seen]
            .iter()
            .any(|x| x.title.is_some() && !x.private)
    );
}

#[tokio::test]
async fn feed_skips_meetings_never_with_companies() {
    let f = Fx::new().await;
    // The CRM is off: no company, so the feed has nothing to say about the meeting.
    f.cal(&past("evt1")).await;
    f.run_held().await;
    f.settle().await;
    assert!(f.crm.facts().is_empty());
    // An internal meeting never has companies either.
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&NoteSpec::adhoc("not_bbb")).await;
    f.settle().await;
    assert!(f.crm.facts().is_empty());
}

#[tokio::test]
async fn feed_sends_cancelled_without_companies_on_delete() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1")).await;
    f.settle().await;
    let id = f.live_meetings().await[0];
    let seen = f.crm.facts().len();
    // G4 deletes a meeting and bumps the fact version in the same transaction; the event that
    // follows makes the consumer read the row.
    sqlx::query(
        "UPDATE meetings.meeting SET deleted_at = now(), crm_fact_version = crm_fact_version + 1 WHERE id = $1",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.emit_meeting_updated(id).await;
    f.settle().await;
    let facts = f.crm.facts();
    let gone = facts[seen..].last().expect("a fact for the deletion");
    assert_eq!(gone.kind, MeetingFactKind::Cancelled);
    assert!(gone.company_refs.is_empty());
    assert_eq!(gone.version, fact_version(&f, id).await);
}

#[tokio::test]
async fn feed_retries_unavailable() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1")).await;
    f.crm
        .feed_fails(vec![CrmError::Unavailable, CrmError::Unavailable]);
    f.drain_events().await;
    // The consumer backs off and tries again; the fact arrives after the CRM answered twice
    // with "unavailable".
    tokio::time::sleep(Duration::from_millis(3500)).await;
    f.drain_events().await;
    assert!(
        f.crm.feed_errors.lock().unwrap().is_empty(),
        "both failures were met"
    );
    let facts = f.crm.facts();
    assert!(!facts.is_empty(), "the fact was sent again");
    assert_eq!(facts[0].kind, MeetingFactKind::Scheduled);
}

/// The CRM plugin is off when the event comes: the fact is held (the event is deferred, not
/// consumed) and reaches the CRM once it is back.
#[tokio::test]
async fn feed_holds_the_fact_while_the_crm_is_unavailable() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt-held")).await;
    f.availability.set_crm(false);
    f.drain_events().await;
    assert!(f.crm.facts().is_empty(), "nothing was sent while it is off");
    f.availability.set_crm(true);
    f.drain_events().await;
    let facts = f.crm.facts();
    assert!(!facts.is_empty(), "the held fact was delivered");
    assert_eq!(facts[0].kind, MeetingFactKind::Scheduled);
}

/// The CRM kill switch is off (`Disabled` from the feed): the fact is held, not dropped.
#[tokio::test]
async fn feed_holds_the_fact_while_the_crm_kill_switch_is_off() {
    // A baseline without the failure: how many facts one calendar event yields.
    let base = Fx::new().await;
    base.crm.answer(Ok(matches(&[NORTHWIND])));
    base.cal(&future("evt-killed")).await;
    base.drain_events().await;
    let expected = base.crm.facts().len();
    assert!(expected > 0);

    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt-killed")).await;
    f.crm.feed_fails(vec![CrmError::Disabled]);
    // The drain offers a deferred event again, so the second offer finds the CRM on.
    f.drain_events().await;
    assert!(
        f.crm.feed_errors.lock().unwrap().is_empty(),
        "the failure was met"
    );
    let facts = f.crm.facts();
    assert_eq!(facts.len(), expected, "no fact was dropped");
    assert_eq!(facts[0].kind, MeetingFactKind::Scheduled);
}

#[tokio::test]
async fn backlogged_scheduled_event_after_held_sends_held_with_current_version() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    // The events of the meeting's creation and match wait in the log while it is held.
    f.cal(&past("evt1")).await;
    f.run_held().await;
    let id = f.live_meetings().await[0];
    assert!(f.crm.facts().is_empty(), "nothing was read yet");
    f.drain_events().await;
    let facts = f.crm.facts();
    assert!(!facts.is_empty());
    let current = fact_version(&f, id).await;
    for fact in &facts {
        assert_eq!(
            fact.kind,
            MeetingFactKind::Held,
            "every backlogged event reads the held state"
        );
        assert_eq!(fact.version, current, "and the version of that state");
    }
}

#[tokio::test]
async fn delayed_update_never_suppresses_cancellation() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1")).await;
    f.settle().await;
    let seen = f.crm.facts().len();
    // An edit, then a cancellation; the consumer reads both events afterwards.
    let ada = f.session(1, Role::Member);
    f.svc
        .update_meeting(
            &ada,
            "M-1",
            PatchMeeting {
                title: Some("Fictional renewal call".into()),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    // The organiser's copy is cancelled and resolved before the consumer reads anything.
    sqlx::query("UPDATE meetings.calendar_event SET status = 'cancelled' WHERE event_id = 'evt1'")
        .execute(f.test.admin())
        .await
        .unwrap();
    wrapt_meetings::calendar::resolve_event_now(&f.deps, &f.cx(), user(1).as_uuid(), "evt1")
        .await
        .unwrap();
    f.drain_events().await;
    let facts = f.crm.facts();
    let batch = &facts[seen..];
    assert!(!batch.is_empty());
    for fact in batch {
        assert_eq!(
            fact.kind,
            MeetingFactKind::Cancelled,
            "the stale edit cannot revive it"
        );
    }
}

#[tokio::test]
async fn late_match_after_held_sends_held_with_companies() {
    let f = Fx::new().await;
    // The CRM is off while the meeting is created and held.
    f.cal(&past("evt1")).await;
    f.run_held().await;
    f.settle().await;
    assert!(f.crm.facts().is_empty());
    // The CRM comes on; the first match succeeds after the meeting was held.
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.enqueue(CRM_REMATCH_KIND, json!({})).await;
    f.settle().await;
    let facts = f.crm.facts();
    let last = facts.last().expect("a fact once the company is known");
    assert_eq!(last.kind, MeetingFactKind::Held);
    assert_eq!(last.company_refs, ["C-1"]);
    assert!(facts.iter().all(|x| x.kind != MeetingFactKind::Scheduled));
}

// ---- Add to CRM --------------------------------------------------------------------------------

async fn suggested() -> Fx {
    let f = Fx::new().await;
    let mut answer = matches(&[]);
    answer.suggestions = vec![SuggestedDomain {
        domain: "northwind.example".into(),
        derived_name: "Northwind".into(),
    }];
    f.crm.answer(Ok(answer));
    f.cal(&future("evt1")).await;
    f
}

#[tokio::test]
async fn add_to_crm_calls_add_suggestion_as_user_then_rematches() {
    let f = suggested().await;
    let ada = f.session(1, Role::Member);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.crm_suggestions.len(), 1);
    assert!(detail.capabilities.can_decide_crm, "the owner may decide");
    let asked = f.crm.requests().len();

    f.svc
        .add_to_crm(
            &ada,
            "M-1",
            AddToCrm {
                domain: "northwind.example".into(),
                name: Some("Northwind Traders".into()),
            },
        )
        .await
        .unwrap();
    {
        let added = f.crm.added.lock().unwrap();
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, "northwind.example");
        assert_eq!(added[0].1.name.as_deref(), Some("Northwind Traders"));
        assert_eq!(added[0].2, user(1), "as the caller, not as the system");
    }
    // The meeting is matched again, now that the company exists.
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.drain_jobs_now().await;
    assert_eq!(f.crm.requests().len(), asked + 1);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.companies.len(), 1);
    assert!(detail.crm_suggestions.is_empty());
}

#[tokio::test]
async fn dismiss_calls_ignore_suggestion() {
    let f = suggested().await;
    let ada = f.session(1, Role::Member);
    let asked = f.crm.requests().len();
    f.svc
        .dismiss_crm_suggestion(
            &ada,
            "M-1",
            DismissCrmSuggestion {
                domain: "northwind.example".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.crm.ignored.lock().unwrap().clone(),
        vec![("northwind.example".to_owned(), user(1))]
    );
    f.crm.answer(Ok(matches(&[])));
    f.drain_jobs_now().await;
    assert_eq!(f.crm.requests().len(), asked + 1, "matched again");
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert!(detail.crm_suggestions.is_empty());
}

#[tokio::test]
async fn crm_forbidden_maps_to_403() {
    let f = suggested().await;
    *f.crm.decide_error.lock().unwrap() = Some(CrmError::Forbidden);
    let ada = f.session(1, Role::Member);
    let add = f
        .svc
        .add_to_crm(
            &ada,
            "M-1",
            AddToCrm {
                domain: "northwind.example".into(),
                name: None,
            },
        )
        .await;
    assert!(matches!(add, Err(MeetingsError::Forbidden)), "{add:?}");
    let dismiss = f
        .svc
        .dismiss_crm_suggestion(
            &ada,
            "M-1",
            DismissCrmSuggestion {
                domain: "northwind.example".into(),
            },
        )
        .await;
    assert!(
        matches!(dismiss, Err(MeetingsError::Forbidden)),
        "{dismiss:?}"
    );
    // A domain the meeting was not offered is refused before the CRM is asked.
    *f.crm.decide_error.lock().unwrap() = None;
    let other = f
        .svc
        .add_to_crm(
            &ada,
            "M-1",
            AddToCrm {
                domain: "fabrikam.example".into(),
                name: None,
            },
        )
        .await;
    assert!(
        matches!(other, Err(MeetingsError::Conflict(_))),
        "{other:?}"
    );
    assert!(f.crm.added.lock().unwrap().is_empty());
}

#[tokio::test]
async fn detail_shows_suggestions_companies_and_person_names_not_ids() {
    let f = Fx::new().await;
    let mut answer = matches(&[NORTHWIND]);
    answer.persons = vec![company("P-7", "Pat Northwind")];
    answer.suggestions = vec![SuggestedDomain {
        domain: "contoso.example".into(),
        derived_name: "Contoso".into(),
    }];
    f.crm.answer(Ok(answer));
    f.crm
        .person("pat@northwind.example", "P-7", "Pat Northwind");
    f.cal(&future("evt1")).await;
    let ben = f.session(2, Role::Member);
    let detail = f.svc.get(&ben, "M-1").await.unwrap();
    assert_eq!(detail.crm_suggestions[0].domain, "contoso.example");
    assert_eq!(detail.crm_suggestions[0].derived_name, "Contoso");
    assert!(
        !detail.capabilities.can_decide_crm,
        "Ben is not the meeting owner"
    );
    let json = serde_json::to_value(&detail).unwrap();
    assert_eq!(json["companies"][0]["ref"], "C-1");
    assert_eq!(json["companies"][0]["name"], "Northwind");
    assert_eq!(json["companies"][0]["relationship"], "customer");
    assert_eq!(json["companies"][0]["primary"], true);
    let pat = json["people"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["email"] == "pat@northwind.example")
        .unwrap();
    assert_eq!(
        pat["person"],
        json!({"ref": "P-7", "name": "Pat Northwind"})
    );
    // No uuid of a company or a CRM person leaks.
    let text = json.to_string();
    let row = f.meeting(detail.row.id).await;
    let _ = row.get::<i64, _>("number");
    let company_ids: Vec<Option<Uuid>> =
        sqlx::query_scalar("SELECT company_id FROM meetings.meeting_company")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    for id in company_ids.into_iter().flatten() {
        assert!(!text.contains(&id.to_string()), "a company id leaked");
    }
}

/// Deciding a suggestion is a write in the meeting's project: an archived
/// project is `409 project.archived` and a non-member gets not found, before the CRM is called.
#[tokio::test]
async fn add_to_crm_and_dismiss_follow_the_projects_write_rules() {
    use super::project_reads::{member, project};
    let f = suggested().await;
    let old = project(&f, "old", true).await;
    let other = project(&f, "other", false).await;
    sqlx::query("UPDATE meetings.meeting SET project_id = $1")
        .bind(old)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.projects.isolation(true);
    let add = || AddToCrm {
        domain: "northwind.example".into(),
        name: None,
    };
    let drop = || DismissCrmSuggestion {
        domain: "northwind.example".into(),
    };
    let ada = member(&f, 1, &[old]);
    assert_eq!(
        f.svc.add_to_crm(&ada, "M-1", add()).await.unwrap_err(),
        MeetingsError::ProjectArchived
    );
    assert_eq!(
        f.svc
            .dismiss_crm_suggestion(&ada, "M-1", drop())
            .await
            .unwrap_err(),
        MeetingsError::ProjectArchived
    );
    let stranger = member(&f, 1, &[other]);
    assert_eq!(
        f.svc.add_to_crm(&stranger, "M-1", add()).await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(
        f.svc
            .dismiss_crm_suggestion(&stranger, "M-1", drop())
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    assert!(f.crm.added.lock().unwrap().is_empty());
    assert!(f.crm.ignored.lock().unwrap().is_empty());
}
