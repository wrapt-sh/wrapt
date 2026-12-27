//! The Meetings REST API through the composed app with real Tasks (CC2a G5): reads, edits with
//! `If-Match`, a non-admin's inline edits of a suggested task, regeneration, "accept
//! all", skip and objection with the purge. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../support/meetings_world.rs"]
mod meetings_world;
use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use meetings_world::{World, drain_events, settle, world};
use serde_json::{Value, json};
use sqlx::Row;

const MEETINGS: &str = "/api/v1/meetings";
const MEETING: &str = "/api/v1/meetings/{key}";

fn version_of(detail: &Value) -> String {
    format!("\"{}\"", detail["version"].as_i64().unwrap())
}

async fn task_row(w: &World, key: &str) -> sqlx::postgres::PgRow {
    let number: i64 = key.trim_start_matches("T-").parse().unwrap();
    sqlx::query(
        "SELECT title, status, source_excerpt, suggestion FROM tasks.task WHERE number = $1",
    )
    .bind(number)
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_calls_list_the_meeting_and_its_transcript_are_read_over_http() {
    let w = world().await;
    let api = &w.api;
    let list = api
        .check(Some(&w.ben), "GET", MEETINGS, MEETINGS, None, 200)
        .await;
    let row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == w.key.as_str())
        .unwrap();
    assert_eq!(row["title"], "Weekly sync");
    assert_eq!(row["import"]["decision"], "import");
    assert_eq!(row["private"], false);

    let uri = format!("{MEETINGS}/{}", w.key);
    let (status, detail, headers) = api.call_with(Some(&w.ben), "GET", &uri, None, &[]).await;
    assert_eq!(status, 200, "{detail}");
    api.spec
        .check("GET", MEETING, 200, "application/json", &detail);
    assert_eq!(
        headers.get("etag").unwrap().to_str().unwrap(),
        version_of(&detail),
        "the ETag is the version"
    );
    assert_eq!(detail["action_items"].as_array().unwrap().len(), 2);
    assert_eq!(
        detail["decisions"][0]["text"],
        "Record the better numbers as an action item"
    );
    assert_eq!(detail["chapters"][0]["title"], "Agenda");
    assert!(!detail.to_string().to_lowercase().contains("join"));

    let transcript = api
        .check(
            Some(&w.ben),
            "GET",
            "/api/v1/meetings/{key}/transcript",
            &format!("{uri}/transcript?limit=3"),
            None,
            200,
        )
        .await;
    assert_eq!(transcript["segments"].as_array().unwrap().len(), 3);
    assert!(transcript["next_from_ms"].is_i64());

    let items = api
        .check(
            Some(&w.ben),
            "GET",
            "/api/v1/meetings/action-items",
            &format!("{MEETINGS}/action-items?meeting={}", w.key),
            None,
            200,
        )
        .await;
    assert_eq!(items["items"].as_array().unwrap().len(), 2);
    api.check(
        Some(&w.ben),
        "GET",
        "/api/v1/meetings/recorder",
        &format!("{MEETINGS}/recorder"),
        None,
        200,
    )
    .await;

    // Not signed in, or a query nobody defined.
    assert_eq!(api.call(None, "GET", MEETINGS, None).await.0, 401);
    assert_eq!(
        api.call(Some(&w.ben), "GET", &format!("{MEETINGS}?color=red"), None)
            .await
            .0,
        400
    );
    assert_eq!(
        api.call(Some(&w.ben), "GET", &format!("{MEETINGS}/M-99999"), None)
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn patching_needs_the_current_version_when_one_is_sent() {
    let w = world().await;
    let api = &w.api;
    let uri = format!("{MEETINGS}/{}", w.key);
    let (_, detail, _) = api.call_with(Some(&w.ben), "GET", &uri, None, &[]).await;
    let version = version_of(&detail);

    let (status, body, _) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &uri,
            Some(&json!({"title": "Weekly sync, renamed"})),
            &[("If-Match", "\"9999\"")],
        )
        .await;
    assert_eq!(status, 412, "{body}");
    assert_eq!(body["code"], "version_conflict");
    assert_eq!(body["current_version"], detail["version"]);

    let (status, body, headers) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &uri,
            Some(&json!({"title": "Weekly sync, renamed"})),
            &[("If-Match", &version)],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    api.spec
        .check("PATCH", MEETING, 200, "application/json", &body);
    assert_eq!(body["title"], "Weekly sync, renamed");
    assert_ne!(headers.get("etag").unwrap().to_str().unwrap(), version);

    // Fields nobody defined are refused; so is a visibility change by a non-owner.
    let (status, body, _) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &uri,
            Some(&json!({"colour": "red"})),
            &[],
        )
        .await;
    assert_eq!(status, 400, "{body}");
    let (status, _, _) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &uri,
            Some(&json!({"visibility": "private"})),
            &[],
        )
        .await;
    assert_eq!(status, 403);
    // An admin who is not a participant still reads and edits a standard meeting.
    let (status, _, _) = api
        .call_with(
            Some(&w.maya),
            "PATCH",
            &uri,
            Some(&json!({"title": "Weekly sync"})),
            &[],
        )
        .await;
    assert_eq!(status, 200);
}

/// Review M7: a non-admin's first and second inline edits of a suggested task both succeed,
/// Tasks records a human edit, and a later regeneration keeps the item.
#[tokio::test]
async fn a_non_admins_inline_edits_succeed_and_a_regeneration_keeps_them() {
    let w = world().await;
    let api = &w.api;
    let uri = format!("{MEETINGS}/{}", w.key);
    let (_, detail, _) = api.call_with(Some(&w.ben), "GET", &uri, None, &[]).await;
    let item = detail["action_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["text"] == "Send the follow-up")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let item_uri = format!("{uri}/action-items/{item}");

    let (status, first, _) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &item_uri,
            Some(&json!({"text": "Send the follow-up to everyone"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{first}");
    api.spec.check(
        "PATCH",
        "/api/v1/meetings/{key}/action-items/{id}",
        200,
        "application/json",
        &first,
    );
    let (status, second, _) = api
        .call_with(
            Some(&w.ben),
            "PATCH",
            &item_uri,
            Some(&json!({"due_date": "2026-10-14"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{second}");
    let edited = second["action_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == item.as_str())
        .unwrap();
    assert_eq!(edited["text"], "Send the follow-up to everyone");
    assert_eq!(edited["due_date"], "2026-10-14");
    assert_eq!(edited["edited_fields"], json!(["due", "text"]));

    // Tasks recorded a human edit and holds the new title and due date.
    let task = task_row(&w, &w.follow_up).await;
    assert_eq!(
        task.get::<String, _>("title"),
        "Send the follow-up to everyone"
    );
    let suggestion: Value = task.get("suggestion");
    assert_eq!(suggestion["edited_by_person"], true, "{suggestion}");

    // The owner regenerates (the same request twice is one run); the model answers as before.
    let regenerate = format!("{uri}:regenerate");
    let key = uuid::Uuid::now_v7().to_string();
    let (status, run, _) = api
        .call_with(
            Some(&w.ada),
            "POST",
            &regenerate,
            Some(&json!({})),
            &[("Idempotency-Key", &key)],
        )
        .await;
    assert_eq!(status, 202, "{run}");
    assert_eq!(run["started"], true);
    settle(api).await;
    let (status, replay, _) = api
        .call_with(
            Some(&w.ada),
            "POST",
            &regenerate,
            Some(&json!({})),
            &[("Idempotency-Key", &key)],
        )
        .await;
    assert!(status == 200 || status == 202, "{status} {replay}");
    assert_eq!(replay["generation"], run["generation"]);

    let (_, after, _) = api.call_with(Some(&w.ben), "GET", &uri, None, &[]).await;
    let kept = after["action_items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == item.as_str())
        .unwrap();
    assert_eq!(
        kept["text"], "Send the follow-up to everyone",
        "the edit survived"
    );
    assert_eq!(kept["state"], "suggested");
    assert_eq!(
        task_row(&w, &w.follow_up).await.get::<String, _>("title"),
        "Send the follow-up to everyone"
    );

    // A participant who is not the owner may not regenerate or retry.
    let (status, _, _) = api
        .call_with(Some(&w.ben), "POST", &regenerate, Some(&json!({})), &[])
        .await;
    assert_eq!(status, 403);
    let retry = format!("{uri}:retry");
    let (status, _, _) = api
        .call_with(
            Some(&w.ben),
            "POST",
            &retry,
            Some(&json!({"stage": "tasks"})),
            &[],
        )
        .await;
    assert_eq!(status, 403);

    // The owner restarts from a later stage, reusing the answer the model already gave; an
    // unknown stage is a validation error.
    let (status, run, _) = api
        .call_with(
            Some(&w.ada),
            "POST",
            &retry,
            Some(&json!({"stage": "tasks"})),
            &[],
        )
        .await;
    assert_eq!(status, 202, "{run}");
    api.spec.check(
        "POST",
        "/api/v1/meetings/{key}:retry",
        202,
        "application/json",
        &run,
    );
    assert!(run["generation"].as_i64().unwrap() > replay["generation"].as_i64().unwrap());
    let (status, _, _) = api
        .call_with(
            Some(&w.ada),
            "POST",
            &retry,
            Some(&json!({"stage": "nonsense"})),
            &[],
        )
        .await;
    assert_eq!(status, 422);
    settle(api).await;
}

#[tokio::test]
async fn accept_all_goes_through_tasks_as_the_caller() {
    let w = world().await;
    let api = &w.api;
    let uri = format!("{MEETINGS}/{}", w.key);
    let (status, body, _) = api
        .call_with(
            Some(&w.ben),
            "POST",
            &format!("{uri}/action-items:acceptAll"),
            None,
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    api.spec.check(
        "POST",
        "/api/v1/meetings/{key}/action-items:acceptAll",
        200,
        "application/json",
        &body,
    );
    // Tasks accepts only suggestions the person may accept; whatever it accepted is todo.
    let accepted = body["accepted"].as_array().unwrap();
    for item in accepted {
        let task = task_row(&w, item["task_ref"].as_str().unwrap()).await;
        assert_ne!(task.get::<String, _>("status"), "suggested");
    }
    assert_eq!(
        accepted.len() + usize::try_from(body["skipped"].as_u64().unwrap()).unwrap(),
        2
    );
    drain_events(api).await;
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM meetings.action_item WHERE meeting_id = $1 ORDER BY text",
    )
    .bind(w.id)
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        states.iter().filter(|s| *s == "accepted").count(),
        accepted.len()
    );
}

#[tokio::test]
async fn skipping_after_the_import_purges_and_withdraws_the_tasks_over_http() {
    let w = world().await;
    let api = &w.api;
    let uri = format!("{MEETINGS}/{}", w.key);
    // Ben accepts one task in Tasks first; the other stays a suggestion.
    let (status, _, _) = api
        .call(
            Some(&w.ben),
            "POST",
            &format!("/api/v1/tasks/{}:accept", w.follow_up),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200);
    drain_events(api).await;

    // A participant who is not the owner cannot skip an imported meeting.
    let (status, _, _) = api
        .call_with(
            Some(&w.ben),
            "POST",
            &format!("{uri}:skip"),
            Some(&json!({"reason": "objection"})),
            &[],
        )
        .await;
    assert_eq!(status, 403);
    let (status, body, _) = api
        .call_with(
            Some(&w.ada),
            "POST",
            &format!("{uri}:skip"),
            Some(&json!({"reason": "objection"})),
            &[],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    api.spec.check(
        "POST",
        "/api/v1/meetings/{key}:skip",
        200,
        "application/json",
        &body,
    );
    assert_eq!(body["import"]["decision"], "skip");
    assert_eq!(body["import"]["reason"], "objection");

    // Nothing of the content is readable any more, by anyone.
    for who in [&w.ada, &w.ben] {
        let (status, detail, _) = api.call_with(Some(who), "GET", &uri, None, &[]).await;
        assert_eq!(status, 200, "{detail}");
        let text = detail.to_string().to_lowercase();
        for word in ["follow-up", "agenda", "better numbers"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
        assert!(detail["summary"].is_null());
        assert_eq!(
            api.call(Some(who), "GET", &format!("{uri}/transcript"), None)
                .await
                .0,
            404
        );
        let (_, items, _) = api
            .call_with(
                Some(who),
                "GET",
                &format!("{MEETINGS}/action-items"),
                None,
                &[],
            )
            .await;
        assert!(items["items"].as_array().unwrap().is_empty());
    }
    // An admin who was not on the meeting no longer reads it.
    assert_eq!(api.call(Some(&w.maya), "GET", &uri, None).await.0, 404);

    // Tasks: the suggestion is withdrawn, the accepted task keeps its row without the excerpt.
    drain_events(api).await;
    let agenda = task_row(&w, &w.agenda).await;
    assert_ne!(agenda.get::<String, _>("status"), "suggested", "withdrawn");
    let follow_up = task_row(&w, &w.follow_up).await;
    assert!(
        follow_up
            .get::<Option<String>, _>("source_excerpt")
            .is_none()
    );

    // Taking it back is for the owner or the person who skipped; Ben is neither.
    let (status, _, _) = api
        .call_with(Some(&w.ben), "POST", &format!("{uri}:unskip"), None, &[])
        .await;
    assert_eq!(status, 403);
    let (status, body, _) = api
        .call_with(Some(&w.ada), "POST", &format!("{uri}:unskip"), None, &[])
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["import"]["decision"], "import");
    settle(api).await;
    let (_, again, _) = api.call_with(Some(&w.ben), "GET", &uri, None, &[]).await;
    assert!(again["summary"].is_object(), "the note was read again");
}

/// `DELETE uri` as `who`: the status and the body text (a 204 has none).
async fn delete(w: &World, who: &support::integrations::Session, uri: &str) -> (u16, String) {
    let request = Request::builder()
        .method("DELETE")
        .uri(uri)
        .header(header::COOKIE, &who.cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header("x-csrf-token", &who.csrf)
        .header("Idempotency-Key", uuid::Uuid::now_v7().to_string())
        .body(Body::empty())
        .unwrap();
    let response = support::send(&w.api.app, request, None).await;
    let status = response.status().as_u16();
    (status, support::body_text(response).await)
}

#[tokio::test]
async fn deleting_a_meeting_over_http_is_refused_under_a_legal_hold_and_answers_404_after() {
    let w = world().await;
    let api = &w.api;
    let uri = format!("{MEETINGS}/{}", w.key);
    // A participant who is not the owner may not delete it.
    assert_eq!(
        api.call_with(Some(&w.ben), "DELETE", &uri, None, &[])
            .await
            .0,
        403
    );
    // A legal hold (placed by the privacy admin) answers 409 with the reason.
    sqlx::query(
        "INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, placed_at) \
         VALUES ($1, $2, $3, 'Dispute pending', $4, now())",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(w.id)
    .bind(&w.key)
    .bind(support::MAYA.as_uuid())
    .execute(api.t.test.admin())
    .await
    .unwrap();
    let (status, body) = delete(&w, &w.ada, &uri).await;
    assert_eq!(status, 409, "{body}");
    let problem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(problem["reason"], "legal_hold", "{body}");
    assert_eq!(problem["code"], "conflict", "{body}");
    assert_eq!(api.call(Some(&w.ada), "GET", &uri, None).await.0, 200);
    // Released: the owner deletes it, and it answers 404 from then on.
    sqlx::query("UPDATE privacy.legal_hold SET released_at = now() WHERE entity_id = $1")
        .bind(w.id)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let (status, body) = delete(&w, &w.ada, &uri).await;
    assert_eq!(status, 204, "{body}");
    assert_eq!(api.call(Some(&w.ada), "GET", &uri, None).await.0, 404);
    assert_eq!(
        api.call(Some(&w.ada), "GET", &format!("{uri}/transcript"), None)
            .await
            .0,
        404
    );
}

/// CC3 G5: the series list, one series and its settings over HTTP, with `If-Match`.
#[tokio::test]
async fn series_are_listed_read_and_patched_over_http_with_if_match() {
    let w = world().await;
    let api = &w.api;
    // The weekly sync becomes the one occurrence of a series Ada organises.
    let series: uuid::Uuid = sqlx::query_scalar(
        "INSERT INTO meetings.series (id, ical_uid, title, organiser_email, project_id) \
         VALUES ($1, 'uid-weekly', 'Weekly sync', 'ada@wrapt.example', '01930000-0000-7000-8000-00000000de01') RETURNING id",
    )
    .bind(uuid::Uuid::now_v7())
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET series_id = $2 WHERE id = $1")
        .bind(w.id)
        .bind(series)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let one = format!("{MEETINGS}/series/{series}");
    const SERIES: &str = "/api/v1/meetings/series";
    const SERIES_ONE: &str = "/api/v1/meetings/series/{id}";

    // The list: a participant sees the series and may only tighten it.
    let list = api
        .check(
            Some(&w.ben),
            "GET",
            SERIES,
            &format!("{MEETINGS}/series"),
            None,
            200,
        )
        .await;
    let row = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == series.to_string())
        .unwrap();
    assert_eq!(row["title"], "Weekly sync");
    assert_eq!(row["organiser"]["name"], "Ada Example");
    assert_eq!(row["occurrences"], 1);
    assert_eq!(row["settings"]["import_mode"], "default");
    assert_eq!(
        (row["can_edit"].as_bool(), row["can_restrict"].as_bool()),
        (Some(false), Some(true))
    );
    // Someone who cannot read the meeting finds no series.
    assert_eq!(
        api.call(Some(&w.maya), "GET", &format!("{MEETINGS}/series"), None)
            .await
            .0,
        200
    );

    // One series, with its visible meetings and an ETag.
    let (status, detail, headers) = api.call_with(Some(&w.ada), "GET", &one, None, &[]).await;
    assert_eq!(status, 200, "{detail}");
    api.spec
        .check("GET", SERIES_ONE, 200, "application/json", &detail);
    assert_eq!(detail["meetings"][0]["key"], w.key.as_str());
    assert_eq!(detail["can_edit"], true);
    let version = version_of(&detail);
    assert_eq!(headers.get("etag").unwrap().to_str().unwrap(), version);

    // The organiser patches with the current version; a stale one is refused.
    let (status, body, _) = api
        .call_with(
            Some(&w.ada),
            "PATCH",
            &one,
            Some(&json!({"one_on_one_standard": true})),
            &[("If-Match", "\"9999\"")],
        )
        .await;
    assert_eq!(status, 412, "{body}");
    assert_eq!(body["code"], "version_conflict");
    let (status, body, headers) = api
        .call_with(
            Some(&w.ada),
            "PATCH",
            &one,
            Some(&json!({"one_on_one_standard": true, "auto_create_tasks": true})),
            &[("If-Match", &version)],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    api.spec
        .check("PATCH", SERIES_ONE, 200, "application/json", &body);
    assert_eq!(body["settings"]["one_on_one_standard"], true);
    assert_eq!(body["settings"]["auto_create_tasks"], true);
    assert_ne!(headers.get("etag").unwrap().to_str().unwrap(), version);

    // A participant may not loosen or switch on task creation; unknown fields are refused.
    for patch in [
        json!({"one_on_one_standard": false}),
        json!({"auto_create_tasks": false}),
    ] {
        let (status, body, _) = api
            .call_with(Some(&w.ben), "PATCH", &one, Some(&patch), &[])
            .await;
        assert_eq!(status, 403, "{body}");
    }
    assert_eq!(
        api.call_with(
            Some(&w.ada),
            "PATCH",
            &one,
            Some(&json!({"colour": 1})),
            &[]
        )
        .await
        .0,
        400
    );
    assert_eq!(
        api.call(
            Some(&w.ada),
            "GET",
            &format!("{MEETINGS}/series/{}", uuid::Uuid::now_v7()),
            None
        )
        .await
        .0,
        404
    );

    // The meeting carries its series.
    let (_, meeting, _) = api
        .call_with(
            Some(&w.ben),
            "GET",
            &format!("{MEETINGS}/{}", w.key),
            None,
            &[],
        )
        .await;
    assert_eq!(meeting["series"]["id"], series.to_string());
    assert_eq!(meeting["series"]["title"], "Weekly sync");
}

#[tokio::test]
async fn the_list_takes_the_new_filters_and_the_transcript_downloads_as_an_attachment() {
    use axum::http::Request;
    let w = world().await;
    let api = &w.api;

    // The new filters are accepted and validated against the live OpenAPI document.
    let filtered = api
        .check(
            Some(&w.ben),
            "GET",
            MEETINGS,
            &format!(
                "{MEETINGS}?category=customer,prospect,team&company=C-1&topic=x&theme=pricing\
                 &series={}&from=2020-01-01&to=2030-01-01&language=en&has_open_action_items=true",
                uuid::Uuid::now_v7()
            ),
            None,
            200,
        )
        .await;
    assert!(filtered["items"].as_array().unwrap().is_empty());
    let by_category = api
        .check(
            Some(&w.ben),
            "GET",
            MEETINGS,
            &format!("{MEETINGS}?category=team,customer"),
            None,
            200,
        )
        .await;
    assert!(by_category["items"].as_array().is_some());
    // An unknown category, company or day is a validation error, not a silent empty list.
    for bad in [
        "category=team,nothing",
        "company=northwind",
        "from=yesterday",
    ] {
        let (status, body, _) = api
            .call_with(Some(&w.ben), "GET", &format!("{MEETINGS}?{bad}"), None, &[])
            .await;
        assert!(status == 400 || status == 422, "{bad}: {status} {body}");
    }

    // The recorder carries the coverage and the toolchain.
    let recorder = api
        .check(
            Some(&w.ben),
            "GET",
            "/api/v1/meetings/recorder",
            &format!("{MEETINGS}/recorder"),
            None,
            200,
        )
        .await;
    assert_eq!(recorder["coverage"]["window_days"], 30);
    assert!(
        recorder["media_toolchain"]["mode"].is_string(),
        "{recorder}"
    );

    // The download: an attachment with the meeting's key in its name, per format.
    for (format, content_type) in [
        ("txt", "text/plain"),
        ("md", "text/markdown"),
        ("vtt", "text/vtt"),
    ] {
        let uri = format!("{MEETINGS}/{}/transcript/download?format={format}", w.key);
        let req = Request::builder()
            .method("GET")
            .uri(&uri)
            .header(axum::http::header::COOKIE, &w.ben.cookie)
            .body(axum::body::Body::empty())
            .unwrap();
        let res = support::send(&api.app, req, None).await;
        assert_eq!(res.status().as_u16(), 200, "{format}");
        let headers = res.headers().clone();
        let header = |name: &str| headers.get(name).unwrap().to_str().unwrap().to_owned();
        assert!(
            header("content-type").starts_with(content_type),
            "{headers:?}"
        );
        assert_eq!(
            header("content-disposition"),
            format!("attachment; filename=\"{}-transcript.{format}\"", w.key)
        );
        assert_eq!(header("cache-control"), "private, no-store");
        let text = support::body_text(res).await;
        assert!(!text.is_empty());
        if format == "vtt" {
            assert!(text.starts_with("WEBVTT"), "{text}");
        }
    }
    // A bad format and an unreadable meeting.
    for (uri, want) in [
        (
            format!("{MEETINGS}/{}/transcript/download?format=pdf", w.key),
            400,
        ),
        (format!("{MEETINGS}/{}/transcript/download", w.key), 400),
        (
            format!("{MEETINGS}/M-99999/transcript/download?format=txt"),
            404,
        ),
    ] {
        assert_eq!(
            api.call(Some(&w.ben), "GET", &uri, None).await.0,
            want,
            "{uri}"
        );
    }
    assert_eq!(
        api.call(
            None,
            "GET",
            &format!("{MEETINGS}/{}/transcript/download?format=txt", w.key),
            None
        )
        .await
        .0,
        401
    );
}
