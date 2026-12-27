//! Viewer-local dates in views, the DSL and completed-window defaults.
use crate::support::{
    http::Api,
    query::{create, keys, ok, query},
    user,
};
use jiff::{ToSpan, civil::Date, tz::TimeZone};
use serde_json::json;
use wrapt_core::time::Timestamp;

#[tokio::test]
async fn local_overdue_and_due_today_views_agree_with_the_dsl_for_each_viewer() {
    let app = Api::new().await;
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    app.fx.zones.set(user(1), "Pacific/Kiritimati");
    app.fx.zones.set(user(2), "Pacific/Pago_Pago");
    let mut tasks = Vec::new();
    for date in ["2026-10-23", "2026-10-24", "2026-10-25", "2026-10-26"] {
        tasks.push(create(&app, json!({"title":date,"due_date":date})).await);
    }
    // Closed tasks due in the past are never in any of the three open views.
    create(
        &app,
        json!({"title":"Closed","status":"done","due_date":"2026-10-23"}),
    )
    .await;
    for (token, overdue, today) in [
        (
            "tok-ann",
            vec![tasks[0].key.clone(), tasks[1].key.clone()],
            tasks[2].key.clone(),
        ),
        ("tok-bob", vec![], tasks[0].key.clone()),
    ] {
        for (view, dsl, expected) in [
            ("overdue", "due%3Ctoday", overdue),
            ("due_today", "due%3Atoday", vec![today]),
        ] {
            let body = ok(&app, token, json!({"view":view,"sort":[{"field":"due"}]})).await;
            assert_eq!(keys(&body), expected, "{token} {view}");
            let reply = app
                .list(token, &format!("q={dsl}%20status%3Atodo&sort=due"))
                .await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            assert_eq!(keys(&reply.body), expected, "{token} {dsl}");
        }
    }
}

#[tokio::test]
async fn due_this_week_includes_today_through_local_sunday_even_on_sunday_and_monday() {
    let app = Api::new().await;
    let first: Date = "2026-10-20".parse().unwrap();
    let mut tasks = Vec::new();
    for day in 0..21 {
        let date = first.checked_add(day.days()).unwrap();
        tasks.push((
            date,
            create(
                &app,
                json!({"title":date.to_string(),"due_date":date.to_string()}),
            )
            .await,
        ));
    }
    for at in [
        "2026-10-24T10:30:00Z",
        "2026-10-25T12:00:00Z",
        "2026-10-26T12:00:00Z",
    ] {
        let at: Timestamp = at.parse().unwrap();
        app.fx.clock.set(at);
        for (who, token, name) in [
            (1, "tok-ann", "Pacific/Kiritimati"),
            (2, "tok-bob", "Pacific/Pago_Pago"),
        ] {
            app.fx.zones.set(user(who), name);
            let today = at.as_jiff().to_zoned(TimeZone::get(name).unwrap()).date();
            let sunday = today
                .checked_add((6 - i64::from(today.weekday().to_monday_zero_offset())).days())
                .unwrap();
            let expected: Vec<_> = tasks
                .iter()
                .filter(|(date, _)| today <= *date && *date <= sunday)
                .map(|(_, task)| task.key.clone())
                .collect();
            let body = ok(
                &app,
                token,
                json!({"view":"due_this_week","sort":[{"field":"due"}]}),
            )
            .await;
            assert_eq!(keys(&body), expected, "{at} {name}");
            let reply = app
                .list(
                    token,
                    "q=due%3E%3Dtoday%20due%3C%3Dend_of_week%20status%3Atodo&sort=due",
                )
                .await;
            assert_eq!(reply.status, 200, "{}", reply.body);
            assert_eq!(keys(&reply.body), expected, "{at} {name} DSL");
        }
    }
}

#[tokio::test]
async fn completed_window_starts_at_the_viewers_local_midnight() {
    let app = Api::new().await;
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    app.fx.zones.set(user(1), "Pacific/Kiritimati");
    app.fx.zones.set(user(2), "Pacific/Pago_Pago");
    let mut expected_ann = Vec::new();
    let mut expected_bob = Vec::new();
    for (i, at) in [
        "2026-10-09T10:59:59Z",
        "2026-10-09T11:00:00Z",
        "2026-10-10T09:59:59Z",
        "2026-10-10T10:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        for status in ["done", "canceled"] {
            let mut input = json!({"title":format!("{i} {status}"),"status":status});
            if status == "canceled" {
                input["cancel_reason"] = json!("obsolete");
            }
            let task = create(&app, input).await;
            sqlx::query("UPDATE tasks.task SET completed_at=CASE WHEN status='done' THEN $2 END, canceled_at=CASE WHEN status='canceled' THEN $2 END WHERE id=$1")
                .bind(task.id.as_uuid()).bind(at.parse::<Timestamp>().unwrap()).execute(app.fx.test.admin()).await.unwrap();
            if i == 3 {
                expected_ann.push(task.key.clone());
            }
            if i >= 1 {
                expected_bob.push(task.key);
            }
        }
    }
    for (token, mut expected) in [("tok-ann", expected_ann), ("tok-bob", expected_bob)] {
        let body = ok(&app, token, json!({})).await;
        let mut actual = keys(&body);
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected, "{token}");
    }
}

#[tokio::test]
async fn query_looks_up_the_viewer_zone_once_falls_back_to_utc_and_reports_unavailable() {
    let app = Api::new().await;
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    let task = create(
        &app,
        json!({"title":"Due yesterday in UTC","due_date":"2026-10-23"}),
    )
    .await;
    app.fx.zones.set(user(1), "Invalid/Fictional");
    let before = app.fx.zones.lookups(user(1));
    let body = ok(
        &app,
        "tok-ann",
        json!({"view":"overdue","include_total":true}),
    )
    .await;
    assert_eq!(keys(&body), [task.key]);
    assert_eq!(body["total"], 1);
    assert_eq!(app.fx.zones.lookups(user(1)), before + 1);
    assert_eq!(app.fx.zones.lookups(user(2)), 0);
    app.fx.zones.fail(user(1));
    let reply = query(&app, "tok-ann", json!({})).await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.code(), "service_unavailable");
}

#[tokio::test]
async fn views_list_twelve_ids_with_local_due_names_layouts_and_unknown_view_help() {
    let app = Api::new().await;
    let uri = "/api/v1/tasks/views";
    let reply = app.call("tok-ann", "GET", uri, uri, &[], None).await;
    assert_eq!(reply.status, 200);
    let views = reply.body.as_array().unwrap();
    assert_eq!(views.len(), 12);
    let overdue = views
        .iter()
        .position(|view| view["id"] == "overdue")
        .unwrap();
    for (offset, id, name) in [
        (1, "due_today", "Due today"),
        (2, "due_this_week", "Due this week"),
    ] {
        let view = &views[overdue + offset];
        assert_eq!(view["id"], id);
        assert_eq!(view["name"], name);
        assert_eq!(view["layout"], views[overdue]["layout"]);
    }
    let error = query(&app, "tok-ann", json!({"view":"unknown"})).await;
    assert_eq!(error.code(), "invalid_query");
    let detail = error.body["detail"].as_str().unwrap();
    for view in views {
        assert!(detail.contains(view["id"].as_str().unwrap()), "{detail}");
    }
}
