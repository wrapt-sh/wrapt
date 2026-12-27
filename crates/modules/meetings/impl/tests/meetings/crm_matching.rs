//! CRM matching (CC3 plan D6, G3): the match job, its inputs and generations, the
//! stored result, re-matching on domain changes and the sweeps. Synthetic people at `.example`.

use futures_util::FutureExt;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_crm_api::{CrmError, Relationship};
use wrapt_meetings::{CRM_MATCH_KIND, CRM_REMATCH_KIND, CRM_SWEEP_KIND};
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::dto::PatchMeeting;
use wrapt_search_api::Part;

use super::support::crm::{matches, matches_with_persons};
use super::support::google::Cal;
use super::support::notes::{ADA, BEN, NoteSpec, PAT};
use super::support::{Fx, user};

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

async fn one(f: &Fx, sql: &str, id: Uuid) -> String {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn crm_state(f: &Fx, id: Uuid) -> String {
    one(
        f,
        "SELECT crm_state FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await
}

async fn category(f: &Fx, id: Uuid) -> String {
    one(f, "SELECT category FROM meetings.meeting WHERE id = $1", id).await
}

async fn companies(f: &Fx, id: Uuid) -> Vec<(String, String, Option<String>, bool)> {
    sqlx::query_as(
        "SELECT company_ref, company_name, relationship, is_primary \
         FROM meetings.meeting_company WHERE meeting_id = $1 ORDER BY is_primary DESC, company_ref",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

fn northwind_attendees(extra: &[&'static str]) -> Vec<(&'static str, &'static str)> {
    let mut a = vec![
        ("ada@wrapt.example", "accepted"),
        ("ben@wrapt.example", "needsAction"),
        ("pat@northwind.example", "accepted"),
    ];
    a.extend(extra.iter().map(|e| (*e, "accepted")));
    a
}

#[tokio::test]
async fn match_job_enqueued_on_create_participant_change_visibility_change_and_merge() {
    let f = Fx::new().await;
    // Creation.
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        f.crm.requests().len(),
        1,
        "matched when the meeting was created"
    );

    // A participant change.
    f.cal(
        &future("evt1")
            .with_attendees(northwind_attendees(&["quinn@northwind.example"]))
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    assert_eq!(
        f.crm.requests().len(),
        2,
        "matched again for the new participant"
    );
    // The same participants again change nothing: no new match.
    f.cal(
        &future("evt1")
            .with_attendees(northwind_attendees(&["quinn@northwind.example"]))
            .updated("2026-10-20T09:30:00Z"),
    )
    .await;
    assert_eq!(
        f.crm.requests().len(),
        2,
        "an unchanged input is not matched again"
    );

    // A visibility change, by the owner.
    let ada = f.session(1, Role::Member);
    let key = format!("M-{}", f.meeting(id).await.get::<i64, _>("number"));
    f.svc
        .update_meeting(
            &ada,
            &key,
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    f.drain_jobs_now().await;
    assert_eq!(
        f.crm.requests().len(),
        3,
        "matched again when the meeting became private"
    );
    assert!(f.crm.requests()[2].flags.private);

    // A merge: two notes made two meetings; the calendar shows they are one.
    let g = Fx::new().await;
    g.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = BEN;
    ben.created = "2026-10-20T09:59:00Z";
    g.put_and_sync(&ben).await;
    let before = g.crm.requests().len();
    g.cal(&past("evt-e1")).await;
    g.cal(&past("evt-e2").by(2)).await;
    assert_eq!(
        g.live_meetings().await.len(),
        1,
        "the two meetings were merged"
    );
    assert!(
        g.crm.requests().len() > before,
        "the survivor was matched after the merge"
    );
}

#[tokio::test]
async fn external_participants_only_and_flags_private_recruiting() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    let first = f.crm.requests();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].meeting_ref, "M-1");
    let emails: Vec<&str> = first[0]
        .participants
        .iter()
        .map(|p| p.email.as_str())
        .collect();
    assert_eq!(
        emails,
        ["pat@northwind.example"],
        "internal people are never sent"
    );
    assert_eq!(
        first[0].owner_id,
        user(1),
        "suggestions go to the meeting owner"
    );
    assert!(!first[0].flags.private && !first[0].flags.recruiting);

    // A recruiting meeting: the category says so; a domain event asks for a fresh match.
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    let requests = f.crm.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].flags.recruiting && !requests[1].flags.private);
    assert_eq!(category(&f, id).await, "candidate", "candidate is kept");
}

#[tokio::test]
async fn match_stores_companies_persons_names_and_primary() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches_with_persons(
        &[("P-7", "Pat Northwind")],
        &[
            ("C-2", "Contoso", Some(Relationship::Partner), 1),
            ("C-1", "Northwind", Some(Relationship::Customer), 2),
        ],
    )));
    f.crm
        .person("pat@northwind.example", "P-7", "Pat Northwind");
    // The CRM names Northwind primary though it listed Contoso first.
    let mut answer = matches_with_persons(
        &[("P-7", "Pat Northwind")],
        &[
            ("C-2", "Contoso", Some(Relationship::Partner), 1),
            ("C-1", "Northwind", Some(Relationship::Customer), 2),
        ],
    );
    answer.primary_company = Some(super::support::crm::company("C-1", "Northwind"));
    f.crm.answer(Ok(answer));
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];

    let rows = companies(&f, id).await;
    assert_eq!(
        rows,
        vec![
            (
                "C-1".into(),
                "Northwind".into(),
                Some("customer".into()),
                true
            ),
            (
                "C-2".into(),
                "Contoso".into(),
                Some("partner".into()),
                false
            ),
        ],
        "primary first"
    );
    let ids: Vec<Option<Uuid>> = sqlx::query_scalar(
        "SELECT company_id FROM meetings.meeting_company WHERE meeting_id = $1 ORDER BY company_ref",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(ids.len(), 2, "rows exist for both companies");
    let people: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT email, person_ref, person_name FROM meetings.participant \
         WHERE meeting_id = $1 AND NOT internal ORDER BY email",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        people,
        vec![(
            "pat@northwind.example".into(),
            Some("P-7".into()),
            Some("Pat Northwind".into())
        )]
    );
    // Internal people are never given a CRM person.
    let internal: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.participant WHERE meeting_id = $1 AND internal AND person_ref IS NOT NULL",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(internal, 0);
    assert_eq!(crm_state(&f, id).await, "matched");

    // The detail and the list show names and keys, never ids.
    let ada = f.session(1, Role::Member);
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.companies.len(), 2);
    assert!(detail.companies[0].primary && detail.companies[0].name == "Northwind");
    assert_eq!(detail.row.companies, ["Northwind", "Contoso"]);
    let pat = detail
        .people
        .iter()
        .find(|p| p.email.as_deref() == Some("pat@northwind.example"))
        .unwrap();
    let person = pat.person.as_ref().expect("the matched person");
    assert_eq!(
        (person.reference.as_str(), person.name.as_str()),
        ("P-7", "Pat Northwind")
    );
    let listed = f
        .svc
        .list(
            &ada,
            wrapt_meetings_api::dto::ListMeetings {
                when: Some(wrapt_meetings_api::WhenFilter::Upcoming),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.items[0].companies, ["Northwind", "Contoso"]);
}

#[tokio::test]
async fn external_category_from_primary_relationship_else_unknown_candidate_kept() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_eq!(category(&f, id).await, "customer");

    // The primary company changes relationship; the next match follows.
    f.crm.answer(Ok(matches(&[(
        "C-1",
        "Northwind",
        Some(Relationship::Investor),
        1,
    )])));
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(category(&f, id).await, "investor");

    // A company without a relationship, or no company at all: unknown.
    f.crm.answer(Ok(matches(&[("C-1", "Northwind", None, 1)])));
    f.emit_crm_domain(false, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(category(&f, id).await, "unknown");

    // Candidate is kept whatever the CRM says.
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(category(&f, id).await, "candidate");
}

#[tokio::test]
async fn a_calendar_resync_keeps_the_category_the_crm_gave() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_eq!(category(&f, id).await, "customer");
    f.cal(
        &future("evt1")
            .titled("Fictional renewal call")
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    assert_eq!(category(&f, id).await, "customer");
}

#[tokio::test]
async fn crm_disabled_marks_state_and_daily_rematch_retries() {
    let f = Fx::new().await;
    // The default fake answers `Disabled`, as the CRM does while `crm.enabled` is off.
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_eq!(crm_state(&f, id).await, "disabled");
    assert!(companies(&f, id).await.is_empty());
    assert_eq!(category(&f, id).await, "unknown");
    let calls = f.crm.requests().len();
    // Nothing retries on its own.
    f.drain_jobs_now().await;
    assert_eq!(f.crm.requests().len(), calls);

    // The CRM is switched on; the daily job retries the meeting.
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.enqueue(CRM_REMATCH_KIND, json!({})).await;
    f.drain_jobs_now().await;
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(companies(&f, id).await.len(), 1);
    assert_eq!(category(&f, id).await, "customer");
}

#[tokio::test]
async fn the_daily_rematch_ignores_meetings_older_than_ninety_days() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_eq!(crm_state(&f, id).await, "disabled");
    sqlx::query(
        "UPDATE meetings.meeting SET scheduled_start = '2026-05-01T10:00:00Z', created_at = '2026-05-01T10:00:00Z' WHERE id = $1",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.enqueue(CRM_REMATCH_KIND, json!({})).await;
    f.drain_jobs_now().await;
    assert_eq!(crm_state(&f, id).await, "disabled");
}

#[tokio::test]
async fn unavailable_retries() {
    let f = Fx::new().await;
    f.crm.answer(Err(CrmError::Unavailable));
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert!(companies(&f, id).await.is_empty());
    let jobs = f.jobs_of(CRM_MATCH_KIND).await;
    assert_eq!(jobs.len(), 1);
    assert_ne!(
        format!("{:?}", jobs[0].state),
        "Succeeded",
        "a match the CRM could not serve stays queued for a retry"
    );
    // The CRM recovers; the retry (the clock moves past the backoff) stores the result.
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.drain_jobs().await;
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(companies(&f, id).await.len(), 1);
}

#[tokio::test]
async fn a_conflict_between_concurrent_matches_retries() {
    // Two meetings that name the same new person are matched at the same time: the loser of the
    // race meets the winner's row, and asking again finds it.
    let f = Fx::new().await;
    f.crm.answer(Err(CrmError::Conflict {
        existing: Some("P-7".into()),
    }));
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    assert_ne!(
        crm_state(&f, id).await,
        "failed",
        "a conflict is not a refusal"
    );
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.drain_jobs().await;
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(companies(&f, id).await.len(), 1);
}

#[tokio::test]
async fn match_change_emits_updated_crm_and_company_facet() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.attendees = vec![ADA, BEN, PAT];
    spec.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1, PAT.1];
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.script_run(
        super::support::ai::growth_insights(),
        super::support::ai::no_topics(),
    );
    f.put_and_sync(&spec).await;
    let id = f.meeting_of_note("not_aaa").await;
    let updated = f.outbox("meetings.meeting.updated").await;
    assert!(
        updated.iter().any(|p| p["fields"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "crm"))),
        "{updated:?}"
    );
    // Search follows with a company facet.
    let provider = wrapt_meetings::search_provider(f.test.db().clone());
    let docs = provider
        .documents(&f.cx(), id)
        .await
        .unwrap()
        .expect("documents");
    let main = docs.docs.iter().find(|d| d.part == Part::Main).unwrap();
    assert_eq!(
        main.facets[&wrapt_meetings::company_facet("C-1")],
        json!(true)
    );
    assert_eq!(main.facets["category"], json!("customer"));

    // A second, identical answer changes nothing: no new event.
    let before = f.outbox("meetings.meeting.updated").await.len();
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(f.outbox("meetings.meeting.updated").await.len(), before);
}

#[tokio::test]
async fn domain_added_and_removed_rematch_only_meetings_on_that_domain() {
    let f = Fx::new().await;
    // One meeting with Pat at northwind.example, one with a guest at fabrikam.example.
    f.cal(&future("evt-nw")).await;
    f.cal(
        &Cal::new("evt-fab", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z")
            .meet("fab-defg-hij")
            .with_attendees(vec![
                ("ada@wrapt.example", "accepted"),
                ("gus@fabrikam.example", "accepted"),
            ]),
    )
    .await;
    f.cal(
        &Cal::new("evt-sub", "2026-10-23T10:00:00Z", "2026-10-23T10:30:00Z")
            .meet("sub-defg-hij")
            .with_attendees(vec![
                ("ada@wrapt.example", "accepted"),
                ("sam@eu.northwind.example", "accepted"),
            ]),
    )
    .await;
    assert_eq!(f.live_meetings().await.len(), 3);
    let base = f.crm.requests().len();

    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    let asked: Vec<String> = f.crm.requests()[base..]
        .iter()
        .flat_map(|r| r.participants.iter().map(|p| p.email.clone()))
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked.contains(&"pat@northwind.example".to_owned()));
    assert!(
        asked.contains(&"sam@eu.northwind.example".to_owned()),
        "a subdomain is on the domain"
    );
    assert!(!asked.iter().any(|e| e.contains("fabrikam")));

    let base = f.crm.requests().len();
    f.emit_crm_domain(false, "fabrikam.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    let asked: Vec<String> = f.crm.requests()[base..]
        .iter()
        .flat_map(|r| r.participants.iter().map(|p| p.email.clone()))
        .collect();
    assert_eq!(asked, ["gus@fabrikam.example"]);

    // A new company announces its domains in `created`, not in `domain_added`.
    let base = f.crm.requests().len();
    f.emit_crm_created(&["fabrikam.example"]).await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    let asked: Vec<String> = f.crm.requests()[base..]
        .iter()
        .flat_map(|r| r.participants.iter().map(|p| p.email.clone()))
        .collect();
    assert_eq!(asked, ["gus@fabrikam.example"]);
}

#[tokio::test]
async fn participant_change_during_crm_call_discards_stale_result_and_rematches() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    // While the CRM is asked, a new external participant arrives (the resolver runs for the
    // calendar's update).
    let (deps, pool) = (f.deps.clone(), f.test.admin().clone());
    let cx = f.cx();
    f.crm.during_match(move || {
        async move {
            sqlx::query(
                "UPDATE meetings.calendar_event SET attendees = attendees || \
                 '[{\"email\": \"quinn@northwind.example\", \"response_status\": \"accepted\"}]'::jsonb \
                 WHERE event_id = 'evt1'",
            )
            .execute(&pool)
            .await
            .unwrap();
            wrapt_meetings::calendar::resolve_event_now(&deps, &cx, user(1).as_uuid(), "evt1")
                .await
                .unwrap();
        }
        .boxed()
    });
    // Re-ask for the meeting: the domain event starts a new run that the hook interrupts.
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert!(
        companies(&f, id).await.is_empty(),
        "the result for the old participants was discarded"
    );
    assert_eq!(
        crm_state(&f, id).await,
        "disabled",
        "nothing was stored yet"
    );
    // The snoozed run matches the new input.
    f.drain_jobs().await;
    assert_eq!(companies(&f, id).await.len(), 1);
    let last = f.crm.requests().pop().unwrap();
    let emails: Vec<String> = last.participants.into_iter().map(|p| p.email).collect();
    assert_eq!(emails, ["pat@northwind.example", "quinn@northwind.example"]);
    let (generation, matched): (i64, i64) =
        sqlx::query_as("SELECT crm_input_gen, crm_matched_gen FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(generation, matched, "the latest input was matched");
}

#[tokio::test]
async fn privacy_change_during_crm_call_discards_stale_result() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    let (svc, ada) = (f.svc.clone(), f.session(1, Role::Member));
    f.crm.during_match(move || {
        async move {
            svc.update_meeting(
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
        }
        .boxed()
    });
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert!(
        companies(&f, id).await.is_empty(),
        "the company of a meeting that became private was discarded"
    );
    // The next run asks with the private flag, and the CRM (which skips private meetings) has no
    // company to give.
    f.crm.answer(Ok(matches(&[])));
    f.drain_jobs().await;
    let last = f.crm.requests().pop().unwrap();
    assert!(last.flags.private);
    assert!(companies(&f, id).await.is_empty());
}

#[tokio::test]
async fn crm_inputs_and_generation_come_from_one_snapshot() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    // The meeting turns private (flags change and the generation advances, in one transaction)
    // right after the job read the meeting row and before it reads the generation.
    let (svc, ada) = (f.svc.clone(), f.session(1, Role::Member));
    wrapt_meetings::crm::hooks::after_meeting_read(id, move || {
        async move {
            svc.update_meeting(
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
        }
        .boxed()
    });
    f.emit_crm_domain(true, "northwind.example").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert!(
        companies(&f, id).await.is_empty(),
        "a match computed from the old flags is not stored for the new generation"
    );
    let (generation, matched): (i64, i64) =
        sqlx::query_as("SELECT crm_input_gen, crm_matched_gen FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(
        matched < generation,
        "the new generation is still unmatched"
    );
    // The re-run asks with the private flag.
    f.crm.answer(Ok(matches(&[])));
    f.drain_jobs().await;
    assert!(f.crm.requests().pop().unwrap().flags.private);
}

#[tokio::test]
async fn sweep_enqueues_meetings_with_unmatched_input_gen() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    // A change whose job was lost: the generation moved on, nothing was queued.
    sqlx::query("UPDATE meetings.meeting SET crm_input_gen = crm_input_gen + 1 WHERE id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.drain_jobs_now().await;
    assert!(companies(&f, id).await.is_empty(), "no job, no match");
    f.enqueue(CRM_SWEEP_KIND, json!({})).await;
    f.drain_jobs_now().await;
    assert_eq!(companies(&f, id).await.len(), 1);
    let row = f.meeting(id).await;
    assert_eq!(
        row.get::<i64, _>("crm_input_gen"),
        row.get::<i64, _>("crm_matched_gen")
    );
}
