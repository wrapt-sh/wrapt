//! Series settings, rules and REST through the service (CC3 G5, plan D8 and D12): who may change
//! what, what a change re-queues, which series and occurrences a reader sees, and the series on
//! the meeting rows. Synthetic events, fictional people at `.example`.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::{ListMeetings, ListSeries, PatchSeries};
use wrapt_meetings_api::{DecisionReason, MeetingsError, RecordDecision, SeriesImportMode};

use super::support::google::Cal;
use super::support::notes::{NoteSpec, ts};
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const CLEO: u128 = 3;
const DEV: u128 = 4;

const TEAM: [(&str, &str); 3] = [
    ("ada@wrapt.example", "accepted"),
    ("ben@wrapt.example", "accepted"),
    ("cleo@wrapt.example", "accepted"),
];

/// One occurrence of the weekly series `uid-m`, with `attendees`.
fn occurrence(n: u32, day: u32, attendees: &[(&'static str, &'static str)]) -> Cal {
    let start = format!("2026-10-{day:02}T10:00:00Z");
    let end = format!("2026-10-{day:02}T10:30:00Z");
    Cal::new(&format!("evt-m_{n}"), &start, &end)
        .ical("uid-m")
        .instance_of("evt-m", &start)
        .titled("Weekly growth")
        .with_attendees(attendees.to_vec())
}

/// The series with `occurrences`; returns its id.
async fn series_with(f: &Fx, occurrences: Vec<Cal>) -> Uuid {
    f.google.set_instances(
        "evt-m",
        occurrences
            .iter()
            .map(super::support::google::Cal::event)
            .collect(),
    );
    f.cal(
        &Cal::new("evt-m", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-m")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    f.drain_jobs().await;
    sqlx::query_scalar("SELECT id FROM meetings.series WHERE ical_uid = 'uid-m'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// An internal weekly series: 19 and 20 October (past) and 21 and 28 October (future).
async fn internal_series(f: &Fx) -> Uuid {
    series_with(
        f,
        vec![
            occurrence(1, 19, &TEAM),
            occurrence(2, 20, &TEAM),
            occurrence(3, 21, &TEAM),
            occurrence(4, 28, &TEAM),
        ],
    )
    .await
}

fn patch(mode: Option<SeriesImportMode>, one: Option<bool>, auto: Option<bool>) -> PatchSeries {
    PatchSeries {
        import_mode: mode,
        one_on_one_standard: one,
        auto_create_tasks: auto,
    }
}

async fn update(
    f: &Fx,
    who: u128,
    role: Role,
    id: Uuid,
    p: PatchSeries,
) -> Result<wrapt_meetings_api::dto::SeriesDetail, MeetingsError> {
    f.svc
        .update_series(&f.session(who, role), id, p, None)
        .await
}

async fn decision_of(f: &Fx, event: &str) -> (String, Option<String>) {
    let id = f.meeting_for_event(event).await.unwrap();
    let r = f.meeting(id).await;
    (r.get("record_decision"), r.get("decision_reason"))
}

#[tokio::test]
async fn series_settings_permissions_organiser_admin_attendee_stricter_only() {
    let f = Fx::new().await;
    let id = internal_series(&f).await;
    let member = Role::Member;

    // The organiser changes the import mode and the one-to-one exception.
    let changed = update(
        &f,
        ADA,
        member,
        id,
        patch(Some(SeriesImportMode::Private), Some(true), None),
    )
    .await
    .unwrap();
    assert_eq!(changed.row.settings.import_mode, SeriesImportMode::Private);
    assert!(changed.row.settings.one_on_one_standard);
    assert!(changed.row.can_edit);

    // An internal attendee may only make the import stricter.
    let attendee = update(
        &f,
        BEN,
        member,
        id,
        patch(Some(SeriesImportMode::Skip), None, None),
    )
    .await
    .unwrap();
    assert_eq!(attendee.row.settings.import_mode, SeriesImportMode::Skip);
    assert!(!attendee.row.can_edit && attendee.row.can_restrict);
    for refused in [
        patch(Some(SeriesImportMode::Private), None, None),
        patch(Some(SeriesImportMode::Default), None, None),
        patch(None, Some(false), None),
        patch(None, None, Some(true)),
    ] {
        assert_eq!(
            update(&f, BEN, member, id, refused.clone())
                .await
                .unwrap_err(),
            MeetingsError::Forbidden,
            "{refused:?}"
        );
    }
    // Saying what is already so is not a change.
    assert!(
        update(
            &f,
            BEN,
            member,
            id,
            patch(Some(SeriesImportMode::Skip), None, None)
        )
        .await
        .is_ok()
    );

    // An admin may change anything but the organiser's auto-create switch.
    let admin = update(
        &f,
        CLEO,
        Role::Admin,
        id,
        patch(Some(SeriesImportMode::Default), Some(false), None),
    )
    .await
    .unwrap();
    assert_eq!(admin.row.settings.import_mode, SeriesImportMode::Default);
    assert!(!admin.row.settings.one_on_one_standard);
    assert!(admin.row.can_edit);
    assert_eq!(
        update(&f, CLEO, Role::Admin, id, patch(None, None, Some(true)))
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );

    // Someone who sees no occurrence finds no series.
    assert_eq!(
        update(
            &f,
            DEV,
            member,
            id,
            patch(Some(SeriesImportMode::Skip), None, None)
        )
        .await
        .unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(
        update(
            &f,
            ADA,
            member,
            Uuid::now_v7(),
            patch(None, Some(true), None)
        )
        .await
        .unwrap_err(),
        MeetingsError::NotFound
    );

    // An agent writes nothing; an empty patch is invalid.
    assert_eq!(
        f.svc
            .update_series(
                &f.agent(ADA, &["meetings:write"], &[]),
                id,
                patch(Some(SeriesImportMode::Skip), None, None),
                None,
            )
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    assert!(matches!(
        update(&f, ADA, member, id, patch(None, None, None)).await,
        Err(MeetingsError::Invalid(_))
    ));
}

#[tokio::test]
async fn series_update_checks_the_expected_version_and_bumps_it_once_per_change() {
    let f = Fx::new().await;
    let id = internal_series(&f).await;
    let cx = f.session(ADA, Role::Member);
    let first = f.svc.get_series(&cx, id).await.unwrap().row.version;
    let second = f
        .svc
        .update_series(&cx, id, patch(None, Some(true), None), Some(first))
        .await
        .unwrap()
        .row
        .version;
    assert!(second > first);
    assert_eq!(
        f.svc
            .update_series(&cx, id, patch(None, Some(false), None), Some(first))
            .await
            .unwrap_err(),
        MeetingsError::VersionConflict { current: second }
    );
    // A patch that changes nothing keeps the version.
    let same = f
        .svc
        .update_series(&cx, id, patch(None, Some(true), None), Some(second))
        .await
        .unwrap()
        .row
        .version;
    assert_eq!(same, second);
    let _: Version = same;
}

#[tokio::test]
async fn auto_create_only_organiser_and_internal_series() {
    let f = Fx::new().await;
    let id = internal_series(&f).await;
    let on = update(&f, ADA, Role::Member, id, patch(None, None, Some(true)))
        .await
        .unwrap();
    assert!(on.row.settings.auto_create_tasks);
    // Not the admin, not an attendee.
    for (who, role) in [(CLEO, Role::Admin), (BEN, Role::Member)] {
        assert_eq!(
            update(&f, who, role, id, patch(None, None, Some(false)))
                .await
                .unwrap_err(),
            MeetingsError::Forbidden
        );
    }
    let off = update(&f, ADA, Role::Member, id, patch(None, None, Some(false)))
        .await
        .unwrap();
    assert!(!off.row.settings.auto_create_tasks);

    // A series with an external occurrence cannot create tasks on its own.
    let g = Fx::new().await;
    let ext = series_with(
        &g,
        vec![occurrence(
            1,
            21,
            &[
                ("ada@wrapt.example", "accepted"),
                ("pat@northwind.example", "accepted"),
            ],
        )],
    )
    .await;
    assert!(matches!(
        update(&g, ADA, Role::Member, ext, patch(None, None, Some(true))).await,
        Err(MeetingsError::Invalid(_))
    ));
    // The other settings are still the organiser's to change.
    let ok = update(
        &g,
        ADA,
        Role::Member,
        ext,
        patch(Some(SeriesImportMode::Private), None, Some(false)),
    )
    .await
    .unwrap();
    assert_eq!(ok.row.settings.import_mode, SeriesImportMode::Private);
}

#[tokio::test]
async fn series_change_requeues_future_and_unimported_occurrences_only() {
    let f = Fx::new().await;
    let id = internal_series(&f).await;
    // 20 October has its notes; 19, 21 and 28 October have none.
    f.process(
        &NoteSpec::growth("not_aaa", "evt-m_2"),
        super::support::ai::growth_insights(),
    )
    .await;
    assert_eq!(decision_of(&f, "evt-m_2").await, ("import".into(), None));

    update(
        &f,
        ADA,
        Role::Member,
        id,
        patch(Some(SeriesImportMode::Skip), None, None),
    )
    .await
    .unwrap();
    f.drain_jobs().await;

    let skipped = ("skip".to_owned(), Some("series_rule".to_owned()));
    for event in ["evt-m_1", "evt-m_3", "evt-m_4"] {
        assert_eq!(decision_of(&f, event).await, skipped, "{event}");
    }
    assert_eq!(
        decision_of(&f, "evt-m_2").await,
        ("import".into(), None),
        "a meeting with imported notes keeps its decision"
    );

    // Taking the skip back re-queues the same occurrences.
    update(
        &f,
        ADA,
        Role::Member,
        id,
        patch(Some(SeriesImportMode::Default), None, None),
    )
    .await
    .unwrap();
    f.drain_jobs().await;
    for event in ["evt-m_1", "evt-m_3", "evt-m_4"] {
        assert_eq!(
            decision_of(&f, event).await,
            ("import".into(), None),
            "{event}"
        );
    }
}

#[tokio::test]
async fn one_on_one_standard_series_imports_a_two_person_meeting_as_standard() {
    let f = Fx::new().await;
    let id = series_with(
        &f,
        vec![occurrence(
            1,
            21,
            &[
                ("ada@wrapt.example", "accepted"),
                ("ben@wrapt.example", "accepted"),
            ],
        )],
    )
    .await;
    assert_eq!(
        decision_of(&f, "evt-m_1").await,
        ("import_private".into(), Some("one_on_one".into()))
    );
    update(&f, ADA, Role::Member, id, patch(None, Some(true), None))
        .await
        .unwrap();
    f.drain_jobs().await;
    assert_eq!(decision_of(&f, "evt-m_1").await, ("import".into(), None));
}

#[tokio::test]
async fn keyword_rules_apply_through_the_resolver_and_the_importer() {
    let f = Fx::new().await;
    // The defaults: "Salary" makes the meeting private.
    f.cal(
        &Cal::new("evt-k", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .titled("Salary review")
            .with_attendees(TEAM.to_vec()),
    )
    .await;
    assert_eq!(
        decision_of(&f, "evt-k").await,
        ("import_private".into(), Some("keyword_rule".into()))
    );
    // A changed setting skips instead, and a word inside another word does not match.
    f.set_setting(
        "meetings.rules.keywords",
        json!([{"keyword": "Offsite", "action": "skip"}]),
    )
    .await;
    f.cal(
        &Cal::new("evt-o", "2026-10-21T11:00:00Z", "2026-10-21T11:30:00Z")
            .titled("Team OFFSITE plan")
            .with_attendees(TEAM.to_vec())
            .meet("zzz-aaaa-bbb"),
    )
    .await;
    assert_eq!(
        decision_of(&f, "evt-o").await,
        ("skip".into(), Some("keyword_rule".into()))
    );
    f.cal(
        &Cal::new("evt-p", "2026-10-21T12:00:00Z", "2026-10-21T12:30:00Z")
            .titled("Offsites logistics")
            .with_attendees(TEAM.to_vec())
            .meet("ppp-aaaa-bbb"),
    )
    .await;
    assert_eq!(decision_of(&f, "evt-p").await, ("import".into(), None));

    // A note imported without a calendar copy takes the same rule.
    let m = f
        .process(
            &NoteSpec::growth("not_off", "evt-x").titled("Offsite recap"),
            super::support::ai::growth_insights(),
        )
        .await;
    let row = f.meeting(m).await;
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("keyword_rule")
    );
    let _ = (RecordDecision::Skip, DecisionReason::KeywordRule);
}

#[tokio::test]
async fn series_list_only_with_visible_occurrence() {
    let f = Fx::new().await;
    internal_series(&f).await;
    // A second series only Ada and Cleo attend.
    f.google.set_instances(
        "evt-n",
        vec![
            Cal::new("evt-n_1", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z")
                .ical("uid-n")
                .instance_of("evt-n", "2026-10-22T10:00:00Z")
                .titled("Board prep")
                .with_attendees(vec![
                    ("ada@wrapt.example", "accepted"),
                    ("cleo@wrapt.example", "accepted"),
                ])
                .meet("nnn-aaaa-bbb")
                .event(),
        ],
    );
    f.cal(
        &Cal::new("evt-n", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z")
            .ical("uid-n")
            .master()
            .titled("Board prep")
            .meet("nnn-aaaa-bbb"),
    )
    .await;
    f.drain_jobs().await;

    let titles = |page: wrapt_core::page::Page<wrapt_meetings_api::dto::SeriesSummary>| {
        let mut t: Vec<String> = page.items.into_iter().map(|s| s.title).collect();
        t.sort();
        t
    };
    let ada = f
        .svc
        .list_series(&f.session(ADA, Role::Member), ListSeries::default())
        .await
        .unwrap();
    assert_eq!(titles(ada), ["Board prep", "Weekly growth"]);
    let ben = f
        .svc
        .list_series(&f.session(BEN, Role::Member), ListSeries::default())
        .await
        .unwrap();
    assert_eq!(titles(ben), ["Weekly growth"]);
    let dev = f
        .svc
        .list_series(&f.session(DEV, Role::Member), ListSeries::default())
        .await
        .unwrap();
    assert!(dev.items.is_empty());

    // What a row carries.
    let row = f
        .svc
        .list_series(&f.session(BEN, Role::Member), ListSeries::default())
        .await
        .unwrap()
        .items
        .remove(0);
    assert_eq!(row.occurrences, 4);
    assert_eq!(row.organiser.as_ref().unwrap().name, "Ada Example");
    assert_eq!(row.last_occurrence, Some(ts("2026-10-20T10:00:00Z")));
    assert_eq!(row.next_occurrence, Some(ts("2026-10-21T10:00:00Z")));
    assert_eq!(row.settings.import_mode, SeriesImportMode::Default);
    assert!(!row.settings.one_on_one_standard && !row.settings.auto_create_tasks);
    assert!(!row.can_edit && row.can_restrict);
    let ada_row = f
        .svc
        .list_series(&f.session(ADA, Role::Member), ListSeries::default())
        .await
        .unwrap()
        .items
        .into_iter()
        .find(|s| s.title == "Weekly growth")
        .unwrap();
    assert!(ada_row.can_edit && ada_row.can_restrict);

    // Paging.
    let first = f
        .svc
        .list_series(
            &f.session(ADA, Role::Member),
            ListSeries {
                cursor: None,
                limit: Some(1),
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(first.items.len(), 1);
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = f
        .svc
        .list_series(
            &f.session(ADA, Role::Member),
            ListSeries {
                cursor: Some(cursor),
                limit: Some(1),
                project: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    assert_ne!(first.items[0].id, second.items[0].id);
}

#[tokio::test]
async fn series_detail_occurrences_visible_only() {
    let f = Fx::new().await;
    // Ben is on the first occurrence only.
    let id = series_with(
        &f,
        vec![
            occurrence(1, 19, &TEAM),
            occurrence(
                2,
                21,
                &[
                    ("ada@wrapt.example", "accepted"),
                    ("cleo@wrapt.example", "accepted"),
                ],
            ),
        ],
    )
    .await;
    let ada = f
        .svc
        .get_series(&f.session(ADA, Role::Member), id)
        .await
        .unwrap();
    assert_eq!(ada.meetings.len(), 2);
    assert_eq!(ada.row.occurrences, 2);
    assert!(
        ada.meetings[0].scheduled_start > ada.meetings[1].scheduled_start,
        "newest first"
    );
    let ben = f
        .svc
        .get_series(&f.session(BEN, Role::Member), id)
        .await
        .unwrap();
    assert_eq!(ben.meetings.len(), 1);
    assert_eq!(ben.row.occurrences, 1);
    assert_eq!(ben.meetings[0].key, ada.meetings[1].key);
    assert_eq!(
        f.svc
            .get_series(&f.session(DEV, Role::Member), id)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn summary_and_detail_carry_series() {
    let f = Fx::new().await;
    let id = internal_series(&f).await;
    f.process(
        &NoteSpec::earlier("not_plain", "evt-plain"),
        super::support::ai::quiet_insights(),
    )
    .await;
    let cx = f.session(ADA, Role::Member);
    let rows = f
        .svc
        .list(&cx, ListMeetings::default())
        .await
        .unwrap()
        .items;
    let in_series: Vec<_> = rows.iter().filter(|r| r.series.is_some()).collect();
    assert!(!in_series.is_empty());
    for r in &in_series {
        let s = r.series.as_ref().unwrap();
        assert_eq!((s.id, s.title.as_str()), (id, "Weekly growth"));
    }
    let plain = rows.iter().find(|r| r.series.is_none()).unwrap();
    assert!(
        f.svc
            .get(&cx, &plain.key)
            .await
            .unwrap()
            .row
            .series
            .is_none()
    );
    let detail = f.svc.get(&cx, &in_series[0].key).await.unwrap();
    assert_eq!(detail.row.series.as_ref().unwrap().id, id);
    let _ = (user(1), json!({}));
}

/// PJ8a: with no project directory wired the series (and its meetings) carry the first project,
/// never null, so the column can be contracted in PJ8b.
#[tokio::test]
async fn a_series_made_with_no_project_directory_carries_the_first_project() {
    let f = Fx::new().await;
    let series = series_with(&f, vec![occurrence(1, 21, &TEAM)]).await;
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM meetings.series WHERE id = $1")
            .bind(series)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, Some(wrapt_projects_api::DEFAULT_PROJECT_ID));
}
