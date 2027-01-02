//! Three projects, a program that says it is Tasks, and whoever it speaks for.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_plugin_link::wire::CORE;
use wrapt_plugin_link::{Call, Caller, Guard, Link, Sealer, Side, SocketDir, StartKey, socket};
use wrapt_plugin_sdk::manifest::{Options, parse_with};
use wrapt_projects_api::{NewProject, ProjectId, ProjectRole, ProjectsService};

use crate::support::integrations::{Api, Session};
use crate::support::{MAYA, TOM};

/// Every permission that opens a path.
pub(super) const ALL: &[&str] = &[
    "tasks:read",
    "people:read",
    "projects:read",
    "files:read",
    "files:write",
    "comments:read",
    "search:read",
    "github:read",
    "views:read",
    "links:read",
    "review:write",
    "inbox:write",
];

/// Whom the program speaks for.
pub(super) enum Who<'a> {
    /// Nobody: it works for itself.
    Itself,
    /// This caller sent it a request just now.
    Asking(&'a Ctx),
    /// It named them.
    Named(&'a Ctx),
    /// The text it was given.
    Text(&'a str),
}

/// The program's end of the link, with the server's other end.
pub(super) struct Program {
    link: Link,
    sealer: Sealer,
    clock: Arc<dyn Clock>,
    answers: tokio::task::JoinHandle<()>,
    _sockets: SocketDir,
}

impl Drop for Program {
    fn drop(&mut self) {
        self.answers.abort();
    }
}

impl Program {
    /// A program whose administrator accepted these permissions, and the settings and contracts
    /// of Tasks.
    pub(super) fn new(api: &Api, scopes: &[&str], classes: &[&str]) -> Self {
        let manifest = json!({
            "plugin": {
                "id": "tasks", "name": "Tasks", "version": "1.0.0", "kind": "module",
                "tier": "process", "license": "Apache-2.0", "description": "Not the real one.",
                "repository": "https://git.example/wrapt-plugins/tasks", "removable": true,
            },
            "compat": {"wrapt": ">=0.1, <2", "plugin_api": "1"},
            "process": {"program": "tasks", "protocol": 0, "paths": ["/api/v1/tasks"]},
            "database": {"oldest_program": "1.0.0", "key_prefixes": ["T"]},
            "permissions": {
                "scopes": scopes, "data_classes": classes, "settings": ["tasks.github"],
            },
            "uses": {"contracts": {"directory": 1, "boards": 1}},
        });
        let options = Options { first_party: true };
        let manifest = parse_with(&manifest.to_string(), &options).unwrap();
        let clock: Arc<dyn Clock> = api.t.clock.clone();
        let sockets = SocketDir::create(&std::env::temp_dir().join("wrapt-asks")).unwrap();
        let (key, sealer) = (StartKey::generate(), Sealer::new("tasks"));
        let guard = Guard::of_wrapt(key.clone(), sealer.clone(), clock.clone());
        let programs = api.t.app.platform.plugins.process_plugins().unwrap();
        let router = programs
            .core()
            .router(&manifest, &sealer)
            .layer(axum::middleware::from_fn_with_state(guard, Guard::check));
        let listener = socket::listen(&sockets.core()).unwrap();
        Self {
            link: Link::new(sockets.core(), key, Side::Plugin, clock.clone()),
            sealer,
            clock,
            answers: tokio::spawn(async move { axum::serve(listener, router).await.unwrap() }),
            _sockets: sockets,
        }
    }

    /// The text Wrapt gives the program for a caller.
    pub(super) fn sealed(&self, cx: &Ctx, asks: bool) -> String {
        let now = self.clock.now();
        let caller = Caller {
            asked_at: asks.then_some(now),
            ..Caller::of(cx)
        };
        self.sealer.seal(&caller, now)
    }

    /// What is in a text.
    pub(super) fn opened(&self, text: &str) -> Caller {
        self.sealer.open(text, self.clock.now()).unwrap()
    }

    /// Asks `/_core/v0/<path>`, for the first time.
    pub(super) async fn ask(&self, who: Who<'_>, path: &str, input: Value) -> (u16, Value) {
        let key = Uuid::new_v4().to_string();
        self.ask_with(Some(&key), who, path, input).await
    }

    /// Asks with this key.
    pub(super) async fn ask_with(
        &self,
        key: Option<&str>,
        who: Who<'_>,
        path: &str,
        input: Value,
    ) -> (u16, Value) {
        let sealed = match who {
            Who::Itself => None,
            Who::Asking(cx) => Some(self.sealed(cx, true)),
            Who::Named(cx) => Some(self.sealed(cx, false)),
            Who::Text(text) => Some(text.to_owned()),
        };
        let target = format!("{CORE}/{path}");
        let mut call = Call::post(&target, &input).caller(sealed.as_deref());
        call.idempotency = key;
        let answer = self
            .link
            .send(call.timeout(std::time::Duration::from_secs(60)))
            .await
            .unwrap();
        let body = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
        (answer.status.as_u16(), body)
    }

    /// An answer that is there.
    pub(super) async fn ok(&self, who: Who<'_>, path: &str, input: Value) -> Value {
        let (status, mut body) = self.ask(who, path, input).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(body.get("error").is_none(), "{path}: {body}");
        body["ok"].take()
    }

    /// Why there is none: the service's own error.
    pub(super) async fn error(&self, who: Who<'_>, path: &str, input: Value) -> String {
        let (status, body) = self.ask(who, path, input).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert!(body.get("error").is_some(), "{path}: {body}");
        body["error"].to_string()
    }

    /// Why Wrapt does not take the question: the status and the code.
    pub(super) async fn refused(&self, who: Who<'_>, path: &str, input: Value) -> (u16, String) {
        let (status, body) = self.ask(who, path, input).await;
        assert_ne!(status, 200, "{path}: {body}");
        (status, body["code"].as_str().unwrap_or_default().to_owned())
    }
}

pub(super) struct World {
    pub api: Api,
    /// Maya and Tom are in it.
    pub here: Uuid,
    /// Only Maya is.
    pub there: Uuid,
    /// Both are, and Tasks is off.
    pub without: Uuid,
}

impl World {
    pub(super) async fn new() -> Self {
        Self::of(Api::new_with_files(&[]).await).await
    }

    pub(super) async fn of(api: Api) -> Self {
        let platform = &api.t.app.platform;
        let system = Ctx::system("test", api.t.clock.clone());
        let isolation = wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap();
        platform
            .settings
            .write_guarded(&system, isolation, json!(true))
            .await
            .unwrap();
        let admin = crate::support::session_cx(&api.t, MAYA, Role::Admin, 0);
        let mut ids: Vec<ProjectId> = Vec::new();
        for (slug, name) in [("here", "Here"), ("there", "There"), ("without", "Without")] {
            let new = NewProject {
                slug: slug.to_owned(),
                name: name.to_owned(),
                description: String::new(),
                currency: None,
            };
            let made = platform.projects.create(&admin, new).await.unwrap();
            ids.push(made.id);
        }
        for project in [ids[0], ids[2]] {
            let member = platform
                .projects
                .add_member(&admin, project, TOM, ProjectRole::Member);
            member.await.unwrap();
        }
        platform
            .projects
            .set_module(&admin, ids[2], "tasks", false)
            .await
            .unwrap();
        platform.identity.evict_cached_all();
        Self {
            here: ids[0].as_uuid(),
            there: ids[1].as_uuid(),
            without: ids[2].as_uuid(),
            api,
        }
    }

    /// Gives somebody a data class.
    pub(super) async fn grant(&self, user: UserId, class: &str) {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
               granted_by, granted_at) \
             VALUES (gen_random_uuid(), 'user', $1, $2, 'A test', $1, now())",
        )
        .bind(user.as_uuid())
        .bind(class)
        .execute(self.api.t.test.admin())
        .await
        .unwrap();
        self.api.t.app.platform.identity.evict_cached_all();
    }

    /// Somebody in their browser, with the rights they have now.
    pub(super) async fn cx(&self, user: UserId) -> Ctx {
        self.cx_with(user, |p| p).await
    }

    pub(super) async fn cx_with(
        &self,
        user: UserId,
        change: impl FnOnce(Principal) -> Principal,
    ) -> Ctx {
        let identity = &self.api.t.app.platform.identity;
        let mut found = identity
            .principals_for(&[user], PrincipalKind::Session)
            .await
            .unwrap();
        let principal = change(found.remove(&user).flatten().unwrap());
        let clock: Arc<dyn Clock> = self.api.t.clock.clone();
        Ctx::builder(Actor::User { user_id: user }, principal, clock)
            .build()
            .unwrap()
    }

    /// A request in the browser of `who`, which works.
    pub(super) async fn rest(&self, who: &Session, verb: &str, uri: &str, body: Value) -> Value {
        let body = (verb != "GET").then_some(body);
        let (status, _, answer) = self.api.call(Some(who), verb, uri, body.as_ref()).await;
        assert!(
            (200..300).contains(&status),
            "{verb} {uri}: {status} {answer}"
        );
        answer
    }

    /// Maya's new task in a project; its key and id.
    pub(super) async fn task(&self, title: &str, project: &str) -> (String, Uuid) {
        let new = json!({"title": title, "project": project});
        let made = self
            .rest(&self.api.maya, "POST", "/api/v1/tasks", new)
            .await;
        let id = made["id"].as_str().unwrap().parse().unwrap();
        (made["key"].as_str().unwrap().to_owned(), id)
    }

    /// Maya's new note in a project; its key and id.
    pub(super) async fn note(&self, title: &str, project: &str) -> (String, Uuid) {
        let space =
            json!({"name": format!("Space of {title}"), "kind": "workspace", "project": project});
        let space = self
            .rest(&self.api.maya, "POST", "/api/v1/notes/spaces", space)
            .await;
        let new = json!({"title": title, "space_id": space["id"], "markdown": "Fictional."});
        let made = self
            .rest(&self.api.maya, "POST", "/api/v1/notes", new)
            .await;
        let id = made["id"].as_str().unwrap().parse().unwrap();
        (made["key"].as_str().unwrap().to_owned(), id)
    }

    /// A file of a record.
    pub(super) async fn file(&self, module: &str, kind: &str, of: (&str, Uuid), name: &str) {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, \
               purpose, filename, content_type, size_bytes, status, created_by, created_at, \
               updated_at, ready_at) \
             VALUES ($1, 'bucket', $2, $3, $4, $5, 'attachment', $6, 'application/pdf', 10, \
               'ready', $7, now(), now(), now())",
        )
        .bind(id)
        .bind(format!("{module}/{kind}/{}/{id}/v1", of.1))
        .bind(of.0)
        .bind(of.1)
        .bind(format!("{module}/{kind}/{}/", of.1))
        .bind(name)
        .bind(MAYA.as_uuid())
        .execute(self.api.t.test.admin())
        .await
        .unwrap();
    }

    pub(super) async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }
}
