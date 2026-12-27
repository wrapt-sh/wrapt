//! A fixture world for the `tasks.github` consumer: the tasks module, a stand-in integrations
//! module that lets tests emit the synced events, and JSON fixtures of those events.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use super::{Fx, member};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::{Schema, Tx};
use wrapt_events::{
    AclSnapshot, Emitter, Event, EventDraft, EventSpec, Events, ModuleEvents, Subject,
};
use wrapt_integrations_api::events::{
    GITHUB_BRANCH_SYNCED, GITHUB_PULL_REQUEST_SYNCED, GithubBranchSyncedV1,
    GithubPullRequestSyncedV1,
};
use wrapt_tasks::SCHEMA;
use wrapt_tasks_api::Task;

pub struct G {
    pub fx: Fx,
    pub events: Events,
}

/// A link row as the tests compare it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub kind: String,
    pub number: Option<i32>,
    pub state: String,
    pub closing: bool,
    pub source: String,
    pub removed: Option<String>,
    pub attention: bool,
    pub explicit: bool,
}

impl G {
    pub async fn new() -> Self {
        Self::build(false).await
    }

    /// With the `tasks.thread_prs` consumer and a stand-in for the `threads.pr.linked` event.
    pub async fn with_threads() -> Self {
        Self::build(true).await
    }

    async fn build(threads: bool) -> Self {
        let fx = Fx::new().await;
        let late = wrapt_tasks::LateTasks::new();
        let fast = |mut spec: wrapt_events::ConsumerSpec| {
            spec.backoff = wrapt_events::Backoff {
                initial: std::time::Duration::from_millis(1),
                max: std::time::Duration::from_millis(1),
            };
            spec
        };
        let spec = fast(wrapt_tasks::github_consumer(late.clone()));
        let mut builder = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_tasks::module_events())
            .module(ModuleEvents {
                schema: Schema::new("integrations"),
                module: "integrations",
                emitter: Emitter::Platform,
                events: vec![
                    EventSpec::new(GITHUB_PULL_REQUEST_SYNCED)
                        .version::<GithubPullRequestSyncedV1>(1),
                    EventSpec::new(GITHUB_BRANCH_SYNCED).version::<GithubBranchSyncedV1>(1),
                ],
                describer: None,
            })
            .consumer(spec);
        if threads {
            builder = builder
                .module(ModuleEvents {
                    schema: Schema::new("threads"),
                    module: "threads",
                    emitter: Emitter::Platform,
                    events: vec![
                        EventSpec::new("threads.pr.linked")
                            .version::<wrapt_threads_api::PrLinkedV1>(1),
                    ],
                    describer: None,
                })
                .consumer(fast(wrapt_tasks::thread_prs_consumer(late.clone())));
        }
        let events = builder.build().unwrap();
        late.set(fx.deps.clone());
        Self { fx, events }
    }

    pub async fn task(&self, title: &str) -> Task {
        self.task_in(title, "todo").await
    }

    pub async fn task_in(&self, title: &str, status: &str) -> Task {
        let input = serde_json::from_value(
            json!({"title": title, "type": "dev", "status": status, "cancel_reason": if status == "canceled" { json!("wont_do") } else { Value::Null }}),
        )
        .unwrap();
        self.fx
            .service
            .create(&self.fx.cx(member(1)), input)
            .await
            .unwrap()
    }

    pub async fn status(&self, key: &str) -> String {
        self.fx.task_json(key).await["status"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn set_people(&self, settings: Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('tasks.github', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(settings)
            .bind(json!({"type":"user","user_id":super::user(1)}))
            .bind(self.fx.cx(member(1)).now())
            .execute(self.fx.test.admin())
            .await
            .unwrap();
        self.fx.deps.settings.load().await.unwrap();
    }

    /// A fixture with `{KEY}`, `{KEY2}` and `{KEY_LC}` replaced and `over` merged on top.
    pub fn item(name: &str, keys: &[&str], over: &Value) -> Value {
        let path = format!(
            "{}/tests/tasks/fixtures/github/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let mut text = std::fs::read_to_string(path).unwrap();
        for (placeholder, key) in ["{KEY}", "{KEY2}"].iter().zip(keys) {
            text = text.replace(placeholder, key);
        }
        if let Some(first) = keys.first() {
            text = text.replace("{KEY_LC}", &first.to_lowercase());
        }
        let mut value: Value = serde_json::from_str(&text).unwrap();
        for (k, v) in over.as_object().cloned().unwrap_or_default() {
            value[k] = v;
        }
        value
    }

    /// Emits the item as the integrations module would (without draining).
    pub async fn emit(&self, payload: &Value) -> wrapt_events::EventId {
        let event_type = if payload.get("number").is_some() {
            GITHUB_PULL_REQUEST_SYNCED
        } else {
            GITHUB_BRANCH_SYNCED
        };
        let cx = self.fx.cx(member(1));
        let mut tx = Tx::begin(self.fx.test.db(), SCHEMA, &cx).await.unwrap();
        let draft = EventDraft::new(
            event_type,
            Subject {
                reference: "C-1".parse::<Ref>().unwrap(),
                id: Uuid::now_v7(),
                version: None,
            },
            payload,
            AclSnapshot::org(),
        )
        .unwrap();
        let id = self.events.emit_platform(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
        id
    }

    pub async fn drain(&self) {
        let report = wrapt_testkit::events::drain(&self.events, self.fx.test.db())
            .await
            .unwrap();
        assert_eq!(report.parked.values().sum::<u32>(), 0, "{report:?}");
    }

    /// Emits and drains one fixture.
    pub async fn send(&self, name: &str, keys: &[&str], over: Value) {
        self.emit(&Self::item(name, keys, &over)).await;
        self.drain().await;
    }

    pub async fn links(&self, task: &Task) -> Vec<Link> {
        sqlx::query("SELECT kind,number,state,closing,source,removed_reason,attention,explicit FROM tasks.code_link WHERE task_id=$1 ORDER BY created_at,id")
            .bind(task.id.as_uuid())
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| Link {
                kind: r.get("kind"),
                number: r.get("number"),
                state: r.get("state"),
                closing: r.get("closing"),
                source: r.get("source"),
                removed: r.get("removed_reason"),
                attention: r.get("attention"),
                explicit: r.get("explicit"),
            })
            .collect()
    }

    /// Payloads of an event type, oldest first.
    pub async fn payloads(&self, kind: &str) -> Vec<Value> {
        self.fx
            .events(kind)
            .await
            .iter()
            .map(|r| r.get::<Value, _>("payload"))
            .collect()
    }

    /// The pull-request state of a task's only link.
    pub async fn only_link(&self, task: &Task) -> Link {
        let mut links = self.links(task).await;
        assert_eq!(links.len(), 1, "{links:?}");
        links.remove(0)
    }

    /// Everything the replay test compares: link rows (ids and write times excluded), task
    /// statuses and the number of events of each type.
    pub async fn world(&self) -> Value {
        let links: Vec<Value> = sqlx::query("SELECT t.number AS task, c.kind,c.number,c.state,c.closing,c.source,c.title,c.base_ref,c.provider_updated_at::text AS pua,c.removed_reason,c.attention,c.explicit FROM tasks.code_link c JOIN tasks.task t ON t.id=c.task_id ORDER BY t.number,c.kind,c.number")
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| json!([r.get::<i64,_>("task"), r.get::<String,_>("kind"), r.get::<Option<i32>,_>("number"), r.get::<String,_>("state"), r.get::<bool,_>("closing"), r.get::<String,_>("source"), r.get::<Option<String>,_>("title"), r.get::<Option<String>,_>("base_ref"), r.get::<Option<String>,_>("pua"), r.get::<Option<String>,_>("removed_reason"), r.get::<bool,_>("attention"), r.get::<bool,_>("explicit")]))
            .collect();
        let statuses: Vec<Value> =
            sqlx::query("SELECT number,status,version FROM tasks.task ORDER BY number")
                .fetch_all(self.fx.test.admin())
                .await
                .unwrap()
                .iter()
                .map(|r| {
                    json!([
                        r.get::<i64, _>("number"),
                        r.get::<String, _>("status"),
                        r.get::<i64, _>("version")
                    ])
                })
                .collect();
        let counts: Vec<Value> = sqlx::query("SELECT type, count(*) AS n FROM events.outbox WHERE type LIKE 'tasks.%' GROUP BY type ORDER BY type")
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| json!([r.get::<String,_>("type"), r.get::<i64,_>("n")]))
            .collect();
        json!({"links": links, "tasks": statuses, "events": counts})
    }
}

/// An event envelope around a payload, for describer tests.
pub fn envelope(event_type: &str, payload: Value) -> Event {
    let mut envelope = json!({
        "id":"019a0000-0000-7000-8000-000000000002","type":event_type,"schema_version":1,
        "occurred_at":"2026-10-27T12:00:00Z",
        "actor":{"type":"integration","user_id":"00000000-0000-7000-8000-000000000001","integration":"github"},
        "subject":{"ref":"T-42","id":"019a0000-0000-7000-8000-000000000042","version":2},
        "payload":null,"facets":null,"causation_id":null,
        "correlation_id":"019a0000-0000-7000-8000-000000000003","client_key":null,
        "traceparent":null,"acl":{"visibility":"org","principals":[],"data_class":null},"feed_seq":0
    });
    envelope["payload"] = payload;
    serde_json::from_value(envelope).unwrap()
}
