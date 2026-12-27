//! Meetings through the composed app (CC2a). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use sqlx::Row;
use support::integrations::{Api, borrowed, master_key};
use support::{build_on, config, grant_platform_roles};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_app::ProcessRole;
use wrapt_core::refs::Prefix;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

#[tokio::test]
async fn module_registers() {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;

    assert!(t.app.module_ids().contains(&"meetings"));
    assert!(
        t.app
            .module_schemas()
            .iter()
            .any(|s| s.name() == "meetings")
    );
    let graph = t.app.platform.graph.registry();
    let m = graph.prefix(&Prefix::new("M")).unwrap();
    assert_eq!(m.module, "meetings");
    assert_eq!(m.entity_type, "meeting");
    assert_eq!(m.route, "/meetings/{key}");
    assert!(
        t.app
            .platform
            .registry_sources
            .iter()
            .any(|s| s.module() == "meetings")
    );
    assert!(
        t.app
            .platform
            .settings
            .registry()
            .get("meetings.enabled")
            .is_some()
    );
}

/// The Granola fake's settings, as the connector tests pass them.
fn granola_settings(fake: &FakeGranola) -> Vec<(String, String)> {
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL",
            fake.base_url().as_str(),
        ),
        pair("WRAPT__INTEGRATIONS__GRANOLA__API_KEY", &fake.api_key()),
        pair("WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID", ids::WRAPT_FOLDER),
    ]
}

async fn drain_jobs(api: &Api) {
    drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
}

/// The CC1 backfill emits `integrations.granola_note.synced`; the Meetings consumer turns each
/// event into an import job; the job reads the note through `GranolaNotes` and writes a meeting.
#[tokio::test]
async fn a_synced_granola_note_becomes_a_meeting_with_a_transcript() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let api = Api::new(&borrowed(&granola_settings(&fake))).await;
    api.t.clock.set(fake.now());
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();

    drain_jobs(&api).await; // the backfill
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap(); // the consumer enqueues one import job per note
    drain_jobs(&api).await; // the imports

    let admin = api.t.test.admin();
    let meeting = sqlx::query(
        "SELECT m.id, m.kind, m.category, m.status, m.insights_state, m.visibility, m.title, \
                m.primary_capture_id \
         FROM meetings.meeting m WHERE m.source_event_id = 'evt_weekly_sync_20261012'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(meeting.get::<String, _>("title"), "Weekly sync");
    assert_eq!(meeting.get::<String, _>("kind"), "internal");
    assert_eq!(meeting.get::<String, _>("status"), "imported");
    assert_eq!(meeting.get::<String, _>("visibility"), "org");
    let id: uuid::Uuid = meeting.get("id");
    let segments: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.transcript_segment s \
         JOIN meetings.transcript t ON t.id = s.transcript_id WHERE t.meeting_id = $1 AND t.is_current",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(segments, 6);
    let capture: (String, Option<String>) = sqlx::query_as(
        "SELECT provider_ref, summary_md FROM meetings.capture WHERE meeting_id = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(capture.0, ids::WEEKLY_1);
    assert!(
        capture.1.is_some_and(|s| !s.is_empty()),
        "Granola's summary is stored"
    );
    // The new transcript started one processing run, and its steps ran.
    let state: String = sqlx::query_scalar(
        "SELECT r.state FROM meetings.process_run p JOIN jobs.workflow_run r ON r.id = p.run_id \
         WHERE p.meeting_id = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(state, "completed");
    // The ad-hoc note is a meeting of its own; every note imported once.
    let adhoc: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT meeting_id FROM meetings.capture WHERE provider_ref = $1")
            .bind(ids::ADHOC_NOTE)
            .fetch_optional(admin)
            .await
            .unwrap();
    assert!(adhoc.is_some());
    let imported: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.capture")
        .fetch_one(admin)
        .await
        .unwrap();
    assert!(
        imported >= 10,
        "the Wrapt folder's notes were imported ({imported})"
    );
    // The graph knows the meeting as M-n with the same title.
    let key: String =
        sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(admin)
            .await
            .unwrap();
    assert!(key.starts_with("M-"));
}

fn message(answer: &Value) -> Value {
    json!({
        "id": "msg_fictional", "type": "message", "role": "assistant",
        "model": "claude-opus-5-5",
        "content": [{"type": "text", "text": answer.to_string()}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 1200, "output_tokens": 300}
    })
}

fn sse(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// A Messages reply as the provider streams it (routes above 16k output tokens stream).
fn streamed(answer: &Value) -> ResponseTemplate {
    let message = message(answer);
    let mut start = message.clone();
    start["content"] = json!([]);
    start["stop_reason"] = Value::Null;
    start["usage"]["output_tokens"] = json!(0);
    let events = [
        sse(
            "message_start",
            &json!({"type": "message_start", "message": start}),
        ),
        sse(
            "content_block_start",
            &json!({"type": "content_block_start", "index": 0, "content_block": message["content"][0]}),
        ),
        sse(
            "content_block_stop",
            &json!({"type": "content_block_stop", "index": 0}),
        ),
        sse(
            "message_delta",
            &json!({"type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": message["usage"]}),
        ),
        sse("message_stop", &json!({"type": "message_stop"})),
    ];
    ResponseTemplate::new(200).set_body_raw(events.concat(), "text/event-stream")
}

fn plain(answer: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(message(answer))
}

/// Import, then insights, through the real composition: the CC1 backfill and the importer write the
/// weekly sync, `meetings.process` calls the two routes (an HTTP mock of the provider stands in for
/// Anthropic) and stores chapters, decisions and action items; the other notes get no answer and
/// their own runs fail without touching this meeting.
#[tokio::test]
async fn a_fixture_note_goes_from_import_to_insights() {
    let model = MockServer::start().await;
    let insights = json!({
        "language": "en",
        "chapters": [
            {"start_segment": "s0001", "title": "Agenda"},
            {"start_segment": "s0004", "title": "Follow-ups"}
        ],
        "decisions": [
            {"text": "Record the better numbers as an action item", "evidence": ["s0002", "s0003"], "refs": []}
        ],
        "action_items": [
            {"text": "Send the follow-up", "owner": {"participant": "p2", "basis": "self_commitment"},
             "due": {"date": "2026-10-13", "phrase": "tomorrow"}, "evidence": ["s0004"],
             "kind_hint": null, "refs": [], "owner_side": "internal"}
        ],
        "mentions": [],
        "salient_terms": ["follow-up"]
    });
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Participants (id | name"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(streamed(&insights))
        .mount(&model)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Theme taxonomy"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(plain(&json!({"themes": [], "topics": [{"name": "Weekly rhythm", "description": "How the team meets"}]})))
        .mount(&model)
        .await;

    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let mut settings = granola_settings(&fake);
    settings.push((
        "WRAPT__AI__ANTHROPIC__API_KEY".to_owned(),
        "sk-ant-test-fake-0000".to_owned(),
    ));
    settings.push(("WRAPT__AI__ANTHROPIC__BASE_URL".to_owned(), model.uri()));
    let api = Api::new(&borrowed(&settings)).await;
    api.t.clock.set(fake.now());
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    drain_jobs(&api).await;
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
    drain_jobs(&api).await;

    let admin = api.t.test.admin();
    let id: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.meeting WHERE source_event_id = 'evt_weekly_sync_20261012'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT insights_state FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(state, "done");
    let chapters: Vec<String> =
        sqlx::query_scalar("SELECT title FROM meetings.chapter WHERE meeting_id = $1 ORDER BY seq")
            .bind(id)
            .fetch_all(admin)
            .await
            .unwrap();
    assert_eq!(chapters, ["Agenda", "Follow-ups"]);
    let decisions: Vec<String> =
        sqlx::query_scalar("SELECT text FROM meetings.decision WHERE meeting_id = $1")
            .bind(id)
            .fetch_all(admin)
            .await
            .unwrap();
    assert_eq!(decisions, ["Record the better numbers as an action item"]);
    let item = sqlx::query(
        "SELECT text, state, due_date::text AS due, evidence_spans FROM meetings.action_item \
         WHERE meeting_id = $1",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(item.get::<String, _>("text"), "Send the follow-up");
    assert_eq!(item.get::<String, _>("state"), "suggested");
    assert_eq!(
        item.get::<Option<String>, _>("due").as_deref(),
        Some("2026-10-13")
    );
    assert_eq!(
        item.get::<Value, _>("evidence_spans"),
        json!([{"start_ms": 60_000, "end_ms": 75_000}])
    );
    let topics: Vec<String> = sqlx::query_scalar(
        "SELECT t.name FROM meetings.meeting_topic m JOIN meetings.topic t ON t.id = m.topic_id \
         WHERE m.meeting_id = $1",
    )
    .bind(id)
    .fetch_all(admin)
    .await
    .unwrap();
    assert_eq!(topics, ["Weekly rhythm"]);
    // The model call is attributed in `ai.call` to the route and the meeting.
    let calls: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ai.call WHERE route = 'meetings.insights' AND subject_ref = \
         (SELECT prefix || '-' || number FROM graph.entity WHERE id = $1)",
    )
    .bind(id)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(calls, 1);
}

/// Suggested tasks through the real Tasks module (CC2a G4.6 to G4.8, plan D11): the
/// fixture note's action items become suggested tasks with a source link carrying the anchor;
/// accepting one in Tasks updates the meeting's item; and when the meeting turns private, only a
/// participant who holds `recordings.private` can still read either task.
#[tokio::test]
async fn action_items_become_suggested_tasks_and_a_private_meeting_hides_them() {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{DataClass, Role};
    use wrapt_identity::{GrantTarget, SeedUser};

    let model = MockServer::start().await;
    let insights = json!({
        "language": "en",
        "chapters": [{"start_segment": "s0001", "title": "Agenda"}],
        "decisions": [],
        "action_items": [
            {"text": "Send the follow-up", "owner": {"participant": "p2", "basis": "self_commitment"},
             "due": {"date": "2026-10-13", "phrase": "tomorrow"}, "evidence": ["s0004"],
             "kind_hint": null, "refs": [], "owner_side": "internal"},
            {"text": "Draft the next agenda", "owner": {"participant": "p3", "basis": "assigned_by_name"},
             "due": null, "evidence": ["s0002"], "kind_hint": null, "refs": [], "owner_side": "internal"}
        ],
        "mentions": [],
        "salient_terms": []
    });
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Participants (id | name"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(streamed(&insights))
        .mount(&model)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Theme taxonomy"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(plain(&json!({"themes": [], "topics": []})))
        .mount(&model)
        .await;
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let mut settings = granola_settings(&fake);
    settings.push((
        "WRAPT__AI__ANTHROPIC__API_KEY".to_owned(),
        "sk-ant-test-fake-0000".to_owned(),
    ));
    settings.push(("WRAPT__AI__ANTHROPIC__BASE_URL".to_owned(), model.uri()));
    let api = Api::new(&borrowed(&settings)).await;
    api.t.clock.set(fake.now());
    // Sessions made before the clock moved have expired: sign in again.
    let maya = support::integrations::session(&api.t, &api.app, support::MAYA).await;
    let tom = support::integrations::session(&api.t, &api.app, support::TOM).await;

    // Two participants of the weekly sync have accounts: Ada (owner) and Ben.
    let ada = UserId::from_uuid(uuid::Uuid::from_u128(
        0x0192_bbbb_0000_7000_8000_0000_0000_0001,
    ));
    // Tom signs in with the development form, so he plays Ben: his account takes Ben's address.
    let ben = support::TOM;
    let identity = &api.t.app.platform.identity;
    identity
        .load_fixture_people(&wrapt_identity::FIXTURE_PEOPLE)
        .await
        .unwrap();
    let people = [SeedUser {
        id: ada,
        email: "ada@wrapt.example",
        handle: "@ada",
        display_name: "Ada Example",
        role: Role::Member,
    }];
    identity.seed_users(&people).await.unwrap();
    sqlx::query("UPDATE identity.\"user\" SET email = 'ben@wrapt.example' WHERE id = $1")
        .bind(ben.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    drain_jobs(&api).await;
    let drain_events = || async {
        wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
            .await
            .unwrap();
    };
    drain_events().await;
    drain_jobs(&api).await;
    drain_events().await;

    let admin = api.t.test.admin();
    let meeting: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.meeting WHERE source_event_id = 'evt_weekly_sync_20261012'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let items = sqlx::query(
        "SELECT text, task_id, task_ref, state FROM meetings.action_item WHERE meeting_id = $1 \
         ORDER BY text",
    )
    .bind(meeting)
    .fetch_all(admin)
    .await
    .unwrap();
    assert_eq!(items.len(), 2);
    let task_ref = |i: usize| items[i].get::<Option<String>, _>("task_ref").unwrap();
    let (agenda, follow_up) = (task_ref(0), task_ref(1));
    assert!(agenda.starts_with("T-") && follow_up.starts_with("T-"));

    // A suggested task with the meeting as its source, at the anchor of the evidence.
    let task = sqlx::query(
        "SELECT status, source_ref, source_anchor, source_excerpt, ai_provenance, idempotency_key \
         FROM tasks.task WHERE id = $1",
    )
    .bind(items[1].get::<Option<uuid::Uuid>, _>("task_id").unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(task.get::<String, _>("status"), "suggested");
    assert_eq!(
        task.get::<Option<String>, _>("source_anchor").as_deref(),
        Some("@01:00")
    );
    assert!(task.get::<Option<String>, _>("source_excerpt").is_some());
    assert!(task.get::<Option<Value>, _>("ai_provenance").is_some());
    let meeting_key: String =
        sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
            .bind(meeting)
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(
        task.get::<Option<String>, _>("source_ref").as_deref(),
        Some(meeting_key.as_str())
    );
    let link: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link WHERE kind = 'created_from' AND to_id = $1 \
           AND from_id = $2 AND anchor IS NOT NULL",
    )
    .bind(meeting)
    .bind(items[1].get::<Option<uuid::Uuid>, _>("task_id").unwrap())
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(link, 1, "created_from carries the anchor");

    // Accepting in Tasks accepts the meeting's item (through the event and the consumer).
    let (status, _, body) = api
        .call(
            Some(&maya),
            "POST",
            &format!("/api/v1/tasks/{follow_up}:accept"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    drain_events().await;
    let states: Vec<(String, String)> = sqlx::query_as(
        "SELECT text, state FROM meetings.action_item WHERE meeting_id = $1 ORDER BY text",
    )
    .bind(meeting)
    .fetch_all(admin)
    .await
    .unwrap();
    assert_eq!(
        states,
        [
            ("Draft the next agenda".to_owned(), "suggested".to_owned()),
            ("Send the follow-up".to_owned(), "accepted".to_owned())
        ]
    );

    // The meeting turns private: both tasks (one suggested, one accepted) are restricted.
    let before = api
        .call(Some(&maya), "GET", &format!("/api/v1/tasks/{agenda}"), None)
        .await;
    assert_eq!(
        before.0, 200,
        "an org member reads the suggested task before"
    );
    let restricted = wrapt_meetings::restrict_derived_tasks(
        &wrapt_app::modules::meetings_deps(&api.t.app.platform),
        meeting,
    )
    .await
    .unwrap();
    assert_eq!(restricted, 2);
    let ben_session = &tom;
    for key in [&agenda, &follow_up] {
        let uri = format!("/api/v1/tasks/{key}");
        for (who, name) in [
            (&maya, "a non-participant"),
            (ben_session, "a participant without the class"),
        ] {
            let (status, _, _) = api.call(Some(who), "GET", &uri, None).await;
            assert_eq!(status, 404, "{name} cannot read {key}");
        }
    }
    let class: Option<String> =
        sqlx::query_scalar("SELECT data_class FROM graph.entity WHERE id = $1")
            .bind(items[0].get::<Option<uuid::Uuid>, _>("task_id").unwrap())
            .fetch_one(admin)
            .await
            .unwrap();
    assert_eq!(
        class.as_deref(),
        Some("recordings.private"),
        "search and chips follow the graph ACL"
    );
    let cx = support::session_cx(&api.t, support::MAYA, Role::Admin, 0);
    identity
        .grant_data_class(
            &cx,
            GrantTarget::User(ben),
            DataClass::RecordingsPrivate,
            "test grant",
            None,
        )
        .await
        .unwrap();
    for key in [&agenda, &follow_up] {
        let (status, _, _) = api
            .call(
                Some(ben_session),
                "GET",
                &format!("/api/v1/tasks/{key}"),
                None,
            )
            .await;
        assert_eq!(status, 200, "a participant with the class reads {key}");
    }
    // Meetings keeps the item states.
    let still: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 AND state IN ('suggested', 'accepted')",
    )
    .bind(meeting)
    .fetch_one(admin)
    .await
    .unwrap();
    assert_eq!(still, 2);
}

/// A skip that lands before Meetings consumed the acceptance of a suggestion.
#[tokio::test]
async fn a_skip_before_the_acceptance_event_still_clears_the_excerpt_of_the_accepted_task() {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::Role;
    use wrapt_identity::SeedUser;

    let model = MockServer::start().await;
    let insights = json!({
        "language": "en",
        "chapters": [{"start_segment": "s0001", "title": "Agenda"}],
        "decisions": [],
        "action_items": [
            {"text": "Send the follow-up", "owner": {"participant": "p2", "basis": "self_commitment"},
             "due": {"date": "2026-10-13", "phrase": "tomorrow"}, "evidence": ["s0004"],
             "kind_hint": null, "refs": [], "owner_side": "internal"},
            {"text": "Draft the next agenda", "owner": {"participant": "p3", "basis": "assigned_by_name"},
             "due": null, "evidence": ["s0002"], "kind_hint": null, "refs": [], "owner_side": "internal"}
        ],
        "mentions": [],
        "salient_terms": []
    });
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Participants (id | name"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(streamed(&insights))
        .mount(&model)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_string_contains("Theme taxonomy"))
        .and(body_string_contains("Weekly sync"))
        .respond_with(plain(&json!({"themes": [], "topics": []})))
        .mount(&model)
        .await;
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let mut settings = granola_settings(&fake);
    settings.push((
        "WRAPT__AI__ANTHROPIC__API_KEY".to_owned(),
        "sk-ant-test-fake-0000".to_owned(),
    ));
    settings.push(("WRAPT__AI__ANTHROPIC__BASE_URL".to_owned(), model.uri()));
    let api = Api::new(&borrowed(&settings)).await;
    api.t.clock.set(fake.now());
    // Sessions made before the clock moved have expired: sign in again.
    let maya = support::integrations::session(&api.t, &api.app, support::MAYA).await;

    // Two participants of the weekly sync have accounts: Ada (owner) and Ben.
    let ada = UserId::from_uuid(uuid::Uuid::from_u128(
        0x0192_bbbb_0000_7000_8000_0000_0000_0001,
    ));
    // Tom signs in with the development form, so he plays Ben: his account takes Ben's address.
    let ben = support::TOM;
    let identity = &api.t.app.platform.identity;
    identity
        .load_fixture_people(&wrapt_identity::FIXTURE_PEOPLE)
        .await
        .unwrap();
    let people = [SeedUser {
        id: ada,
        email: "ada@wrapt.example",
        handle: "@ada",
        display_name: "Ada Example",
        role: Role::Member,
    }];
    identity.seed_users(&people).await.unwrap();
    sqlx::query("UPDATE identity.\"user\" SET email = 'ben@wrapt.example' WHERE id = $1")
        .bind(ben.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    drain_jobs(&api).await;
    let drain_events = || async {
        wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
            .await
            .unwrap();
    };
    drain_events().await;
    drain_jobs(&api).await;
    drain_events().await;

    let admin = api.t.test.admin();
    let meeting: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.meeting WHERE source_event_id = 'evt_weekly_sync_20261012'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let items = sqlx::query(
        "SELECT text, task_id, task_ref, state FROM meetings.action_item WHERE meeting_id = $1 \
         ORDER BY text",
    )
    .bind(meeting)
    .fetch_all(admin)
    .await
    .unwrap();
    assert_eq!(items.len(), 2);
    let task_ref = |i: usize| items[i].get::<Option<String>, _>("task_ref").unwrap();
    let (agenda, follow_up) = (task_ref(0), task_ref(1));
    assert!(agenda.starts_with("T-") && follow_up.starts_with("T-"));

    // A person accepts one suggestion in Tasks; Meetings has not consumed the event yet.
    let accepted_task = items[1].get::<Option<uuid::Uuid>, _>("task_id").unwrap();
    let still_suggested = items[0].get::<Option<uuid::Uuid>, _>("task_id").unwrap();
    let pool = api.t.test.admin().clone();
    let excerpt_of = |id: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT source_excerpt FROM tasks.task WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert!(excerpt_of(accepted_task).await.is_some());
    let (status, _, body) = api
        .call(
            Some(&maya),
            "POST",
            &format!("/api/v1/tasks/{follow_up}:accept"),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{body}");

    // Without draining events, the owner skips the meeting: the purge asks Tasks to withdraw
    // both suggestions, and Tasks refuses for the accepted one.
    let key: String =
        sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
            .bind(meeting)
            .fetch_one(admin)
            .await
            .unwrap();
    let ada_cx = support::session_cx(&api.t, ada, Role::Member, 0);
    wrapt_meetings::service(wrapt_app::modules::meetings_deps(&api.t.app.platform))
        .skip(
            &ada_cx,
            &key,
            wrapt_meetings_api::dto::SkipRequest {
                reason: wrapt_meetings_api::SkipReason::ManualSkip,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
    drain_events().await;
    drain_jobs(&api).await;
    drain_events().await;

    assert_eq!(
        excerpt_of(accepted_task).await,
        None,
        "the accepted task keeps no excerpt of the purged meeting"
    );
    let pending: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT state, c1_pending FROM meetings.action_item WHERE meeting_id = $1 ORDER BY task_ref",
    )
    .bind(meeting)
    .fetch_all(admin)
    .await
    .unwrap();
    assert!(
        pending.iter().all(|(_, p)| p.is_none()),
        "no obligation is left once the excerpts are gone: {pending:?}"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM tasks.task WHERE id = $1")
        .bind(still_suggested)
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(
        status, "canceled",
        "the suggestion that was still open is withdrawn"
    );
}
