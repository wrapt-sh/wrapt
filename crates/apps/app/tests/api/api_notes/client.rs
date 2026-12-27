//! Browser sessions against the assembled app, with responses checked against the generated
//! OpenAPI document.

use axum::body::Body;
use axum::http::{HeaderMap, Request, header};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_http::HttpApp;
use wrapt_identity::{SeedUser, SignInMethod, StartSession};

use crate::support::spec::Spec;
use crate::support::{
    APP_ORIGIN, MAYA, TOM, TestApp, app_with, authenticate, http_app, load_fixture_people, send,
};

/// A fictional member, in addition to Maya (admin) and Tom (member).
pub const ANN: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d003));
/// A fictional guest.
pub const GUS: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d004));

pub const SPACES: &str = "/api/v1/notes/spaces";
pub const SPACE: &str = "/api/v1/notes/spaces/{id}";
pub const ARCHIVE: &str = "/api/v1/notes/spaces/{id}:archive";
pub const MEMBERS: &str = "/api/v1/notes/spaces/{id}/members";
pub const MEMBER: &str = "/api/v1/notes/spaces/{id}/members/{user_id}";

pub struct Browser {
    pub cookie: String,
    pub csrf: String,
}

/// What the app answered.
pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Reply {
    pub fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or("")
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).unwrap().to_str().unwrap()
    }
}

pub struct Api {
    pub t: TestApp,
    pub app: HttpApp,
    pub spec: Spec,
    pub maya: Browser,
    pub tom: Browser,
    pub ann: Browser,
    pub gus: Browser,
}

impl Api {
    pub async fn new() -> Self {
        Self::from(app_with(vec![]).await).await
    }

    /// The app with the files service configured (a fictional S3 endpoint: uploads are
    /// registered and presigned, never sent).
    pub async fn with_files() -> Self {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        crate::support::grant_platform_roles(&test).await;
        let mut cfg = crate::support::config(&test, &[]);
        let mut files = wrapt_files::FilesConfig::new("fictional-notes-test");
        files.s3 = Some(
            serde_json::from_value(serde_json::json!({
                "endpoint": "https://storage.wrapt.example",
                "region": "fictional",
                "access_key_id": "fictional-access",
                "secret_access_key": "fictional-secret"
            }))
            .unwrap(),
        );
        cfg.files = Some(files);
        let t = crate::support::build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
        Self::from(t).await
    }

    async fn from(t: TestApp) -> Self {
        load_fixture_people(&t).await;
        t.app
            .platform
            .identity
            .seed_users(&[
                SeedUser {
                    id: ANN,
                    email: "ann@wrapt.example",
                    handle: "@ann",
                    display_name: "Ann Fictional",
                    role: wrapt_core::principal::Role::Member,
                },
                SeedUser {
                    id: GUS,
                    email: "gus@wrapt.example",
                    handle: "@gus",
                    display_name: "Gus Fictional",
                    role: wrapt_core::principal::Role::Guest,
                },
            ])
            .await
            .unwrap();
        // Pages are graph entities: the prefixes must be in the database, as a server's startup
        // leaves them.
        let system = wrapt_core::Ctx::system("notes.api_tests", t.app.platform.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &system)
            .await
            .unwrap();
        let app = http_app(&t);
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        // The registered job kinds and queues are in the database, as a server's startup leaves
        // them (a flush enqueues `notes.project`).
        t.app
            .jobs
            .sync(t.test.db(), &system, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        let maya = login(&t, &app, MAYA).await;
        let tom = login(&t, &app, TOM).await;
        let ann = login(&t, &app, ANN).await;
        let gus = login(&t, &app, GUS).await;
        Self {
            t,
            app,
            spec,
            maya,
            tom,
            ann,
            gus,
        }
    }

    /// Sends the request and checks the JSON answer against the document at `template`.
    pub async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            builder = builder
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf);
        }
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = match body {
            Some(json) => {
                let bytes = serde_json::to_vec(&json).unwrap();
                builder
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len())
                    .body(Body::from(bytes))
                    .unwrap()
            }
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_owned());
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let is_json = content_type.as_deref().is_some_and(|t| t.ends_with("json"));
        let body = if bytes.is_empty() {
            Value::Null
        } else if is_json {
            serde_json::from_slice(&bytes).unwrap()
        } else {
            // A document such as an export: kept as text.
            Value::String(String::from_utf8(bytes.to_vec()).unwrap())
        };
        if let (Some(content_type), false, true) = (content_type, body.is_null(), is_json) {
            self.spec
                .check(method, template, status, &content_type, &body);
        }
        Reply {
            status,
            headers,
            body,
        }
    }

    pub async fn list(&self, who: &Browser) -> Vec<Value> {
        let reply = self.call(who, "GET", SPACES, SPACES, &[], None).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        reply.body["items"].as_array().unwrap().clone()
    }

    pub async fn create(&self, who: &Browser, name: &str, kind: &str) -> Reply {
        self.call(
            who,
            "POST",
            SPACES,
            SPACES,
            &[],
            Some(serde_json::json!({"name": name, "kind": kind})),
        )
        .await
    }

    pub async fn add_member(&self, who: &Browser, space: &str, user: UserId, role: &str) -> Reply {
        self.call(
            who,
            "POST",
            MEMBERS,
            &format!("/api/v1/notes/spaces/{space}/members"),
            &[],
            Some(serde_json::json!({"user_id": user, "role": role})),
        )
        .await
    }

    /// The principal ids the app resolves for `who`'s session now.
    pub async fn principal_ids(&self, who: &Browser) -> Vec<Uuid> {
        authenticate(&self.t, &who.cookie)
            .await
            .principal
            .principal_ids
            .clone()
    }
}

/// Starts a session for `user` through identity (the development form signs in the two dev users
/// only) and reads its CSRF token the way the SPA gets it.
async fn login(t: &TestApp, _app: &HttpApp, user: UserId) -> Browser {
    let session = t
        .app
        .platform
        .identity
        .start_session(StartSession::new(user, SignInMethod::Dev))
        .await
        .unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// The body of a `Reply` as JSON text for failure messages.
pub fn show(reply: &Reply) -> String {
    format!("{} {}", reply.status, reply.body)
}

/// A block a test appends to a page's document.
pub struct Block {
    pub kind: &'static str,
    pub level: Option<i64>,
    pub id: &'static str,
    pub text: String,
    /// A mention of `@handle` after the text.
    pub mention: Option<&'static str>,
}

impl Block {
    pub fn heading(id: &'static str, level: i64, text: &str) -> Self {
        Self {
            kind: "heading",
            level: Some(level),
            id,
            text: text.to_owned(),
            mention: None,
        }
    }

    pub fn mentioning(id: &'static str, text: &str, handle: &'static str) -> Self {
        Self {
            mention: Some(handle),
            ..Self::paragraph(id, text)
        }
    }

    pub fn paragraph(id: &'static str, text: &str) -> Self {
        Self {
            kind: "paragraph",
            level: None,
            id,
            text: text.to_owned(),
            mention: None,
        }
    }
}

impl Api {
    /// Turns the `notes.enabled` gate on or off for everyone and reloads the settings.
    pub async fn gate(&self, on: bool) {
        let value = serde_json::json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('notes.enabled', $1, 1, $2, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                version = settings.value.version + 1",
        )
        .bind(value)
        .bind(serde_json::json!({"type": "user", "user_id": MAYA}))
        .bind(self.t.app.platform.clock.now())
        .execute(self.t.test.admin())
        .await
        .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }

    /// Runs the event consumers until nothing is left.
    pub async fn drain_events(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }

    /// Runs every due job; delayed jobs move the manual clock to their due time.
    pub async fn run_jobs(&self) -> wrapt_testkit::jobs::DrainReport {
        wrapt_testkit::jobs::drain_until_idle(
            &self.t.app.jobs,
            &self.t.app.platform.db,
            wrapt_testkit::jobs::DrainOptions::new().with_clock(self.t.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// A workspace space made by Maya.
    pub async fn space(&self, name: &str) -> String {
        let reply = self.create(&self.maya, name, "workspace").await;
        assert_eq!(reply.status, 201, "{}", show(&reply));
        reply.body["id"].as_str().unwrap().to_owned()
    }

    /// Creates a page with a Markdown body; returns the reply.
    pub async fn new_page(&self, who: &Browser, space: &str, title: &str, markdown: &str) -> Reply {
        let reply = self
            .call(
                who,
                "POST",
                "/api/v1/notes",
                "/api/v1/notes",
                &[],
                Some(serde_json::json!({"space_id": space, "title": title, "markdown": markdown})),
            )
            .await;
        assert_eq!(reply.status, 201, "{}", show(&reply));
        reply
    }

    /// Writes a flush of `by` that appends `blocks` to the page's document and runs the
    /// production projection trigger, as the collaboration actor does. Returns the sequence.
    pub async fn flush_blocks(&self, note: Uuid, by: UserId, blocks: &[Block]) -> i64 {
        use wrapt_notes::collab::wire::yrs::{
            ClientID, Doc, Options, Transact, Xml, XmlElementPrelim, XmlFragment, XmlTextPrelim,
        };
        use wrapt_notes::collab::{FlushEvent, ProjectionTrigger};

        let doc = Doc::with_options(Options::with_client_id(ClientID::new(
            0x00c0_ffee + u64::from(rand_suffix()),
        )));
        let fragment = doc.get_or_insert_xml_fragment("default");
        let update = {
            let mut txn = doc.transact_mut();
            for block in blocks {
                let element = fragment.push_back(&mut txn, XmlElementPrelim::empty(block.kind));
                element.insert_attribute(&mut txn, "id", block.id);
                if let Some(level) = block.level {
                    element.insert_attribute(&mut txn, "level", level);
                }
                element.push_back(&mut txn, XmlTextPrelim::new(block.text.as_str()));
                if let Some(handle) = block.mention {
                    let mention = element.push_back(&mut txn, XmlElementPrelim::empty("mention"));
                    mention.insert_attribute(&mut txn, "handle", handle);
                }
            }
            txn.encode_update_v1()
        };
        let platform = &self.t.app.platform;
        let cx = wrapt_core::Ctx::system("notes.collab", platform.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&platform.db, wrapt_notes::SCHEMA, &cx)
            .await
            .unwrap();
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
             VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
        )
        .bind(note)
        .bind(&update)
        .bind(by.as_uuid())
        .bind(platform.clock.now())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        wrapt_notes::JobTrigger::new(platform.late_jobs.clone())
            .after_flush(
                &mut tx,
                &FlushEvent {
                    note_id: note,
                    doc_seq: seq,
                    human: true,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        seq
    }

    /// Runs the projection jobs a flush enqueued (they wait 2 s) and the event consumers.
    pub async fn project(&self) {
        let report = self.run_jobs().await;
        assert_eq!(report.discarded + report.retried, 0, "{report:?}");
        self.drain_events().await;
    }
}

fn rand_suffix() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed) * 7919
}
