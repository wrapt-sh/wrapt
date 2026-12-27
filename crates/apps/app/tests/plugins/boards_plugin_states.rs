//! Boards as a removable plugin through the composed app (PL7 plan T1): with Boards `disabled`,
//! in `maintenance` and `purged` its routes answer 404 `plugin_unavailable`, its MCP tools are
//! absent and refused, search has no `B-` document, a `B-` ref is unavailable, comments and
//! review proposals of Boards cannot be used, its jobs stay idle and direct Files operations on a
//! board's files are refused, while the other modules keep working; the collaboration socket
//! refuses new sessions and ends open ones; a purge deletes every Boards row, file, graph content,
//! search document and queued job, keeps the tombstones, the fence and the leader row, is
//! idempotent and honours the PL5 failure modes; the previous release's start-up check still
//! passes. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::meetings_world;
use crate::n1_check;
use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use meetings_world::{drain_jobs, settle};
use serde_json::{Value, json};
use support::integrations::{Api, borrowed};
use support::mcp::{AgentCreds, AgentProfile, ok_content};
use support::{APP_ORIGIN, MAYA, TOM, TestApp, send, session_cx};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_files_api::{IngestDraft, Purpose, RegisterUpload};
use wrapt_jobs::JobDraft;
use wrapt_notes::collab::wire::{self, FrameKind};
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_search_api::SearchService;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const SANDBOX: &str = "localhost:8081";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];
const WRITE_SCOPES: &[&str] = &[
    "boards:read",
    "boards:write",
    "search:read",
    "review:read",
    "review:write",
    "links:read",
    "threads:read",
];

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// Writes the state directly and lets the gate read it.
async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

fn sticky(text: &str) -> Value {
    json!({"t":"sticky","x":0,"y":0,"text":text,"s":{"fill":"yellow"}})
}

fn media() -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x18, 0x66, 0x74, 0x79, 0x70, 0x69, 0x73, 0x6f, 0x6d, 0x00, 0x00, 0x02,
        0x00, 0x69, 0x73, 0x6f, 0x6d, 0x69, 0x73, 0x6f, 0x32,
    ];
    v.resize(3000, 7);
    v
}

/// The collaboration leader of the app under test, running until dropped.
struct Leader {
    stop: CancellationToken,
    run: tokio::task::JoinHandle<()>,
}

impl Leader {
    fn alive(&self) -> bool {
        !self.run.is_finished()
    }
}

impl Drop for Leader {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

struct World {
    api: Api,
    /// The app with the server extensions (the collaboration socket) mounted.
    ext: wrapt_http::HttpApp,
    sandbox: wrapt_http::HttpApp,
    leader: Leader,
    /// Direct and review agents (Tom's grants).
    direct: AgentCreds,
    review: AgentCreds,
    /// The board `B-n`, its id and the file stored under it.
    key: String,
    id: Uuid,
    file: Uuid,
}

async fn agent(t: &TestApp, name: &str, mode: &str) -> AgentCreds {
    support::mcp::agent_with(
        t,
        TOM,
        name,
        AgentProfile {
            toolsets: &["boards", "boards-write", "review"],
            scopes: WRITE_SCOPES,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":mode}}),
        },
    )
    .await
}

async fn world() -> World {
    let settings = [(
        "WRAPT__SERVER__SANDBOX_LISTEN".to_owned(),
        "127.0.0.1:8081".to_owned(),
    )];
    let api = Api::new_with_files(&borrowed(&settings)).await;
    let t = &api.t;
    // The agent grants name a thread source.
    sqlx::query(
        "INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility) \
         VALUES ($1,'TH',1,'threads','thread','Fictional research thread','org')",
    )
    .bind(Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();
    let (ext, tasks) = support::http_app_with_extensions(t);
    let stop = CancellationToken::new();
    let run = {
        let stop = stop.clone();
        tokio::spawn(async move {
            let _ = wrapt_app::supervise::supervise(stop, Duration::from_secs(10), tasks).await;
        })
    };
    for _ in 0..200 {
        let led: Option<i64> =
            sqlx::query_scalar("SELECT epoch FROM boards.collab_leader WHERE id = 1")
                .fetch_optional(t.test.admin())
                .await
                .unwrap();
        if led.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
    let direct = agent(t, "boards-direct", "direct").await;
    let review = agent(t, "boards-review", "review").await;
    let (status, _, board) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/boards",
            Some(&json!({"title": "Weekly retro Example"})),
        )
        .await;
    assert_eq!(status, 201, "{board}");
    let key = board["key"].as_str().unwrap().to_owned();
    let id = Uuid::parse_str(board["id"].as_str().unwrap()).unwrap();
    // A file under the board (Files' own ingest: the memory store needs no browser upload).
    let svc = wrapt_files::service(t.app.platform.files_deps());
    let cx = Ctx::system("boards.plugin.tests", t.clock.clone());
    let file = svc
        .ingest(
            &cx,
            IngestDraft {
                owner: key.parse().unwrap(),
                purpose: Purpose::Media,
                artefact: "raw".to_owned(),
                version: "g1".to_owned(),
                filename: "source.mp4".to_owned(),
                declared_size: None,
                max_bytes: 10 * 1024 * 1024,
                retention_class: None,
            },
            futures_util::stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(media()))]).boxed(),
        )
        .await
        .unwrap()
        .id;
    let w = World {
        api,
        ext,
        sandbox,
        leader: Leader { stop, run },
        direct,
        review,
        key,
        id,
        file,
    };
    let body = w
        .agent_call(
            &w.direct,
            "boards_add_items",
            json!({"key": w.key, "items": [sticky("numbers look better")], "idempotency_key": "seed-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    settle(&w.api).await;
    w
}

impl World {
    fn t(&self) -> &TestApp {
        &self.api.t
    }

    async fn agent_request(
        &self,
        a: &AgentCreds,
        method: &str,
        name: Option<&str>,
        p: Value,
    ) -> Value {
        let res = send(
            &self.sandbox,
            support::mcp::request(SANDBOX, Some(&a.token), Some(&a.sandbox), method, name, p),
            None,
        )
        .await;
        assert_eq!(res.status(), 200);
        support::body_json(res).await
    }

    async fn agent_call(&self, a: &AgentCreds, name: &str, args: Value) -> Value {
        self.agent_request(
            a,
            "tools/call",
            Some(name),
            json!({"name": name, "arguments": args}),
        )
        .await
    }

    async fn tools(&self, a: &AgentCreds) -> Vec<String> {
        let body = self.agent_request(a, "tools/list", None, json!({})).await;
        support::mcp::tool_names(&body)
            .into_iter()
            .filter(|n| n.starts_with("boards_"))
            .collect()
    }

    async fn maya(&self, verb: &str, uri: &str, body: Option<&Value>, want: u16) -> Value {
        let (status, _, value) = self.api.call(Some(&self.api.maya), verb, uri, body).await;
        assert_eq!(status, want, "{verb} {uri}: {value}");
        value
    }

    /// What `GET /api/v1/search` gives for `q`, as refs (every kind).
    async fn search_refs(&self, q: &str) -> Vec<String> {
        let uri = format!("/api/v1/search?q={}", q.replace(' ', "%20"));
        let body = self.maya("GET", &uri, None, 200).await;
        body["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["items"].as_array().unwrap())
            .map(|h| h["ref"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn ref_state(&self, key: &str) -> String {
        let body = self
            .maya(
                "GET",
                &format!("/api/v1/refs:resolve?refs={key}"),
                None,
                200,
            )
            .await;
        body["items"][0]["state"].as_str().unwrap().to_owned()
    }

    /// A proposal's approval over REST: its status and body.
    async fn approve(&self, key: &str) -> (u16, Value) {
        let (status, _, current) = self
            .api
            .call(
                Some(&self.api.maya),
                "GET",
                &format!("/api/v1/review/proposals/{key}"),
                None,
            )
            .await;
        if status != 200 {
            // A proposal of a plugin that is not enabled is not even readable.
            return (status, current);
        }
        let etag = format!("\"{}\"", current["version"]);
        let (status, body, _) = self
            .api
            .call_with(
                Some(&self.api.maya),
                "POST",
                &format!("/api/v1/review/proposals/{key}:approve"),
                Some(&json!({})),
                &[("if-match", &etag)],
            )
            .await;
        (status, body)
    }

    /// Queues a Boards job and runs the workers; whether it stayed untouched.
    async fn boards_job_stays_idle(&self) -> bool {
        let t = self.t();
        let jobs = t.app.platform.late_jobs.get().unwrap();
        let cx = Ctx::system("test", t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(
            &mut tx,
            JobDraft::new(wrapt_boards::AUTOVERSION_KIND, &json!({})),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
            .await
            .unwrap();
        let ran = count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind = 'boards.autoversion' \
             AND (state NOT IN ('available', 'retryable', 'scheduled') OR attempt > 0)",
        )
        .await;
        sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
            .bind(wrapt_boards::AUTOVERSION_KIND)
            .execute(t.test.admin())
            .await
            .unwrap();
        ran == 0
    }

    /// Runs `files.sweep` once, as the schedule does.
    async fn sweep_files(&self) {
        let t = self.t();
        let jobs = t.app.platform.late_jobs.get().unwrap();
        let cx = Ctx::system("test", t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_files::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(&mut tx, JobDraft::new("files.sweep", &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        drain_jobs(&self.api).await;
    }

    async fn purge(&self) -> Result<wrapt_plugins_api::PluginView, PluginsError> {
        let t = self.t();
        t.app
            .platform
            .plugins
            .purge(&admin(t), "boards", "boards")
            .await
    }

    /// Removes and purges, sweeping the files between the attempts a purge asks for.
    async fn remove_and_purge(&self) {
        let t = self.t();
        let plugins = &t.app.platform.plugins;
        plugins.remove(&admin(t), "boards").await.unwrap();
        let mut last = None;
        for _ in 0..3 {
            match self.purge().await {
                Ok(view) => {
                    assert_eq!(view.state, PluginState::Purged);
                    return;
                }
                Err(PluginsError::PurgeFailed) => {
                    self.sweep_files().await;
                    last = Some(PluginsError::PurgeFailed);
                }
                Err(other) => panic!("the purge failed: {other:?}"),
            }
        }
        panic!("the purge never finished: {last:?}");
    }
}

// ------------------------------------------------------------------------------------ states

#[tokio::test]
async fn boards_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    let t = w.t();
    let key = w.key.clone();

    // Enabled: the control values the checks below turn negative.
    assert_eq!(w.ref_state(&key).await, "active");
    assert!(
        w.search_refs("retro").await.contains(&key),
        "enabled: search finds the board"
    );
    assert_eq!(w.tools(&w.direct).await.len(), 11, "enabled: the tools");
    let comment = json!({"subject": key, "body_md": "Looks good"});
    w.maya("POST", "/api/v1/comments", Some(&comment), 201)
        .await;
    // Two proposals wait for review: an edit and a create.
    let edit = w
        .agent_call(
            &w.review,
            "boards_add_items",
            json!({"key": key, "items": [sticky("held")], "idempotency_key": "p-edit"}),
        )
        .await;
    let edit_key = ok_content(&edit)["proposal"].as_str().unwrap().to_owned();
    let create = w
        .agent_call(
            &w.review,
            "boards_create_board",
            json!({"title": "Held board", "idempotency_key": "p-create"}),
        )
        .await;
    let create_key = ok_content(&create)["proposal"].as_str().unwrap().to_owned();
    let boards = count(t, "SELECT count(*) FROM boards.board").await;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(t, "boards", state).await;
        let at = format!("{state:?}");

        // Routes.
        for (verb, uri, body) in [
            ("GET", "/api/v1/boards".to_owned(), None),
            ("GET", format!("/api/v1/boards/{key}"), None),
            ("GET", "/api/v1/board-folders".to_owned(), None),
            (
                "POST",
                "/api/v1/boards".to_owned(),
                Some(json!({"title": "No"})),
            ),
        ] {
            let (status, _, body) = w
                .api
                .call(Some(&w.api.maya), verb, &uri, body.as_ref())
                .await;
            assert_eq!(status, 404, "{at} {verb} {uri}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        // MCP: absent from the list, refused when called directly.
        assert!(w.tools(&w.direct).await.is_empty(), "{at}: tools listed");
        let called = w.agent_call(&w.direct, "boards_list", json!({})).await;
        assert!(
            called["result"]["isError"] == true || called.get("error").is_some(),
            "{at}: {called}"
        );
        // Search and refs.
        assert!(
            w.search_refs("retro")
                .await
                .iter()
                .all(|r| !r.starts_with("B-")),
            "{at}"
        );
        assert_eq!(w.ref_state(&key).await, "unavailable", "{at}");
        // Jobs and schedules are idle.
        assert!(w.boards_job_stays_idle().await, "{at}: a Boards job ran");
        // A comment on a B- key is unavailable and nothing is created.
        let before = count(t, "SELECT count(*) FROM shell.comment").await;
        let (status, _, body) = w
            .api
            .call(
                Some(&w.api.maya),
                "POST",
                "/api/v1/comments",
                Some(&comment),
            )
            .await;
        assert_eq!(status, 503, "{at}: {body}");
        assert_eq!(count(t, "SELECT count(*) FROM shell.comment").await, before);
        // Proposals of Boards cannot be applied: they stay as they were.
        for proposal in [&edit_key, &create_key] {
            let (status, body) = w.approve(proposal).await;
            assert!(
                status != 200 || body["state"] != "applied",
                "{at} {proposal}: {body}"
            );
            let state: String = sqlx::query_scalar(
                "SELECT state FROM shell.proposal WHERE number = split_part($1, '-', 2)::bigint",
            )
            .bind(proposal)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
            assert_ne!(state, "applied", "{at} {proposal}");
        }
        assert_eq!(
            count(t, "SELECT count(*) FROM boards.board").await,
            boards,
            "{at}"
        );
        // Home, Inbox and the review list answer.
        for uri in [
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
            "/api/v1/review/proposals",
        ] {
            w.maya("GET", uri, None, 200).await;
        }
        // Direct Files operations on the board's file are refused.
        let svc = wrapt_files::service(t.app.platform.files_deps());
        let cx = admin(t);
        let owner = key.parse().unwrap();
        assert!(svc.list_for_owner(&cx, &owner).await.is_err(), "{at}: list");
        assert!(svc.get(&cx, w.file).await.is_err(), "{at}: get");
        assert!(
            svc.download_url(&cx, w.file).await.is_err(),
            "{at}: download"
        );
        assert!(svc.delete(&cx, w.file).await.is_err(), "{at}: delete");
        let upload = svc
            .register_upload(
                &cx,
                RegisterUpload {
                    filename: "a.txt".to_owned(),
                    content_type: "text/plain".to_owned(),
                    size: 4,
                    sha256: None,
                    purpose: Purpose::Attachment,
                    owner_ref: key.clone(),
                },
            )
            .await;
        assert!(upload.is_err(), "{at}: upload");

        // Other modules.
        let task = w
            .maya(
                "POST",
                "/api/v1/tasks",
                Some(&json!({"title": format!("Task during {at}")})),
                201,
            )
            .await;
        assert!(task["key"].as_str().unwrap().starts_with("T-"), "{task}");
        let company = w
            .maya(
                "POST",
                "/api/v1/companies",
                Some(&json!({"name": format!("Acme {i} Example")})),
                201,
            )
            .await;
        w.maya(
            "GET",
            &format!("/api/v1/companies/{}", company["key"].as_str().unwrap()),
            None,
            200,
        )
        .await;
        let space = w
            .maya(
                "POST",
                "/api/v1/notes/spaces",
                Some(&json!({"name": format!("Space {i}"), "kind": "workspace"})),
                201,
            )
            .await;
        let page = w
            .maya(
                "POST",
                "/api/v1/notes",
                Some(&json!({"space_id": space["id"], "title": "Page", "markdown": "# Page"})),
                201,
            )
            .await;
        assert!(page["key"].as_str().unwrap().starts_with("N-"), "{page}");
    }

    // Enabled again: everything is back.
    force_state(t, "boards", PluginState::Enabled).await;
    assert_eq!(w.ref_state(&key).await, "active");
    assert_eq!(w.tools(&w.direct).await.len(), 11);
    w.maya("GET", &format!("/api/v1/boards/{key}"), None, 200)
        .await;
}

#[tokio::test]
async fn the_shell_processes_a_retained_boards_board_shared_event_with_boards_not_enabled() {
    let w = world().await;
    let t = w.t();
    let events = &t.app.platform.events;
    // Sharing writes `boards.board.shared` (the creation wrote one already).
    w.maya(
        "POST",
        &format!("/api/v1/boards/{}/members", w.key),
        Some(&json!({"principal": TOM.as_uuid(), "role": "editor"})),
        201,
    )
    .await;
    settle(&w.api).await;
    assert!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE type = 'boards.board.shared'"
        )
        .await
            > 0,
        "the feed holds the event"
    );
    let consumers: Vec<String> = events
        .consumer_names()
        .into_iter()
        .filter(|n| n.starts_with("shell."))
        .map(str::to_owned)
        .collect();
    assert!(!consumers.is_empty());
    for state in [
        PluginState::Disabled,
        PluginState::Maintenance,
        PluginState::Purged,
    ] {
        force_state(t, "boards", state).await;
        for consumer in &consumers {
            let report = wrapt_testkit::events::replay(events, t.test.db(), consumer)
                .await
                .unwrap();
            assert_eq!(
                report.parked[consumer.as_str()],
                0,
                "{state:?} {consumer}: {report:?}"
            );
            assert!(
                report.blocked.is_empty(),
                "{state:?} {consumer}: {report:?}"
            );
        }
        w.maya("GET", "/api/v1/inbox/items", None, 200).await;
    }
}

// ------------------------------------------------------------------------------- collaboration

struct Sock {
    stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Sock {
    async fn connect(
        addr: SocketAddr,
        cookie: &str,
    ) -> Result<Self, tokio_tungstenite::tungstenite::Error> {
        let mut request = format!("ws://{addr}/api/v1/boards/collab").into_client_request()?;
        request
            .headers_mut()
            .append("Origin", APP_ORIGIN.parse().unwrap());
        request
            .headers_mut()
            .append("Cookie", cookie.parse().unwrap());
        let (stream, _) = tokio_tungstenite::connect_async(request).await?;
        Ok(Self { stream })
    }

    /// Sends `join` for `doc` and reads until the document's `joined` or `closed` control.
    async fn join(&mut self, doc: Uuid) -> Value {
        let frame = wire::control_frame(doc, &json!({"t": "join"}));
        self.stream
            .send(Message::Binary(frame.into()))
            .await
            .unwrap();
        self.until(Duration::from_secs(10), |c| {
            matches!(c["t"].as_str(), Some("joined" | "closed"))
        })
        .await
        .expect("the join was answered")
    }

    /// Reads controls until `want` holds; `None` when the socket ended first.
    async fn until(&mut self, wait: Duration, want: impl Fn(&Value) -> bool) -> Option<Value> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let next = tokio::time::timeout(left, self.stream.next())
                .await
                .expect("a frame or the end arrives in time");
            match next {
                Some(Ok(Message::Binary(bytes))) => {
                    let frame = wire::parse_frame(&bytes).unwrap();
                    if frame.kind == FrameKind::Control {
                        let control: Value = serde_json::from_slice(frame.payload).unwrap();
                        if want(&control) {
                            return Some(control);
                        }
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
    }
}

async fn refused(addr: SocketAddr, cookie: &str) -> (u16, Value) {
    match Sock::connect(addr, cookie).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(res)) => {
            let body = res
                .body()
                .as_deref()
                .map(|b| serde_json::from_slice(b).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
            (res.status().as_u16(), body)
        }
        Err(other) => panic!("unexpected: {other:?}"),
        Ok(_) => (101, Value::Null),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_collaboration_socket_refuses_sessions_ends_open_ones_and_serves_again_after_enable() {
    let w = world().await;
    let t = w.t();
    let (addr, stop, serve) = support::serve_tcp(w.ext.clone()).await;
    let cookie = w.api.maya.cookie.clone();
    let epoch = || async { count(t, "SELECT epoch FROM boards.collab_leader WHERE id = 1").await };
    let led = epoch().await;

    let mut open = Sock::connect(addr, &cookie)
        .await
        .expect("enabled: connects");
    let joined = open.join(w.id).await;
    assert_eq!(joined["t"], "joined", "{joined}");
    assert_eq!(joined["read_only"], false);

    // Disable: the open session ends (access ended, not read-only) and new sockets get 404.
    t.app
        .platform
        .plugins
        .disable(&admin(t), "boards")
        .await
        .unwrap();
    // Either the document's `closed` control arrives or the socket ends; a session that only
    // went read-only would time out here.
    let _ = open
        .until(Duration::from_secs(30), |c| c["t"] == "closed")
        .await;
    let (status, body) = refused(addr, &cookie).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["module_code"], "plugin_unavailable", "{body}");
    // The leader survives: it still leads and the task runs.
    assert!(w.leader.alive());
    assert_eq!(epoch().await, led, "no election was lost");

    // Maintenance refuses too.
    t.app
        .platform
        .plugins
        .remove(&admin(t), "boards")
        .await
        .unwrap();
    assert_eq!(refused(addr, &cookie).await.0, 404);

    // Re-enable: a new session works (the gate opens on a spawned task, bounded wait).
    t.app
        .platform
        .plugins
        .enable(&admin(t), "boards")
        .await
        .unwrap();
    let mut again = None;
    for _ in 0..100 {
        if let Ok(sock) = Sock::connect(addr, &cookie).await {
            again = Some(sock);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut again = again.expect("a new session connects after the enable");
    let joined = again.join(w.id).await;
    assert_eq!(joined["t"], "joined", "{joined}");
    assert_eq!(joined["read_only"], false);
    assert!(w.leader.alive());
    stop.cancel();
    let _ = serve.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dirty_document_writes_no_update_row_after_the_purge_and_the_leader_survives() {
    let w = world().await;
    let t = w.t();
    // An edit through the leader leaves the document dirty until its next flush.
    let body = w
        .agent_call(
            &w.direct,
            "boards_add_items",
            json!({"key": w.key, "items": [sticky("late edit")], "idempotency_key": "dirty-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    w.remove_and_purge().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    for table in ["doc_update", "doc_snapshot", "board"] {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM boards.{table}")).await,
            0,
            "boards.{table} after the purge"
        );
    }
    assert!(w.leader.alive());
    assert_eq!(
        count(t, "SELECT count(*) FROM boards.collab_leader").await,
        1
    );
}

// --------------------------------------------------------------------------------------- purge

#[tokio::test]
async fn a_purge_deletes_every_row_file_and_document_and_keeps_tombstones_fence_and_leader_row() {
    let w = world().await;
    let t = w.t();
    // A version and a folder, so more tables hold rows.
    w.maya(
        "POST",
        &format!("/api/v1/boards/{}/versions", w.key),
        Some(&json!({"label": "First cut"})),
        201,
    )
    .await;
    w.maya(
        "POST",
        "/api/v1/board-folders",
        Some(&json!({"name": "Launch"})),
        201,
    )
    .await;
    assert!(count(t, "SELECT count(*) FROM boards.board").await > 0);
    assert!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'boards'"
        )
        .await
            > 0
    );
    w.remove_and_purge().await;
    assert_eq!(state_of(t, "boards").await, "purged");

    // Every table but the fence and the leader row is empty.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'boards' AND table_name NOT LIKE '\\_%' \
           AND table_name NOT IN ('purge_fence', 'collab_leader')",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert!(tables.len() > 5, "{tables:?}");
    for table in tables {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM boards.{table}")).await,
            0,
            "boards.{table}"
        );
    }
    assert_eq!(count(t, "SELECT count(*) FROM boards.purge_fence").await, 1);
    assert_eq!(
        count(t, "SELECT count(*) FROM boards.collab_leader").await,
        1
    );
    // The graph keeps the tombstone and clears the content.
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(w.id)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    assert_eq!(
        count(
            t,
            &format!(
                "SELECT count(*) FROM graph.link WHERE from_id = '{0}' OR to_id = '{0}'",
                w.id
            )
        )
        .await,
        0
    );
    // No search document, no file, no queued Boards job.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'boards'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM files.object WHERE key LIKE 'boards/board/%' AND status = 'ready'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'boards.%' \
             AND state IN ('available', 'retryable', 'scheduled')"
        )
        .await,
        0
    );
    // Unpublished outbox rows of Boards are gone.
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE type LIKE 'boards.%' AND published_at IS NULL"
        )
        .await,
        0
    );

    // A purged plugin cannot be purged again, over the service or REST.
    assert_eq!(w.purge().await.unwrap_err(), PluginsError::NotInMaintenance);
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.maya),
            "POST",
            "/api/v1/plugins/boards:purge",
            Some(&json!({"confirm": "boards"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
    // The handler itself is idempotent: a second run over nothing succeeds.
    let handler = t.app.platform.plugin_purges.get("boards").unwrap();
    for _ in 0..2 {
        handler
            .purge(wrapt_plugins_api::PurgeCtx {
                plugin: "boards",
                cx: &admin(t),
            })
            .await
            .unwrap();
    }
    n1_check::assert_the_previous_release_starts(&t.test, "boards").await;
}

async fn intake(t: &TestApp) -> Uuid {
    let identifiers = SubjectIdentifiers {
        kind: SubjectKind::ExternalPerson,
        user_ids: vec![],
        emails: vec!["rowan.vale@wrapt.example".to_owned()],
        names: vec![],
        handles: vec![],
        person_refs: vec![],
        visitor_ids: vec![],
        stripe_customer_ids: vec![],
        user_ids_by_namespace: Default::default(),
        anonymous_ids_by_namespace: Default::default(),
    };
    t.app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::ExternalPerson,
                identifiers,
                erase_mode: Some(EraseMode::Delete),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn the_purge_refusals_still_apply_to_boards() {
    let w = world().await;
    let t = w.t();
    force_state(t, "boards", PluginState::Maintenance).await;
    let blockers = || async {
        match w.purge().await {
            Err(PluginsError::PurgeBlocked(b)) => b,
            other => panic!("expected a blocked purge, got {other:?}"),
        }
    };
    // A privacy request.
    let request = intake(t).await;
    assert!(
        blockers()
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 }))
    );
    t.app
        .platform
        .privacy
        .reject(&admin(t), request, "not a real request")
        .await
        .unwrap();
    // A legal hold on a board.
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), &w.key, "litigation")
        .await
        .unwrap();
    assert!(
        blockers()
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count: 1 }))
    );
    assert!(count(t, "SELECT count(*) FROM boards.board").await > 0);
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    // Pending external deletions are the platform's check (plugin_maintenance covers it).
    assert_eq!(state_of(t, "boards").await, "maintenance");
}

#[tokio::test]
async fn a_failed_purge_leaves_the_data_and_the_fence_and_a_retry_finishes_it() {
    let w = world().await;
    let t = w.t();
    let plugins = &t.app.platform.plugins;
    plugins.remove(&admin(t), "boards").await.unwrap();
    // A legal hold on the board's file stops the purge after the fence is set.
    let svc = wrapt_files::service(t.app.platform.files_deps());
    svc.set_legal_hold(&admin(t), w.file, true).await.unwrap();
    assert_eq!(w.purge().await.unwrap_err(), PluginsError::PurgeFailed);
    assert_eq!(state_of(t, "boards").await, "maintenance");
    assert!(
        count(t, "SELECT count(*) FROM boards.board").await > 0,
        "data stays"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM boards.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the fence stays set"
    );
    // A running Boards job fails the purge too.
    svc.set_legal_hold(&admin(t), w.file, false).await.unwrap();
    {
        let jobs = t.app.platform.late_jobs.get().unwrap();
        let cx = Ctx::system("test", t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(
            &mut tx,
            JobDraft::new(wrapt_boards::AUTOVERSION_KIND, &json!({})),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind LIKE 'boards.%'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(w.purge().await.unwrap_err(), PluginsError::PurgeFailed);
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind LIKE 'boards.%'")
        .execute(t.test.admin())
        .await
        .unwrap();
    // The retry finishes (files need their sweep).
    let mut done = false;
    for _ in 0..3 {
        match w.purge().await {
            Ok(view) => {
                assert_eq!(view.state, PluginState::Purged);
                done = true;
                break;
            }
            Err(PluginsError::PurgeFailed) => w.sweep_files().await,
            Err(other) => panic!("{other:?}"),
        }
    }
    assert!(done, "the retry finished the purge");
    assert_eq!(count(t, "SELECT count(*) FROM boards.board").await, 0);
}

#[tokio::test]
async fn erasure_still_runs_under_the_fence_after_a_failed_purge_and_search_is_not_rebuilt() {
    let w = world().await;
    let t = w.t();
    // Boards text that names the person to erase, indexed while enabled.
    let body = w
        .agent_call(
            &w.direct,
            "boards_add_items",
            json!({"key": w.key, "items": [sticky("Ask Rowan Vale")], "idempotency_key": "rowan"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "applied", "{body}");
    settle(&w.api).await;
    t.app
        .platform
        .plugins
        .remove(&admin(t), "boards")
        .await
        .unwrap();
    let svc = wrapt_files::service(t.app.platform.files_deps());
    svc.set_legal_hold(&admin(t), w.file, true).await.unwrap();
    assert_eq!(w.purge().await.unwrap_err(), PluginsError::PurgeFailed);
    let fence = || async {
        count(
            t,
            "SELECT count(*) FROM boards.purge_fence WHERE purging_since IS NOT NULL",
        )
        .await
    };
    assert_eq!(fence().await, 1, "the failed purge left the fence set");

    // Search: documents removed while the fence is set are not rebuilt by the indexer.
    let search = wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: t.app.platform.db.clone(),
        graph: t.app.platform.graph.clone(),
        projects: None,
    });
    let system = Ctx::system("test", t.clock.clone());
    search.purge_module(&system, "boards").await.unwrap();
    wrapt_testkit::events::replay(
        &t.app.platform.events,
        t.test.db(),
        wrapt_search::CONSUMER_NAME,
    )
    .await
    .unwrap();
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'boards'"
        )
        .await,
        0,
        "the indexer did not recreate documents under the fence"
    );

    // Erasure of the named person runs under the fence and rewrites the board's text.
    let identifiers = SubjectIdentifiers {
        kind: SubjectKind::ExternalPerson,
        user_ids: vec![],
        emails: vec![],
        names: vec!["Rowan Vale".to_owned()],
        handles: vec![],
        person_refs: vec![],
        visitor_ids: vec![],
        stripe_customer_ids: vec![],
        user_ids_by_namespace: Default::default(),
        anonymous_ids_by_namespace: Default::default(),
    };
    let request = t
        .app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::ExternalPerson,
                identifiers,
                erase_mode: Some(EraseMode::Pseudonymize),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id;
    t.app
        .platform
        .privacy
        .verify(&admin(t), request)
        .await
        .unwrap();
    settle(&w.api).await;
    let task: String = sqlx::query_scalar(
        "SELECT status FROM privacy.request_task WHERE request_id = $1 AND module = 'boards'",
    )
    .bind(request)
    .fetch_one(t.test.admin())
    .await
    .expect("the request has a task for Boards' handler");
    assert_eq!(task, "done", "the erasure ran under the fence");
    assert_eq!(fence().await, 1, "the erasure left the fence alone");
}

#[tokio::test]
async fn a_stale_enable_clears_nothing_after_a_later_remove_and_purge() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let w = world().await;
    let t = w.t();
    t.app
        .platform
        .plugins
        .remove(&admin(t), "boards")
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable("boards", move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), "boards").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    // While the step is paused: the plugin is disabled, removed and purged.
    plugins.disable(&admin(t), "boards").await.unwrap();
    plugins.remove(&admin(t), "boards").await.unwrap();
    let mut done = false;
    for _ in 0..3 {
        match w.purge().await {
            Ok(_) => {
                done = true;
                break;
            }
            Err(PluginsError::PurgeFailed) => w.sweep_files().await,
            Err(other) => panic!("{other:?}"),
        }
    }
    assert!(done);
    assert!(!gate.module_enabled("boards"));
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("boards"), "the gate stays closed");
    assert_eq!(state_of(t, "boards").await, "purged");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM boards.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

#[tokio::test]
async fn enabling_boards_again_clears_the_fence_before_the_gate_opens() {
    let w = world().await;
    let t = w.t();
    force_state(t, "boards", PluginState::Maintenance).await;
    sqlx::query("UPDATE boards.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .enable(&admin(t), "boards")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Enabled);
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("boards") && waited < 100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("boards"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM boards.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0,
        "the fence is clear once the gate is open"
    );
}
