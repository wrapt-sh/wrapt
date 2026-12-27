//! The composed app with Meetings, real Tasks, the Granola fake and a mocked model, shared by the
//! Meetings REST, search and MCP app tests: Ada owns the imported weekly sync, Tom plays Ben (a
//! participant and a non-admin) and Maya is an admin who is not a participant.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::SeedUser;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::support::integrations::{Api, Session, borrowed, master_key};
use crate::support::{self};

pub fn message(answer: &Value) -> Value {
    json!({
        "id": "msg_fictional", "type": "message", "role": "assistant",
        "model": "claude-opus-5-5",
        "content": [{"type": "text", "text": answer.to_string()}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 1200, "output_tokens": 300}
    })
}

pub fn sse(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

/// A Messages reply as the provider streams it (routes above 16k output tokens stream).
pub fn streamed(answer: &Value) -> ResponseTemplate {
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

pub fn plain(answer: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(message(answer))
}

pub fn granola_settings(fake: &FakeGranola, model: &MockServer) -> Vec<(String, String)> {
    let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
    vec![
        pair("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", &master_key()),
        pair(
            "WRAPT__INTEGRATIONS__GRANOLA__BASE_URL",
            fake.base_url().as_str(),
        ),
        pair("WRAPT__INTEGRATIONS__GRANOLA__API_KEY", &fake.api_key()),
        pair("WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID", ids::WRAPT_FOLDER),
        // The agent gateway (`/mcp` on the sandbox listener) is served in process.
        pair("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081"),
        pair("WRAPT__AI__ANTHROPIC__API_KEY", "sk-ant-test-fake-0000"),
        pair("WRAPT__AI__ANTHROPIC__BASE_URL", &model.uri()),
    ]
}

pub async fn drain_jobs(api: &Api) {
    drain_until_idle(
        &api.t.app.jobs,
        api.t.test.db(),
        DrainOptions::new().with_clock(api.t.clock.clone()),
    )
    .await
    .unwrap();
}

pub async fn drain_events(api: &Api) {
    wrapt_testkit::events::drain(&api.t.app.platform.events, api.t.test.db())
        .await
        .unwrap();
}

pub async fn settle(api: &Api) {
    drain_jobs(api).await;
    drain_events(api).await;
    drain_jobs(api).await;
    drain_events(api).await;
}

pub struct World {
    pub api: Api,
    /// Maya: an admin who is not a participant.
    pub maya: Session,
    /// Tom plays Ben: a participant and a non-admin.
    pub ben: Session,
    /// Ada: the meeting owner.
    pub ada: Session,
    /// The weekly sync, `M-n`.
    pub key: String,
    pub id: uuid::Uuid,
    /// The two action items' texts and their task keys.
    pub follow_up: String,
    pub agenda: String,
    pub _model: MockServer,
    pub _fake: FakeGranola,
}

pub async fn world() -> World {
    build_world(false).await
}

/// As [`world`], with an in-memory object store behind Files (the real purge handler needs it).
pub async fn world_with_files() -> World {
    build_world(true).await
}

async fn build_world(with_files: bool) -> World {
    let model = MockServer::start().await;
    let insights = json!({
        "language": "en",
        "chapters": [{"start_segment": "s0001", "title": "Agenda"}],
        "decisions": [
            {"text": "Record the better numbers as an action item", "evidence": ["s0002"], "refs": []}
        ],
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
    let settings = granola_settings(&fake, &model);
    let api = if with_files {
        Api::new_with_files(&borrowed(&settings)).await
    } else {
        Api::new(&borrowed(&settings)).await
    };
    api.t.clock.set(fake.now());
    let maya = crate::support::integrations::session(&api.t, &api.app, support::MAYA).await;
    let ben = crate::support::integrations::session(&api.t, &api.app, support::TOM).await;

    // Ada is the weekly sync's owner; Tom signs in with the development form and plays Ben.
    let ada_id = UserId::from_uuid(uuid::Uuid::from_u128(
        0x0192_bbbb_0000_7000_8000_0000_0000_0001,
    ));
    api.t
        .app
        .platform
        .identity
        .load_fixture_people(&wrapt_identity::FIXTURE_PEOPLE)
        .await
        .unwrap();
    let people = [SeedUser {
        id: ada_id,
        email: "ada@wrapt.example",
        handle: "@ada",
        display_name: "Ada Example",
        role: Role::Member,
    }];
    api.t
        .app
        .platform
        .identity
        .seed_users(&people)
        .await
        .unwrap();
    sqlx::query("UPDATE identity.\"user\" SET email = 'ben@wrapt.example' WHERE id = $1")
        .bind(support::TOM.as_uuid())
        .execute(api.t.test.admin())
        .await
        .unwrap();
    let ada = started_session(&api, ada_id).await;
    let svc = &api.t.app.platform.integrations;
    svc.ensure_configured(&svc.system_cx()).await.unwrap();
    settle(&api).await;

    let admin = api.t.test.admin();
    let (id, key): (uuid::Uuid, String) = sqlx::query_as(
        "SELECT m.id, 'M-' || m.number FROM meetings.meeting m \
         WHERE m.source_event_id = 'evt_weekly_sync_20261012'",
    )
    .fetch_one(admin)
    .await
    .unwrap();
    let task = |text: &str| {
        let text = text.to_owned();
        let pool = admin.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT task_ref FROM meetings.action_item WHERE meeting_id = $1 AND text = $2",
            )
            .bind(id)
            .bind(text)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let follow_up = task("Send the follow-up").await;
    let agenda = task("Draft the next agenda").await;
    World {
        api,
        maya,
        ben,
        ada,
        key,
        id,
        follow_up,
        agenda,
        _model: model,
        _fake: fake,
    }
}

/// A browser session of `user` made directly (the sign-in form only knows the development users).
pub async fn started_session(api: &Api, user: UserId) -> Session {
    use wrapt_core::time::Clock;
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(api.t.clock.now());
    let started = api
        .t
        .app
        .platform
        .identity
        .start_session(start)
        .await
        .unwrap();
    let cookie = started.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = support::authenticate(&api.t, &cookie)
        .await
        .csrf_token
        .unwrap();
    Session { cookie, csrf }
}

/// The sandbox listener's host, for agent calls.
pub const SANDBOX_HOST: &str = "localhost:8081";

impl World {
    /// Gives `user` the data class `recordings.private`, as an admin does.
    pub async fn grant_private(&self, user: UserId) {
        use wrapt_core::principal::DataClass;
        use wrapt_identity::GrantTarget;
        let cx = support::session_cx(&self.api.t, support::MAYA, Role::Admin, 0);
        self.api
            .t
            .app
            .platform
            .identity
            .grant_data_class(
                &cx,
                GrantTarget::User(user),
                DataClass::RecordingsPrivate,
                "test grant",
                None,
            )
            .await
            .unwrap();
    }

    /// Makes the weekly sync private, as its owner, and lets search follow.
    pub async fn make_private(&self) {
        let uri = format!("/api/v1/meetings/{}", self.key);
        let (status, body, _) = self
            .api
            .call_with(
                Some(&self.ada),
                "PATCH",
                &uri,
                Some(&json!({"visibility": "private"})),
                &[],
            )
            .await;
        assert_eq!(status, 200, "{body}");
        settle(&self.api).await;
    }
}
