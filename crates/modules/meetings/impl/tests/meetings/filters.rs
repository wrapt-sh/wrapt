//! The calls list's filters, the languages of a meeting and the search facets (CC3 plan D13, G6).

use serde_json::json;
use uuid::Uuid;
use wrapt_core::Date;
use wrapt_core::principal::Role;
use wrapt_meetings::search_provider;
use wrapt_meetings_api::dto::ListMeetings;
use wrapt_meetings_api::{MeetingCategory, MeetingsError};
use wrapt_search_api::Part;

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::{ADA as ADA_P, BEN as BEN_P, CLEO as CLEO_P, NoteSpec};
use super::support::{Fx, user};

const ADA: u128 = 1;

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

async fn keys(f: &Fx, q: ListMeetings) -> Vec<String> {
    f.svc
        .list(&f.session(ADA, Role::Member), q)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|m| m.key)
        .collect()
}

async fn sql(f: &Fx, statement: &str, id: Uuid) {
    sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()))
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// Three meetings: M-1 (growth sync, 20 Oct 10:00), M-2 (the day before) and M-3 (an ad-hoc call,
/// 20 Oct 11:00). Returns their ids.
async fn three(f: &Fx) -> (Uuid, Uuid, Uuid) {
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let b = f
        .process(&NoteSpec::earlier("not_bbb", "evt-2"), growth_insights())
        .await;
    let mut call = NoteSpec::adhoc("not_ccc");
    call.attendees = vec![ADA_P, BEN_P, CLEO_P];
    let c = f.process(&call, growth_insights()).await;
    (a, b, c)
}

#[tokio::test]
async fn list_filters_company_topic_theme_series_dates_language_open_items() {
    let f = Fx::new().await;
    let (a, b, c) = three(&f).await;
    assert_eq!(
        keys(&f, ListMeetings::default()).await,
        ["M-3", "M-1", "M-2"]
    );

    // Companies: M-1 with C-1, M-2 with C-2.
    for (meeting, reference, name) in [
        (a, "C-1", "Northwind Example"),
        (b, "C-2", "Fabrikam Example"),
    ] {
        sqlx::query(
            "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(meeting)
        .bind(reference)
        .bind(Uuid::now_v7())
        .bind(name)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    // A free topic on M-1, the seeded theme "pricing" on M-2.
    sqlx::query(
        "INSERT INTO meetings.topic (id, kind, slug, name) VALUES ($1, 'free', 'dealflow', 'Dealflow')",
    )
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    sql(
        &f,
        "INSERT INTO meetings.meeting_topic (meeting_id, topic_id) \
         SELECT $1, id FROM meetings.topic WHERE slug = 'dealflow'",
        a,
    )
    .await;
    sql(
        &f,
        "INSERT INTO meetings.meeting_topic (meeting_id, topic_id) \
         SELECT $1, id FROM meetings.topic WHERE slug = 'pricing'",
        b,
    )
    .await;
    // A series on M-2.
    let series = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-weekly', 'Weekly', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(series)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $2 WHERE id = $1")
        .bind(b)
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();
    // Languages: M-1 English, M-2 German and English, M-3 unknown.
    sqlx::query("UPDATE meetings.meeting SET languages = ARRAY['en'] WHERE id = $1")
        .bind(a)
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.meeting SET languages = ARRAY['de', 'en'] WHERE id = $1")
        .bind(b)
        .execute(f.test.admin())
        .await
        .unwrap();
    // Open items: only M-1 has one.
    sql(
        &f,
        "UPDATE meetings.action_item SET state = 'dismissed' WHERE meeting_id = $1",
        b,
    )
    .await;
    sql(
        &f,
        "UPDATE meetings.action_item SET state = 'dismissed' WHERE meeting_id = $1",
        c,
    )
    .await;

    let q = ListMeetings::default;
    let company = |c: &str| ListMeetings {
        company: Some(c.into()),
        ..q()
    };
    assert_eq!(keys(&f, company("C-1")).await, ["M-1"]);
    assert_eq!(keys(&f, company("c-2")).await, ["M-2"]);
    assert!(keys(&f, company("C-9")).await.is_empty());
    let bad = f
        .svc
        .list(&f.session(ADA, Role::Member), company("northwind"))
        .await
        .unwrap_err();
    assert!(matches!(bad, MeetingsError::Invalid(_)), "{bad:?}");

    assert_eq!(
        keys(
            &f,
            ListMeetings {
                topic: Some("dealflow".into()),
                ..q()
            }
        )
        .await,
        ["M-1"]
    );
    assert_eq!(
        keys(
            &f,
            ListMeetings {
                theme: Some("pricing".into()),
                ..q()
            }
        )
        .await,
        ["M-2"]
    );
    assert!(
        keys(
            &f,
            ListMeetings {
                theme: Some("dealflow".into()),
                ..q()
            }
        )
        .await
        .is_empty(),
        "a free topic is not a theme"
    );
    assert_eq!(
        keys(
            &f,
            ListMeetings {
                series: Some(series),
                ..q()
            }
        )
        .await,
        ["M-2"]
    );

    // Dates are inclusive days.
    let days = |from: Option<&str>, to: Option<&str>| ListMeetings {
        from: from.map(date),
        to: to.map(date),
        ..q()
    };
    assert_eq!(
        keys(&f, days(Some("2026-10-20"), None)).await,
        ["M-3", "M-1"]
    );
    assert_eq!(keys(&f, days(None, Some("2026-10-19"))).await, ["M-2"]);
    assert_eq!(
        keys(&f, days(Some("2026-10-19"), Some("2026-10-19"))).await,
        ["M-2"]
    );
    assert!(keys(&f, days(Some("2026-10-21"), None)).await.is_empty());

    let language = |l: &str| ListMeetings {
        language: Some(l.into()),
        ..q()
    };
    assert_eq!(keys(&f, language("en")).await, ["M-1", "M-2"]);
    assert_eq!(keys(&f, language("DE")).await, ["M-2"]);
    assert!(keys(&f, language("fr")).await.is_empty());

    let open = |on: bool| ListMeetings {
        has_open_action_items: Some(on),
        ..q()
    };
    assert_eq!(keys(&f, open(true)).await, ["M-1"]);
    assert_eq!(keys(&f, open(false)).await, ["M-3", "M-2"]);

    // Filters combine.
    assert_eq!(
        keys(
            &f,
            ListMeetings {
                company: Some("C-1".into()),
                language: Some("en".into()),
                has_open_action_items: Some(true),
                from: Some(date("2026-10-20")),
                ..q()
            }
        )
        .await,
        ["M-1"]
    );
    assert!(
        keys(
            &f,
            ListMeetings {
                company: Some("C-1".into()),
                language: Some("de".into()),
                ..q()
            }
        )
        .await
        .is_empty()
    );

    // Deleted meetings never match.
    sql(
        &f,
        "UPDATE meetings.meeting SET deleted_at = now() WHERE id = $1",
        a,
    )
    .await;
    assert!(keys(&f, company("C-1")).await.is_empty());
    assert_eq!(keys(&f, language("en")).await, ["M-2"]);
}

#[tokio::test]
async fn category_comma_list() {
    let f = Fx::new().await;
    let (a, b, c) = three(&f).await;
    for (meeting, category) in [(a, "customer"), (b, "prospect"), (c, "team")] {
        sqlx::query("UPDATE meetings.meeting SET category = $2 WHERE id = $1")
            .bind(meeting)
            .bind(category)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    let by = |list: Vec<MeetingCategory>| ListMeetings {
        category: list,
        ..ListMeetings::default()
    };
    assert_eq!(
        keys(
            &f,
            by(vec![MeetingCategory::Customer, MeetingCategory::Prospect])
        )
        .await,
        ["M-1", "M-2"]
    );
    assert_eq!(keys(&f, by(vec![MeetingCategory::Team])).await, ["M-3"]);
    assert_eq!(
        keys(&f, by(Vec::new())).await.len(),
        3,
        "no category means any"
    );
}

#[tokio::test]
async fn languages_filled_on_publish() {
    let f = Fx::new().await;
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let languages = |id: Uuid| {
        let f = &f;
        async move {
            sqlx::query_scalar::<_, Option<Vec<String>>>(
                "SELECT languages FROM meetings.meeting WHERE id = $1",
            )
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(languages(a).await, Some(vec!["en".to_owned()]));

    // The insights name the language with any case; the column keeps it lower case.
    let mut german = growth_insights();
    german["language"] = json!("DE");
    let b = f
        .process(&NoteSpec::growth("not_bbb", "evt-2"), german)
        .await;
    assert_eq!(languages(b).await, Some(vec!["de".to_owned()]));

    // A meeting not yet published has none.
    let c = f
        .calendar_meeting("Fictional planning", "2026-10-21T10:00:00Z")
        .await;
    assert_eq!(languages(c).await, None);
    let _ = no_topics();
}

#[tokio::test]
async fn search_facets_company_series_lang_open_items() {
    let f = Fx::new().await;
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
         VALUES ($1, 'C-12', $2, 'Northwind Example')",
    )
    .bind(a)
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    let series = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ($1, 'uid-weekly', 'Weekly', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(series)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $2 WHERE id = $1")
        .bind(a)
        .bind(series)
        .execute(f.test.admin())
        .await
        .unwrap();

    let provider = search_provider(f.test.db().clone());
    let main = |docs: wrapt_search_api::EntityDocs| {
        docs.docs
            .into_iter()
            .find(|d| d.part == Part::Main)
            .unwrap()
    };
    let docs = provider.documents(&f.cx(), a).await.unwrap().unwrap();
    // Every part carries the facets, so a filter keeps transcript hits.
    for doc in &docs.docs {
        assert_eq!(
            doc.facets[&wrapt_meetings::company_facet("C-12")],
            json!(true)
        );
        assert_eq!(
            doc.facets[&wrapt_meetings::series_facet(series)],
            json!(true)
        );
        assert_eq!(
            doc.facets[&wrapt_meetings::language_facet("en")],
            json!(true)
        );
        assert_eq!(doc.facets["open_items"], json!(true));
    }
    assert_eq!(wrapt_meetings::language_facet("en"), "lang_en");
    assert_eq!(wrapt_meetings::language_facet("pt-BR"), "lang_pt_br");
    assert!(wrapt_meetings::series_facet(series).len() <= 32);
    assert!(wrapt_meetings::series_facet(series).starts_with("series_"));

    // When the last open item closes, the facet says so on the next publish.
    sql(
        &f,
        "UPDATE meetings.action_item SET state = 'dismissed' WHERE meeting_id = $1",
        a,
    )
    .await;
    let facets = main(provider.documents(&f.cx(), a).await.unwrap().unwrap()).facets;
    assert_eq!(facets["open_items"], json!(false));
    // A finished task closes an item too.
    sql(
        &f,
        "UPDATE meetings.action_item SET state = 'accepted', task_status = 'done' WHERE meeting_id = $1",
        a,
    )
    .await;
    let facets = main(provider.documents(&f.cx(), a).await.unwrap().unwrap()).facets;
    assert_eq!(facets["open_items"], json!(false));
    sql(
        &f,
        "UPDATE meetings.action_item SET task_status = 'open' WHERE meeting_id = $1",
        a,
    )
    .await;
    let facets = main(provider.documents(&f.cx(), a).await.unwrap().unwrap()).facets;
    assert_eq!(facets["open_items"], json!(true));
    let _ = user(ADA);
}

async fn action_updates(f: &Fx) -> usize {
    f.outbox("meetings.meeting.updated")
        .await
        .iter()
        .filter(|p| {
            p["fields"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x == "action_item"))
        })
        .count()
}

async fn update_fields(f: &Fx) -> Vec<String> {
    f.outbox("meetings.meeting.updated")
        .await
        .iter()
        .flat_map(|p| p["fields"].as_array().cloned().unwrap_or_default())
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn a_task_decision_or_finish_republishes_the_meeting_for_search() {
    // The open-items facet follows the tasks: Tasks' events re-publish the meeting.
    let f = Fx::new().await;
    let a = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let task: (Uuid, String) = sqlx::query_as(
        "SELECT task_id, task_ref FROM meetings.action_item WHERE meeting_id = $1 \
         ORDER BY created_at, id LIMIT 1",
    )
    .bind(a)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let before = action_updates(&f).await;
    f.emit_task_event(
        "tasks.task.suggestion_accepted",
        &task.1,
        task.0,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    let accepted = action_updates(&f).await;
    assert_eq!(accepted, before + 1);
    f.emit_task_event(
        "tasks.task.status_changed",
        &task.1,
        task.0,
        json!({"from": "todo", "to": "done"}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(action_updates(&f).await, accepted + 1);
    // The same status again changes nothing and publishes nothing.
    f.emit_task_event(
        "tasks.task.status_changed",
        &task.1,
        task.0,
        json!({"from": "done", "to": "done"}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(action_updates(&f).await, accepted + 1);
}

#[tokio::test]
async fn a_series_link_is_named_in_the_updated_event() {
    use super::support::google::Cal;
    let f = Fx::new().await;
    f.cal(&Cal::new(
        "evt-s1",
        "2026-10-22T10:00:00Z",
        "2026-10-22T10:30:00Z",
    ))
    .await;
    let id = f.live_meetings().await[0];
    let linked = || async {
        use sqlx::Row;
        f.meeting(id).await.get::<Option<Uuid>, _>("series_id")
    };
    assert_eq!(linked().await, None);
    assert!(!update_fields(&f).await.iter().any(|x| x == "series"));
    // The same event, now an occurrence of a recurring one.
    f.cal(
        &Cal::new("evt-s1", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z")
            .ical("uid-w")
            .instance_of("evt-w", "2026-10-22T10:00:00Z")
            .updated("2026-10-21T08:00:00Z"),
    )
    .await;
    assert!(linked().await.is_some(), "the meeting joined its series");
    assert!(update_fields(&f).await.iter().any(|x| x == "series"));
}

/// Review finding F4-3: the date range compares the meeting's own local day.
#[tokio::test]
async fn the_date_range_uses_the_meetings_own_time_zone() {
    let f = Fx::new().await;
    let (a, _, _) = three(&f).await;
    // 00:30 on 31 October in Belgrade (UTC+1 since the clock change on 25 October).
    sqlx::query(
        "UPDATE meetings.meeting SET timezone = 'Europe/Belgrade', actual_start = '2026-10-30T23:30:00Z', \
         actual_end = '2026-10-31T00:00:00Z', scheduled_start = '2026-10-30T23:30:00Z' \
         WHERE id = $1",
    )
    .bind(a)
    .execute(f.test.admin())
    .await
    .unwrap();
    let days = |from: Option<&str>, to: Option<&str>| ListMeetings {
        from: from.map(date),
        to: to.map(date),
        ..ListMeetings::default()
    };
    assert!(
        keys(&f, days(Some("2026-10-31"), None))
            .await
            .contains(&"M-1".to_owned()),
        "local day is 31 October"
    );
    assert!(
        !keys(&f, days(None, Some("2026-10-30")))
            .await
            .contains(&"M-1".to_owned()),
        "not a 30 October meeting"
    );
}

/// Follow-up to F4-3: `meeting.timezone` is free text from calendars, so a name Postgres does not
/// know must fall back to UTC instead of failing the whole date-filtered list.
#[tokio::test]
async fn an_unknown_time_zone_name_falls_back_to_the_utc_day() {
    let f = Fx::new().await;
    let (a, b, _) = three(&f).await;
    for (id, zone) in [(a, "Not/AZone"), (b, "Pacific Standard Time")] {
        sqlx::query(
            "UPDATE meetings.meeting SET timezone = $2, actual_start = '2026-10-30T23:30:00Z', \
             actual_end = '2026-10-31T00:00:00Z', scheduled_start = '2026-10-30T23:30:00Z' \
             WHERE id = $1",
        )
        .bind(id)
        .bind(zone)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let days = |from: &str, to: &str| ListMeetings {
        from: Some(date(from)),
        to: Some(date(to)),
        ..ListMeetings::default()
    };
    let on_30 = keys(&f, days("2026-10-30", "2026-10-30")).await;
    assert!(
        on_30.contains(&"M-1".to_owned()),
        "UTC day 30 October: {on_30:?}"
    );
    assert!(
        on_30.contains(&"M-2".to_owned()),
        "UTC day 30 October: {on_30:?}"
    );
    let on_31 = keys(&f, days("2026-10-31", "2026-10-31")).await;
    assert!(
        !on_31.contains(&"M-1".to_owned()),
        "not a 31 October meeting: {on_31:?}"
    );
    assert!(
        !on_31.contains(&"M-2".to_owned()),
        "not a 31 October meeting: {on_31:?}"
    );
}
