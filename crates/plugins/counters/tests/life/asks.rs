//! What a program asks Wrapt: through the runtime, as a plugin's code does. What each path gives
//! away and to whom is tested beside the server (`plugin_asks` in the tests of `wrapt-app`).
//!
//! The program of these tests is the test binary itself, running [`a_program_that_asks`]. It does
//! what a request tells it: at once, or in a job in the name of anybody.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use futures_util::future::BoxFuture;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::refs::{Prefix, Ref};
use wrapt_core::remote::Lost;
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_db::{Schema, Tx};
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, ModuleEvents, Subject};
use wrapt_graph::{Acl, ModuleGraph, NewEntity, PrefixSpec};
use wrapt_http::{ApiRouter, Json};
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, QueueSpec};
use wrapt_plugin_link::caller::Credential;
use wrapt_plugin_link::wire::{CORE, ResolveActor, ResolvedActor};
use wrapt_plugin_link::{Call, Caller, Guard, Link, Sealer, Side, SocketDir, StartKey, socket};
use wrapt_plugin_runtime::{Host, PluginBuilder, Provided};
use wrapt_settings::SettingKey;
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};

use crate::world::{ID, Version, Who, World};

/// Where the program writes what it heard in its jobs.
const FOLDER: &str = "ASKS";
/// Which of the three plugins it is.
const IS: &str = "ASKS_AS";
/// It may do less than Counters, which it asks.
const OTHER: &str = "tally";
/// It asks the other one.
const FIRST: &str = "relay";

const EMPTIED: &str = "counters.counter.emptied";
const FILLED: &str = "counters.counter.filled";
const PROJECT: &str = "projects.project.created";
const LOW: &str = "counters.low";
const STEP: SettingKey<i64> = SettingKey::new("counters.largest_step", || 1000);

/// What an order says whose job has to be repeated.
const AGAIN: &str = "once more";

const fn job(kind: &'static str, queue: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue,
        max_attempts: 1,
        timeout: Duration::from_secs(120),
        critical: false,
    }
}

/// What the program is told to do.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Order {
    what: String,
    #[serde(default)]
    with: Value,
    /// In a job for this person, or for nobody when it is nil. The answer goes into a file.
    #[serde(default)]
    later: Option<Uuid>,
}

// ---------------------------------------------------------------- the contract

#[derive(Debug, thiserror::Error, Serialize, Deserialize)]
#[error("{0}")]
struct NotSeen(String);

impl From<Lost> for NotSeen {
    fn from(lost: Lost) -> Self {
        Self(format!("{lost:?}"))
    }
}

#[wrapt_core::contract(remote = "counters")]
#[async_trait]
trait Seen: Send + Sync {
    /// Who asks, and what this plugin learns in their name.
    async fn seen(&self, cx: &Ctx, about: &[Ref]) -> Result<Value, NotSeen>;

    /// Writes: puts an item with this title into the Inbox of Tom.
    async fn noted(&self, cx: &Ctx, title: &str) -> Result<Value, NotSeen>;
}

struct Sees(Host);

#[async_trait]
impl Seen for Sees {
    async fn seen(&self, cx: &Ctx, about: &[Ref]) -> Result<Value, NotSeen> {
        let found = self.0.records().resolve(cx, about).await;
        let found = found.map_err(|e| NotSeen(e.to_string()))?;
        let who = cx.principal();
        let scopes = who
            .scopes
            .iter()
            .flat_map(wrapt_core::principal::ScopeSet::iter);
        Ok(json!({
            "user": who.user_id,
            "plugin": who.plugin_id,
            "through": who.came_through,
            "system": who.is_system(),
            "administrator": wrapt_authz::require_admin(who).is_ok(),
            "scopes": scopes.map(ToString::to_string).collect::<Vec<_>>(),
            "titles": found.iter().map(|r| r.title.clone()).collect::<Vec<_>>(),
        }))
    }

    async fn noted(&self, _: &Ctx, title: &str) -> Result<Value, NotSeen> {
        let mut draft = item(vec![UserId::from_uuid(person(1))], None);
        draft.title = title.to_owned();
        let own = Ctx::system("noted", self.0.clock.clone());
        let raised = self.0.inbox().raise(&own, draft).await;
        serde_json::to_value(raised.map_err(|e| NotSeen(e.to_string()))?)
            .map_err(|e| NotSeen(e.to_string()))
    }
}

#[wrapt_core::contract(remote = "tally_calls")]
#[async_trait]
trait Passes: Send + Sync {
    /// What Counters answers when this plugin asks it.
    async fn pass(&self, cx: &Ctx, about: &[Ref]) -> Result<Value, NotSeen>;
}

#[async_trait]
impl Passes for Sees {
    async fn pass(&self, cx: &Ctx, about: &[Ref]) -> Result<Value, NotSeen> {
        let counters = RemoteSeen::new(self.0.contracts());
        counters.seen(cx, about).await
    }
}

// ---------------------------------------------------------------- the program

#[derive(Clone)]
struct Program {
    host: Host,
    folder: PathBuf,
}

#[derive(Serialize, schemars::JsonSchema)]
struct Changed {
    name: String,
}

fn text(error: impl std::fmt::Debug) -> String {
    format!("{error:?}")
}

fn of<T: serde::de::DeserializeOwned>(with: &Value) -> Result<T, String> {
    T::deserialize(with).map_err(text)
}

fn answer(answer: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(answer).map_err(text)
}

impl Program {
    async fn work(&self, cx: &Ctx, order: &Order) -> Result<Value, String> {
        let (host, with) = (&self.host, &order.with);
        let word = with.as_str().unwrap_or_default();
        match order.what.as_str() {
            "person" => {
                let id: UserId = of(with)?;
                answer(
                    host.people()
                        .person(id)
                        .await
                        .map_err(text)?
                        .map(|p| p.handle),
                )
            }
            "rights" => {
                let id: UserId = of(with)?;
                let (people, ids) = (host.people(), [id]);
                let found = people.principals_for(&ids, PrincipalKind::Session);
                let found = found.await.map_err(text)?;
                let found = found.get(&id).cloned().flatten().ok_or("nobody")?;
                answer(json!({"role": found.role, "plugin": found.plugin_id}))
            }
            "zone" => {
                let id: UserId = of(with)?;
                answer(host.time_zones().time_zone(id).await.map_err(text)?)
            }
            "project" => {
                let found = host.projects().find(word).await.map_err(text)?;
                answer(found.map(|p| p.project.name))
            }
            "files" => {
                let owner: Ref = word.parse().map_err(text)?;
                answer(
                    host.files()
                        .list_for_owner(cx, &owner)
                        .await
                        .map_err(text)?,
                )
            }
            "github" => {
                let found = host.github().pull_request(cx, word, 7).await;
                answer(found.map_err(text)?)
            }
            "view" => {
                let found = host.saved_views().read(cx, "counters", word).await;
                answer(found.map_err(text)?)
            }
            "titles" => {
                let refs: Vec<Ref> = of(with)?;
                let found = host.records().resolve(cx, &refs).await.map_err(text)?;
                answer(found.into_iter().map(|r| r.title).collect::<Vec<_>>())
            }
            "raise" => {
                let draft = item(of(with)?, None);
                answer(host.inbox().raise(cx, draft).await.map_err(text)?)
            }
            // Raises two items. The first attempt ends after that, as a program that is stopped.
            "attempt" => {
                for _ in 0..2 {
                    let draft = item(of(with)?, None);
                    host.inbox().raise(cx, draft).await.map_err(text)?;
                }
                let before = self.folder.join("attempted");
                if before.exists() {
                    return answer("again");
                }
                std::fs::write(before, "").unwrap();
                Err(AGAIN.to_owned())
            }
            // The author names the work.
            "named" => {
                let work = async || {
                    let draft = item(vec![UserId::from_uuid(person(1))], None);
                    host.inbox().raise(cx, draft).await.map_err(text)
                };
                wrapt_plugin_runtime::with_key(word, work()).await?;
                answer(wrapt_plugin_runtime::with_key(word, work()).await?)
            }
            "setting" => {
                let written = host.write_setting("counters.largest_step", with.clone());
                answer(written.await.map_err(text)?)
            }
            // Reads a setting that the manifest does not name.
            "unlisted" => answer(host.settings.entry(word).map(|e| e.effective)),
            "emptied" => self.counter(cx, word).await,
            "filled" => {
                let (key, id): (String, Uuid) = of(with)?;
                let mut tx = Tx::begin(&host.db, host.schema.clone(), cx)
                    .await
                    .map_err(text)?;
                self.says(&mut tx, FILLED, &key, id).await?;
                tx.commit().await.map_err(text)?;
                answer(())
            }
            "other" => {
                let about: Vec<Ref> = of(with)?;
                let counters = RemoteSeen::new(host.contracts());
                counters.seen(cx, &about).await.map_err(text)
            }
            "pass" => {
                let about: Vec<Ref> = of(with)?;
                let tally = RemotePasses::new(host.contracts());
                tally.pass(cx, &about).await.map_err(text)
            }
            other => Err(format!("what is {other}")),
        }
    }

    /// A new counter that is empty.
    async fn counter(&self, cx: &Ctx, name: &str) -> Result<Value, String> {
        let (host, id) = (&self.host, Uuid::now_v7());
        let mut tx = Tx::begin(&host.db, host.schema.clone(), cx)
            .await
            .map_err(text)?;
        let record = NewEntity {
            id,
            prefix: Prefix::new("CNT"),
            title: name.to_owned(),
            chip_state: None,
            acl: Acl::org(),
        };
        let key = host.graph.register_entity(&mut tx, record).await;
        let key = key.map_err(text)?.to_string();
        self.says(&mut tx, EMPTIED, &key, id).await?;
        tx.commit().await.map_err(text)?;
        answer((key, id))
    }

    async fn says(
        &self,
        tx: &mut Tx,
        event: &'static str,
        key: &str,
        id: Uuid,
    ) -> Result<(), String> {
        let subject = Subject {
            reference: key.parse().map_err(text)?,
            id,
            version: None,
        };
        let payload = Changed {
            name: key.to_owned(),
        };
        let event = EventDraft::new(event, subject, &payload, AclSnapshot::org()).map_err(text)?;
        self.host.events.emit(tx, event).await.map_err(text)?;
        Ok(())
    }

    async fn order(&self, cx: &Ctx, order: Order) -> Result<Value, String> {
        let Some(user) = order.later else {
            return self.work(cx, &order).await;
        };
        // A plugin's code can write down any actor it likes for its own job.
        let host = &self.host;
        let cx = if user.is_nil() {
            Ctx::system("asks", host.clock.clone())
        } else {
            let user_id = UserId::from_uuid(user);
            let principal = Principal::new(user_id, Role::Admin, PrincipalKind::Session);
            Ctx::builder(Actor::User { user_id }, principal, host.clock.clone())
                .build()
                .map_err(text)?
        };
        let mut tx = Tx::begin(&host.db, host.schema.clone(), &cx)
            .await
            .map_err(text)?;
        let kind = format!("{}.ask", host.schema.name());
        let job = JobDraft::new(
            kind.leak(),
            &Order {
                later: None,
                ..order
            },
        );
        let jobs = host.jobs.get().ok_or("no jobs")?;
        jobs.enqueue(&mut tx, job).await.map_err(text)?;
        tx.commit().await.map_err(text)?;
        Ok(Value::Null)
    }
}

struct Later(Program);

impl JobHandler for Later {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let order: Order = cx.args()?;
            let answer = self.0.work(cx.cx(), &order).await;
            if answer.as_ref().is_err_and(|why| why == AGAIN) {
                return Err(JobError::snooze(Duration::from_millis(100)));
            }
            let answer = answer.unwrap_or_else(Value::from);
            let to = self.0.folder.join("answer");
            std::fs::write(to.with_extension("part"), answer.to_string()).unwrap();
            std::fs::rename(to.with_extension("part"), to).unwrap();
            Ok(())
        })
    }
}

fn item(recipients: Vec<UserId>, about: Option<Ref>) -> InboxDraft {
    InboxDraft {
        project_id: None,
        type_id: LOW.to_owned(),
        recipients,
        subject_ref: about,
        source_ref: None,
        title: "Low".to_owned(),
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Open,
        dedupe_key: None,
        test: false,
    }
}

/// An empty counter is for whoever emptied it, a new project for who made it.
struct Empty;

impl InboxDescriber for Empty {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        let about = (event.event_type == EMPTIED).then(|| event.subject_ref.clone());
        vec![item(vec![event.actor.user_id()], about)]
    }
}

struct Still;

#[async_trait]
impl ConditionCheck for Still {
    async fn still_true(&self, _: &Ctx, _: &ConditionItem) -> bool {
        true
    }
}

async fn ordered(program: &Program, cx: &Ctx, order: Value) -> Json<Value> {
    let order = serde_json::from_value(order).unwrap();
    Json(match program.order(cx, order).await {
        Ok(answer) => json!({"answer": answer}),
        Err(why) => json!({"why": why}),
    })
}

#[utoipa::path(post, path = "/api/v1/counters", operation_id = "counters_ask", tag = "counters",
    request_body = Object, responses((status = 200, description = "The answer", body = Object)))]
async fn ask(
    State(program): State<Program>,
    cx: wrapt_http::Ctx,
    axum::Json(order): axum::Json<Value>,
) -> Json<Value> {
    ordered(&program, &cx, order).await
}

#[utoipa::path(post, path = "/api/v1/tally", operation_id = "tally_ask", tag = "tally",
    request_body = Object, responses((status = 200, description = "The answer", body = Object)))]
async fn ask_other(
    State(program): State<Program>,
    cx: wrapt_http::Ctx,
    axum::Json(order): axum::Json<Value>,
) -> Json<Value> {
    ordered(&program, &cx, order).await
}

#[utoipa::path(post, path = "/api/v1/relay", operation_id = "relay_ask", tag = "relay",
    request_body = Object, responses((status = 200, description = "The answer", body = Object)))]
async fn ask_first(
    State(program): State<Program>,
    cx: wrapt_http::Ctx,
    axum::Json(order): axum::Json<Value>,
) -> Json<Value> {
    ordered(&program, &cx, order).await
}

fn counters(plugin: &mut PluginBuilder) {
    let low = InboxTypeSpec {
        id: LOW,
        class: InboxClass::Alert,
        severity: Severity::Warn,
        lifecycle: Lifecycle::Condition,
        group_key: None,
        default_channels: &[Channel::InApp],
        resolve_on: &[FILLED],
        rate_limit_per_hour: 10,
        done_allowed: true,
    };
    plugin
        .events(ModuleEvents {
            schema: Schema::new(ID),
            module: ID,
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(EMPTIED).version::<Changed>(1),
                EventSpec::new(FILLED).version::<Changed>(1),
            ],
            describer: None,
        })
        .setting(STEP.spec().build())
        .inbox_type(low)
        .inbox_describer(EMPTIED, Arc::new(Empty))
        .reads_event(PROJECT, 1)
        .inbox_describer(PROJECT, Arc::new(Empty))
        .conditions_with(|_| vec![(LOW, Arc::new(Still) as _)]);
    let provided = Provided {
        name: RemoteSeen::CONTRACT,
        version: 1,
        reads: &["seen"],
        writes: &["noted"],
    };
    plugin.contract_with(provided, |host| {
        let service = Arc::new(Sees(host.clone()));
        Arc::new(move |cx, method, arguments| {
            let service = service.clone();
            Box::pin(async move { serve_seen(&*service, &cx, &method, &arguments).await })
        })
    });
}

fn tally(plugin: &mut PluginBuilder) {
    let provided = Provided {
        name: RemotePasses::CONTRACT,
        version: 1,
        reads: &["pass"],
        writes: &[],
    };
    plugin.contract_with(provided, |host| {
        let service = Arc::new(Sees(host.clone()));
        Arc::new(move |cx, method, arguments| {
            let service = service.clone();
            Box::pin(async move { serve_passes(&*service, &cx, &method, &arguments).await })
        })
    });
}

/// Not a test: a program that asks Wrapt what the tests tell it to.
#[test]
#[ignore = "started by the tests below"]
fn a_program_that_asks() {
    let folder = PathBuf::from(std::env::var(FOLDER).unwrap());
    let is = std::env::var(IS).unwrap();
    let _ = wrapt_plugin_runtime::run(|plugin| {
        let of = {
            let folder = folder.clone();
            move |host: &Host| Program {
                host: host.clone(),
                folder: folder.clone(),
            }
        };
        let routes = of.clone();
        let routers = match is.as_str() {
            ID => ApiRouter::new().routes(routes!(ask)),
            OTHER => ApiRouter::new().routes(routes!(ask_other)),
            _ => ApiRouter::new().routes(routes!(ask_first)),
        };
        plugin.routes_with(move |host| routers.with_state(routes(host)));
        let (module, prefix, route, kind) = match is.as_str() {
            ID => (ID, "CNT", "/counters/{key}", "counters.ask"),
            OTHER => (OTHER, "TLY", "/tally/{key}", "tally.ask"),
            _ => (FIRST, "RLY", "/relay/{key}", "relay.ask"),
        };
        if is == ID {
            counters(plugin);
        }
        if is == OTHER {
            tally(plugin);
        }
        let prefixes = [PrefixSpec {
            prefix: Prefix::new(prefix),
            module,
            // A kind of record belongs to one plugin.
            entity_type: if is == ID { "counter" } else { module },
            children: &[],
            autodetect: true,
            route,
            previous_owner: None,
        }];
        plugin
            .graph(ModuleGraph {
                schema: Schema::new(module),
                module,
                prefixes: Box::leak(Box::new(prefixes)),
                namespaces: &[],
                link_kinds: &[],
            })
            .queue(QueueSpec::new(module, 2))
            .job_kind_with(move |host| (job(kind, module), Arc::new(Later(of(host)))));
    });
}

// ---------------------------------------------------------------- the packages

fn of_counters(m: &mut Value) {
    m["permissions"] = json!({
        "scopes": [
            "people:read", "projects:read", "files:read", "github:read", "views:read",
            "links:read", "review:write", "inbox:write",
        ],
        "events_publish": [EMPTIED, FILLED],
        "events_consume": [PROJECT],
        "jobs": ["counters.ask"],
        "settings": ["counters.largest_step"],
    });
    m["provides"] = json!({"contracts": {"counters": 1}});
    m["uses"] = json!({});
}

/// The other one may do less. Its tables are the same.
fn of_other(m: &mut Value) {
    m["plugin"]["id"] = json!(OTHER);
    m["plugin"]["name"] = json!("Tally");
    m["process"]["paths"] = json!(["/api/v1/tally"]);
    m["process"]["websockets"] = json!([]);
    m["database"]["key_prefixes"] = json!(["TLY"]);
    m["permissions"] = json!({"scopes": [], "jobs": ["tally.ask"]});
    m["provides"] = json!({"contracts": {"tally_calls": 1}});
    m["uses"] = json!({"contracts": {"counters": 1}});
}

fn of_first(m: &mut Value) {
    of_other(m);
    m["plugin"]["id"] = json!(FIRST);
    m["plugin"]["name"] = json!("Relay");
    m["process"]["paths"] = json!(["/api/v1/relay"]);
    m["process"]["websockets"] = json!([]);
    m["database"]["key_prefixes"] = json!(["RLY"]);
    m["permissions"] = json!({"scopes": ["tasks:read", "crm:read"], "jobs": ["relay.ask"]});
    m["provides"] = json!({});
    m["uses"] = json!({"contracts": {"tally_calls": 1}});
}

fn script(folder: &Path, is: &str) -> String {
    format!(
        "{FOLDER}='{}' {IS}='{is}' exec '{}' --exact asks::a_program_that_asks --ignored --nocapture",
        folder.display(),
        std::env::current_exe().unwrap().display(),
    )
}

impl World {
    /// Lets the plugin do something for whoever sends the request.
    async fn tell(&self, who: Who, plugin: &str, what: &str, with: Value) -> Value {
        let order = json!({"what": what, "with": with});
        let (status, answer) = self
            .call_as(who, Method::POST, &format!("/{plugin}"), order)
            .await;
        assert_eq!(status, 200, "{what}: {answer}\n{}", self.log());
        answer
    }

    async fn told(&self, what: &str, with: Value) -> Value {
        let answer = self.tell(Who::Tom, ID, what, with).await;
        assert!(answer["why"].is_null(), "{what}: {answer}\n{}", self.log());
        answer["answer"].clone()
    }

    /// Lets the plugin do something in a job in the name of `user`, or of nobody.
    async fn later(
        &self,
        plugin: &str,
        folder: &Path,
        user: Uuid,
        what: &str,
        with: Value,
    ) -> Value {
        let to = folder.join("answer");
        let _ = std::fs::remove_file(&to);
        let order = json!({"what": what, "with": with, "later": user});
        let (status, answer) = self
            .call_as(Who::Tom, Method::POST, &format!("/{plugin}"), order)
            .await;
        assert!(status == 200 && answer["why"].is_null(), "{answer}");
        let found = self.until("the job has asked", async || {
            std::fs::read_to_string(&to).ok()
        });
        serde_json::from_str(&found.await).unwrap()
    }

    /// A record of a module the plugin has no permission for.
    async fn a_thread(&self) -> &'static str {
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
             VALUES ($1, 'TH', 901, 'threads', 'thread', 'A thread', 'org')",
        )
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
        "TH-901"
    }

    async fn items(&self, state: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM shell.inbox_item WHERE type_id = 'counters.low' AND state = $1",
        )
        .bind(state)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
}

fn person(number: usize) -> Uuid {
    wrapt_identity::FIXTURE_PEOPLE[number].id.as_uuid()
}

async fn installed(world: &mut World) -> TempDir {
    let shared = tempfile::tempdir().unwrap();
    world
        .publish(&[Version {
            script: Some(&script(shared.path(), ID)),
            manifest: of_counters,
            ..Version::default()
        }])
        .await;
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    shared
}

/// Installs one of the plugins that ask each other, beside Counters.
async fn beside(world: &mut World, id: &str) -> TempDir {
    let shared = tempfile::tempdir().unwrap();
    let (prefix, manifest): (&str, fn(&mut Value)) = match id {
        OTHER => ("TLY", of_other),
        _ => ("RLY", of_first),
    };
    world.publish_beside(
        id,
        &[prefix],
        &Version {
            script: Some(&script(shared.path(), id)),
            manifest,
            ..Version::default()
        },
    );
    shared
}

async fn installed_beside(world: &World, id: &str) {
    let (status, body) = world.install_of(id, "1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_asks_wrapt_what_it_needs() {
    let mut world = World::new().await;
    let shared = installed(&mut world).await;
    let (maya, tom, nobody) = (person(0), person(1), Uuid::nil());
    assert_eq!(world.told("person", json!(maya)).await, "@maya");
    assert_eq!(
        world.told("rights", json!(maya)).await,
        json!({"role": "admin", "plugin": ID})
    );
    assert_eq!(world.told("zone", json!(tom)).await, "UTC");
    assert_eq!(world.told("project", json!("default")).await, "Default");
    assert!(
        world
            .told("github", json!("acme-example/api"))
            .await
            .is_null()
    );
    assert!(world.told("view", json!("Mine")).await.is_null());
    let counter = world.told("emptied", json!("Cups")).await;
    // Counters lets nobody attach a file, so it has no list either.
    let files = world.tell(Who::Tom, ID, "files", counter[0].clone()).await;
    assert_eq!(files["why"], "Forbidden");
    assert_eq!(world.told("setting", json!(7)).await, 7);

    // Whoever asks sees the names they see everywhere. A job for the same person, and the plugin's
    // own work, get only what the plugin has a permission for.
    let thread = world.a_thread().await;
    let refs = json!([counter[0], thread]);
    assert_eq!(
        world.told("titles", refs.clone()).await,
        json!(["Cups", "A thread"])
    );
    for user in [tom, maya, nobody] {
        let found = world.later(ID, shared.path(), user, "titles", refs.clone());
        assert_eq!(found.await, json!(["Cups", null]), "{user}");
    }
    let found = world.later(ID, shared.path(), nobody, "person", json!(maya));
    assert_eq!(found.await, "@maya");

    // A setting that the manifest does not name ends the request and not the program.
    let order = json!({"what": "unlisted", "with": "projects.isolation"});
    let (status, _) = world
        .call_as(Who::Tom, Method::POST, "/counters", order)
        .await;
    assert_eq!(status, 500);
    assert!(
        world
            .log()
            .contains(r#"a setting that it did not register key="projects.isolation""#),
        "{}",
        world.log()
    );
    assert_eq!(world.told("person", json!(tom)).await, "@tom");
}

#[tokio::test(flavor = "multi_thread")]
async fn events_bring_items_into_the_inbox_and_end_them() {
    let mut world = World::new().await;
    let _shared = installed(&mut world).await;
    let counter = world.told("emptied", json!("Cups")).await;
    let open = |n: i64| {
        let world = &world;
        async move {
            let seen = async || (world.items("open").await == n).then_some(());
            world.until(&format!("{n} open items"), seen).await;
        }
    };
    open(1).await;
    world.told("filled", counter).await;
    open(0).await;
    assert_eq!(world.items("resolved").await, 1);

    // An event of somebody else, and an item without one.
    let platform = &world.app().platform;
    let isolation = wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap();
    let cx = Ctx::system("test", platform.clock.clone());
    let set = platform.settings.write_guarded(&cx, isolation, json!(true));
    set.await.unwrap();
    platform.identity.evict_cached_all();
    let project = json!({"name": "Halcyon", "slug": "halcyon"});
    world.post("/projects", project).await;
    open(1).await;
    let raised = world.told("raise", json!([person(1)])).await;
    assert_eq!(raised["raised"].as_array().unwrap().len(), 1, "{raised}");
    open(2).await;
    let inbox = world.get("/inbox/items").await.to_string();
    assert!(inbox.contains("counters.low"), "{inbox}");
}

/// A plugin that names an administrator must not get more by asking another plugin: that one has
/// permissions of its own, and hears in every call that the person never asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_opens_nothing_on_the_way_through_another_plugin() {
    let mut world = World::new().await;
    let shared = beside(&mut world, OTHER).await;
    let _counters = installed(&mut world).await;
    installed_beside(&world, OTHER).await;
    let (maya, tom) = (person(0), person(1));
    let counter = world.told("emptied", json!("Cups")).await;
    let thread = world.a_thread().await;
    let about = json!([counter[0], thread]);

    // Tom asks the one plugin, and that one asks the other: he sees what he sees himself.
    let seen = world.tell(Who::Tom, OTHER, "other", about.clone()).await;
    let seen = &seen["answer"];
    assert_eq!(
        (&seen["user"], &seen["plugin"]),
        (&json!(tom), &json!(OTHER))
    );
    assert_eq!(seen["system"], false);

    // An administrator who was only named.
    let with = about.clone();
    let seen = world.later(OTHER, shared.path(), maya, "other", with.clone());
    let seen = seen.await;
    assert_eq!(seen["user"], json!(maya), "{seen}\n{}", world.log());
    assert_eq!(seen["plugin"], OTHER);
    assert_eq!(seen["administrator"], false, "{seen}");
    assert_eq!(seen["scopes"], json!(["tally:write"]), "{seen}");
    assert_eq!(seen["titles"], json!([null, null]), "{seen}");

    // The plugin's own work arrives as the plugin and not as the platform.
    let seen = world.later(OTHER, shared.path(), Uuid::nil(), "other", with.clone());
    let seen = seen.await;
    assert_eq!(seen["system"], false, "{seen}");
    assert_eq!(seen["administrator"], false, "{seen}");
    assert_eq!(seen["plugin"], OTHER, "{seen}");
    assert_eq!(seen["titles"], json!([null, null]), "{seen}");

    world
        .post(&format!("/plugins/{ID}:disable"), json!({}))
        .await;
    let gone = world.tell(Who::Tom, OTHER, "other", with).await;
    let why = gone["why"].as_str().unwrap();
    assert!(why.contains("NotReached"), "{gone}");
}

/// The next attempt of a job, a repeat with the same key and work that has a name do nothing twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_is_done_once_however_often_it_is_made() {
    let mut world = World::new().await;
    let _other = beside(&mut world, OTHER).await;
    let shared = installed(&mut world).await;
    installed_beside(&world, OTHER).await;
    let tom = person(1);
    let done = world.later(ID, shared.path(), tom, "attempt", json!([tom]));
    assert_eq!(done.await, "again", "{}", world.log());
    assert_eq!(world.items("open").await, 2, "two calls, and not four");
    world.told("named", json!("monthly")).await;
    world.told("named", json!("monthly")).await;
    assert_eq!(world.items("open").await, 3);

    // A call to another plugin keeps the key that the asking one gave it.
    let end = End::of(&world, OTHER);
    let maya = end.caller(admin(), None);
    let path = "contract/counters/noted";
    let note = async |key: Option<&str>, who: &Caller, title: &str| {
        let question = json!({"title": title});
        end.ask_with(key, who, path, question).await
    };
    let first = note(Some("a"), &maya, "One").await;
    assert_eq!(first.0, 200, "{}\n{}", first.1, world.log());
    assert_eq!(world.items("open").await, 4);
    assert_eq!(note(Some("a"), &maya, "One").await, first);
    assert_eq!(world.items("open").await, 4);
    // The same key is no way to hear an answer that somebody else got, or with other rights.
    let less = admin().with_scopes(["tally:read".parse().unwrap()].into_iter().collect());
    let less = end.caller(less, None);
    for (who, title) in [(&maya, "Two"), (&less, "One")] {
        let (status, why) = note(Some("a"), who, title).await;
        assert_eq!(
            (status, &why["code"]),
            (422, &json!("idempotency_key_reused")),
            "{title}: {why}"
        );
    }
    assert_eq!(world.items("open").await, 4);
    let tom = UserId::from_uuid(tom);
    let tom = Principal::new(tom, Role::Member, PrincipalKind::Session);
    let (status, answer) = note(Some("a"), &end.caller(tom, None), "One").await;
    assert!(status == 200 && answer != first.1, "{answer}");
    assert_eq!(world.items("open").await, 5);
    assert_eq!(note(None, &maya, "One").await.0, 428);
}

/// The way of a call stays in it: Tom asks the first plugin, that one the other, and that one
/// Counters, which hears all of it and sees what every one of them may see.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_keeps_its_whole_way() {
    let mut world = World::new().await;
    let _first = beside(&mut world, FIRST).await;
    let _other = beside(&mut world, OTHER).await;
    let _counters = installed(&mut world).await;
    installed_beside(&world, OTHER).await;
    installed_beside(&world, FIRST).await;
    let thread = world.a_thread().await;

    let seen = world.tell(Who::Tom, FIRST, "pass", json!([thread])).await;
    let seen = &seen["answer"];
    assert_eq!(seen["user"], json!(person(1)), "{seen}\n{}", world.log());
    assert_eq!(seen["through"], json!([FIRST, OTHER]));
    assert_eq!(seen["scopes"], json!([]), "nothing that both may do");
    assert_eq!(seen["titles"], json!([null]));

    // The end that the other plugin has, in the hands of somebody who keeps what it was given.
    let end = End::of(&world, OTHER);
    let held: &[&str] = &["tasks:write", "crm:read", "notes:read"];
    let held = admin().with_scopes(held.iter().map(|s| s.parse().unwrap()).collect());
    let came = end.caller(held.through_plugin(FIRST), None);
    let asked = || async {
        let question = json!({"about": []});
        end.ask(&came, "contract/counters/seen", question).await
    };
    let (status, seen) = asked().await;
    assert_eq!(
        (status, &seen["ok"]["through"]),
        (200, &json!([FIRST, OTHER]))
    );
    let now = end.renewed(&came).await.unwrap();
    assert_eq!(now.came_through, [FIRST]);
    assert_eq!(
        scopes(&now),
        ["crm:read", "tasks:read"],
        "only what the first one may do as well"
    );

    // Each plugin on the way takes one place, and there are four.
    let circle = [FIRST, OTHER, FIRST]
        .into_iter()
        .fold(admin(), Principal::through_plugin);
    let circle = end.caller(circle, None);
    let question = json!({"about": []});
    let (status, why) = end.ask(&circle, "contract/counters/seen", question).await;
    assert_eq!(status, 403, "{why}");
    let why = why["detail"].as_str().unwrap();
    assert!(
        why.contains("4 plugins at most") && why.contains("relay, tally, relay, tally"),
        "{why}"
    );

    // The first one goes, and the two others stay. What came through it ends, at the next question
    // and not only when the text has to be renewed.
    for step in ["disable", "remove", "purge"] {
        let path = format!("/plugins/{FIRST}:{step}");
        let body = if step == "purge" {
            json!({"confirm": FIRST})
        } else {
            json!({})
        };
        world.post(&path, body).await;
        if step == "purge" {
            world
                .until("the first plugin is gone", async || {
                    let programs = world.app().platform.plugins.process_plugins()?;
                    (!programs.offers().iter().any(|o| o.id == FIRST)).then_some(())
                })
                .await;
        }
        let (status, why) = asked().await;
        assert_eq!(status, 403, "{step}: {why}");
        assert!(end.renewed(&came).await.is_none(), "{step}");
    }
}

/// Somebody who came with a token or the account of a plugin that runs elsewhere: whoever passed
/// them on, the token and the account are asked again.
#[tokio::test(flavor = "multi_thread")]
async fn a_credential_is_asked_again_behind_another_plugin() {
    let mut world = World::new().await;
    let _first = beside(&mut world, FIRST).await;
    let _counters = installed(&mut world).await;
    installed_beside(&world, FIRST).await;
    let end = End::of(&world, ID);
    let identity = &world.app().platform.identity;
    let cx = Ctx::system("test", world.app().platform.clock.clone());

    let spec = |scopes: &[&str]| wrapt_identity::PluginAccountSpec {
        plugin_id: "acme-scoring".to_owned(),
        scopes: scopes.iter().map(|s| s.parse().unwrap()).collect(),
        data_classes: vec![],
        projects: vec![],
    };
    let accounts = identity.plugin_accounts();
    let wide = spec(&["tasks:read", "crm:read"]);
    let made = accounts.create(&cx, &wide).await.unwrap();
    let account = accounts.principal_for(&wide).await.unwrap();
    let came = end.caller(account.clone().through_plugin(FIRST), Some(made.token_id));
    let now = end.renewed(&came).await.unwrap();
    assert_eq!(now.plugin_id.as_deref(), Some("acme-scoring"));
    assert_eq!(now.came_through, [FIRST]);
    assert_eq!(scopes(&now), ["crm:read", "tasks:read"]);
    let narrow = spec(&["tasks:read"]);
    accounts
        .renarrow(&cx, made.account_id, &narrow)
        .await
        .unwrap();
    assert_eq!(scopes(&end.renewed(&came).await.unwrap()), ["tasks:read"]);
    accounts.revoke(&cx, made.account_id).await.unwrap();
    assert!(end.renewed(&came).await.is_none());
    let lost = end.caller(account.through_plugin(FIRST), None);
    assert!(end.renewed(&lost).await.is_none(), "without its token");

    let token = world.token(Some(&["tasks:read"])).await;
    let of_token = Principal::new(
        UserId::from_uuid(person(0)),
        Role::Admin,
        PrincipalKind::Pat,
    )
    .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect());
    let came = end.caller(of_token.through_plugin(FIRST), Some(token.id));
    assert_eq!(scopes(&end.renewed(&came).await.unwrap()), ["tasks:read"]);
    let (tokens, maya) = (identity.tokens(), world.maya());
    tokens.revoke_mine(&maya, token.id).await.unwrap();
    assert!(end.renewed(&came).await.is_none());

    // The first plugin's own work has no credential. It ends with the plugin.
    let own = wrapt_identity::PluginAccountSpec {
        plugin_id: FIRST.to_owned(),
        ..spec(&["tasks:read"])
    };
    let own = accounts.principal_for(&own).await.unwrap();
    let came = end.caller(own.through_plugin(FIRST), None);
    assert_eq!(scopes(&end.renewed(&came).await.unwrap()), ["tasks:read"]);
    world
        .post(&format!("/plugins/{FIRST}:disable"), json!({}))
        .await;
    assert!(end.renewed(&came).await.is_none());
}

/// A service account of Wrapt is no plugin. Without its token nobody can say whether it is still
/// good, so it opens nothing, and it does not become the plugin that it came through.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_without_its_token_ends_at_the_first_plugin() {
    let mut world = World::new().await;
    let _other = beside(&mut world, OTHER).await;
    let _counters = installed(&mut world).await;
    installed_beside(&world, OTHER).await;
    let (first, second) = (End::of(&world, OTHER), End::of(&world, ID));
    let system = wrapt_core::principal::SYSTEM_USER_ID;
    let plain = || {
        Principal::new(system, Role::Member, PrincipalKind::ServiceAccount)
            .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect())
    };
    let account = |who: Principal, credential: Option<Uuid>| Caller {
        actor: Actor::Integration {
            user_id: system,
            integration: "service_account".to_owned(),
        },
        ..first.caller(who, credential)
    };
    let pass = async |who: &Caller| {
        let question = json!({"about": []});
        first.ask(who, "contract/counters/seen", question).await
    };
    // Here a text for the second plugin would be made.
    let (status, why) = pass(&account(plain(), None)).await;
    assert_eq!(status, 403, "{why}");
    assert!(why["detail"].as_str().unwrap().contains("token"), "{why}");
    let (status, seen) = pass(&account(plain(), Some(Uuid::now_v7()))).await;
    assert_eq!(status, 200, "{seen}\n{}", world.log());
    assert_eq!(seen["ok"]["through"], json!([OTHER]));

    // If there were one, it would end, and not become the work of the first plugin itself.
    let came = account(plain().through_plugin(OTHER), None);
    assert!(second.renewed(&came).await.is_none());
    let (status, _) = second
        .ask(&came, "records/resolve", json!({"refs": []}))
        .await;
    assert_eq!(status, 403);
    // That work still counts, also when the second plugin has written something for it.
    let own = Principal::new(system, Role::Member, PrincipalKind::ServiceAccount);
    let own = second.caller(own.with_plugin(OTHER).through_plugin(OTHER), None);
    assert!(second.renewed(&own).await.is_some());
    let written = Caller {
        principal: Arc::new((*own.principal).clone().through_plugin(ID)),
        actor: Actor::Integration {
            user_id: system,
            integration: format!("plugin:{ID}"),
        },
        ..own
    };
    assert!(second.renewed(&written).await.is_some());
}

/// A job of Wrapt's worker for a person is not that person asking.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_of_wrapt_names_the_person_it_is_for() {
    let mut world = World::new().await;
    let _counters = installed(&mut world).await;
    let thread = world.a_thread().await;
    let platform = &world.app().platform;
    let counters = RemoteSeen::new(Arc::new(platform.plugins.carrier(1)));
    let about: Vec<Ref> = vec![thread.parse().unwrap()];
    let actor = Actor::User {
        user_id: UserId::from_uuid(person(1)),
    };
    // The context that every job of a person runs with.
    let now = platform.clock.now().as_jiff();
    let job = wrapt_jobs::JobActor {
        actor: &actor,
        correlation_id: wrapt_core::id::CorrelationId::new(),
        clock: &platform.clock,
        deadline: (now + Duration::from_mins(5)).into(),
    };
    let guard = world.app().actor_guard();
    let cx = wrapt_jobs::ActorGuard::context(&guard, job).await.unwrap();
    let seen = counters.seen(&cx, &about).await.unwrap();
    assert_eq!(seen["user"], json!(person(1)));
    assert_eq!(seen["titles"], json!([null]), "{seen}");

    // The same person in a request of their own.
    let asks = Ctx::builder(
        actor.clone(),
        cx.principal().clone(),
        platform.clock.clone(),
    );
    let asks = asks.origin(wrapt_core::ctx::Origin {
        credential: None,
        asked_at: Some(platform.clock.now()),
    });
    let seen = counters.seen(&asks.build().unwrap(), &about).await.unwrap();
    assert_eq!(seen["titles"], json!(["A thread"]), "{seen}");
}

/// The same when the plugin that was asked has the text renewed: the administrator stays one who
/// came through the other plugin.
#[tokio::test(flavor = "multi_thread")]
async fn a_renewed_text_opens_no_more_than_before() {
    let mut world = World::new().await;
    let _other = beside(&mut world, OTHER).await;
    let _counters = installed(&mut world).await;
    installed_beside(&world, OTHER).await;
    let end = End::of(&world, ID);
    let renewed = async |who: Principal| end.renewed(&end.caller(who, None)).await.unwrap();

    let came_alone = renewed(admin()).await;
    assert!(wrapt_authz::require_admin(&came_alone).is_ok());
    let came_through = renewed(admin().through_plugin(OTHER)).await;
    assert!(wrapt_authz::require_admin(&came_through).is_err());
    assert_eq!(came_through.plugin_id.as_deref(), Some(OTHER));
    assert_eq!(scopes(&came_through), ["tally:write"]);

    // Something took more away on the way than is known now: only reading was left, in no project.
    let less = admin()
        .through_plugin(OTHER)
        .with_projects(ProjectSet::list([]))
        .with_scopes(["tally:read".parse().unwrap()].into_iter().collect());
    assert_eq!(scopes(&renewed(less).await), ["tally:read"]);
}

fn admin() -> Principal {
    let user = UserId::from_uuid(person(0));
    Principal::new(user, Role::Admin, PrincipalKind::Session)
}

fn scopes(of: &Principal) -> Vec<String> {
    let scopes = of.scopes.iter();
    let scopes = scopes.flat_map(wrapt_core::principal::ScopeSet::iter);
    let mut scopes: Vec<_> = scopes.map(ToString::to_string).collect();
    scopes.sort();
    scopes
}

/// The end of the link that a plugin has, in the hands of the test: it keeps every text it gets.
struct End {
    link: Link,
    sealer: Sealer,
    clock: Arc<dyn Clock>,
    _sockets: SocketDir,
    _answers: tokio_util::task::AbortOnDropHandle<()>,
}

impl End {
    fn of(world: &World, id: &str) -> Self {
        let platform = &world.app().platform;
        let clock = platform.clock.clone();
        let programs = platform.plugins.process_plugins().unwrap();
        let offers = programs.offers();
        let manifest = &offers.iter().find(|o| o.id == id).unwrap().manifest;
        let (key, sealer) = (StartKey::generate(), Sealer::new(id));
        let guard = Guard::of_wrapt(key.clone(), sealer.clone(), clock.clone());
        let router = programs.core().router(manifest, &sealer);
        let router = router.layer(axum::middleware::from_fn_with_state(guard, Guard::check));
        let sockets = SocketDir::create(&std::env::temp_dir().join("wrapt-asks")).unwrap();
        let listener = socket::listen(&sockets.core()).unwrap();
        let answers = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            link: Link::new(sockets.core(), key, Side::Plugin, clock.clone()),
            sealer,
            clock,
            _sockets: sockets,
            _answers: tokio_util::task::AbortOnDropHandle::new(answers),
        }
    }

    /// A caller as Wrapt hands it on: somebody who asks, with the session or token `credential`.
    fn caller(&self, who: Principal, credential: Option<Uuid>) -> Caller {
        let credential = credential.map(|id| Credential {
            id,
            fingerprint: String::new(),
        });
        let user_id = who.user_id;
        let actor = match (who.kind, &who.plugin_id) {
            (PrincipalKind::ServiceAccount, Some(id)) => Actor::Integration {
                user_id,
                integration: format!("plugin:{id}"),
            },
            _ => Actor::User { user_id },
        };
        let cx = Ctx::builder(actor, who, self.clock.clone());
        Caller {
            credential,
            asked_at: Some(self.clock.now()),
            ..Caller::of(&cx.build().unwrap())
        }
    }

    async fn ask(&self, caller: &Caller, path: &str, input: Value) -> (u16, Value) {
        let key = Uuid::new_v4().to_string();
        self.ask_with(Some(&key), caller, path, input).await
    }

    async fn ask_with(
        &self,
        key: Option<&str>,
        caller: &Caller,
        path: &str,
        input: Value,
    ) -> (u16, Value) {
        let text = self.sealer.seal(caller, self.clock.now());
        let target = format!("{CORE}/{path}");
        let mut call = Call::post(&target, &input).caller(Some(&text));
        call.idempotency = key;
        let answer = self.link.send(call).await.unwrap();
        let body = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
        (answer.status.as_u16(), body)
    }

    /// Who `caller` is after the text was exchanged for a fresh one.
    async fn renewed(&self, caller: &Caller) -> Option<Principal> {
        let question = ResolveActor::Again(self.sealer.seal(caller, self.clock.now()));
        let target = format!("{CORE}/actor/resolve");
        let answer = self.link.json(Call::post(&target, &question)).await;
        match answer.unwrap() {
            ResolvedActor::Active(text) => {
                let caller = self.sealer.open(&text, self.clock.now()).unwrap();
                Some((*caller.principal).clone())
            }
            ResolvedActor::Refused { .. } => None,
        }
    }
}
