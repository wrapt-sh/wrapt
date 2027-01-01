//! The counters and what can be done with them. Every change is one transaction: the plugin's own
//! row, the record all of Wrapt knows, and the event.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_authz::{module_readable, module_writable};
use wrapt_core::error::HasErrorCode;
use wrapt_core::refs::{Prefix, Ref};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::{DbError, Schema, Tx};
use wrapt_events::{
    AclSnapshot, ActivityDescriber, ActivityDraft, Emitter, Event, EventDraft, EventId, EventSpec,
    EventsError, ModuleEvents, Subject,
};
use wrapt_graph::{Acl, GraphError, ModuleGraph, NewEntity, PrefixSpec};
use wrapt_jobs::{JobDraft, JobsError};
use wrapt_plugin_runtime::Host;
use wrapt_settings::SettingKey;

use crate::MODULE;
use crate::work::{ADD, AddArgs};

const SCHEMA: Schema = Schema::new(MODULE);
pub(crate) const PREFIX: Prefix = Prefix::new("CNT");
const CHANGED: &str = "counters.counter.changed";

/// The plugin's own setting, with its default. An administrator can change it.
pub(crate) const LARGEST_STEP: SettingKey<u32> = SettingKey::new("counters.largest_step", || 1000);
/// A setting of Wrapt: whether people see only what is in their projects.
pub(crate) const ISOLATION: SettingKey<bool> = SettingKey::new("projects.isolation", || false);

/// The kind of record the plugin keeps, with its keys.
pub(crate) fn records() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "counter",
            children: &[],
            autodetect: true,
            route: "/counters/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The payload of `counters.counter.changed`.
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
struct ChangedV1 {
    /// How much was added.
    amount: i64,
    /// The number afterwards.
    value: i64,
}

/// The events the plugin publishes.
pub(crate) fn events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![EventSpec::new(CHANGED).version::<ChangedV1>(1).activity()],
        describer: Some(Arc::new(History)),
    }
}

/// The line in the history of a counter.
struct History;

impl ActivityDescriber for History {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        let Ok(changed) = ChangedV1::deserialize(&event.payload) else {
            return Vec::new();
        };
        let text = format!(
            "Added {} to [[{}]], which is now {}",
            changed.amount, event.subject.reference, changed.value
        );
        vec![ActivityDraft::new("added", text, event.payload.clone())]
    }
}

/// A counter.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, schemars::JsonSchema, sqlx::FromRow)]
pub(crate) struct Counter {
    /// The key, such as `CNT-3`.
    pub key: String,
    /// What it counts.
    pub name: String,
    /// The number.
    pub value: i64,
    /// The project it belongs to.
    #[schemars(with = "Option<String>")]
    pub project_id: Option<Uuid>,
}

/// Why something could not be done.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CountersError {
    #[error("you may not do this")]
    Forbidden,
    #[error("there is no such counter or project")]
    NotFound,
    #[error("a counter needs a project here")]
    NoProject,
    #[error("add at most {0} at once")]
    TooMuch(u32),
    #[error(transparent)]
    Db(DbError),
    #[error(transparent)]
    Graph(GraphError),
    #[error(transparent)]
    Events(#[from] EventsError),
    #[error(transparent)]
    Jobs(#[from] JobsError),
}

/// What the database says when a project or a person is not there.
const MISSING: Option<&str> = Some("23503");

impl From<DbError> for CountersError {
    fn from(error: DbError) -> Self {
        if error.sqlstate() == MISSING {
            return Self::NotFound;
        }
        Self::Db(error)
    }
}

impl From<GraphError> for CountersError {
    fn from(error: GraphError) -> Self {
        match error {
            GraphError::Db(error) => error.into(),
            error => Self::Graph(error),
        }
    }
}

impl From<sqlx::Error> for CountersError {
    fn from(error: sqlx::Error) -> Self {
        DbError::from_sqlx(error).into()
    }
}

impl HasErrorCode for CountersError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Forbidden => ErrorCode::Forbidden,
            Self::NotFound => ErrorCode::NotFound,
            Self::NoProject | Self::TooMuch(_) => ErrorCode::ValidationFailed,
            Self::Db(e) => e.error_code(),
            Self::Graph(e) => e.error_code(),
            Self::Events(e) => e.error_code(),
            Self::Jobs(e) => e.error_code(),
        }
    }
}

type Result<T> = std::result::Result<T, CountersError>;

/// The plugin's work. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Counters(Host);

impl Counters {
    pub(crate) fn new(host: &Host) -> Self {
        Self(host.clone())
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx> {
        Ok(Tx::begin(&self.0.db, SCHEMA, cx).await?)
    }

    /// The counters the caller may see.
    pub(crate) async fn list(&self, cx: &Ctx) -> Result<Vec<Counter>> {
        if !module_readable(cx.principal(), MODULE) {
            return Err(CountersError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let all: Vec<Counter> = sqlx::query_as(
            "SELECT key, name, value, project_id FROM counters.counter ORDER BY created_at, id",
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let projects = &cx.principal().projects;
        Ok(all
            .into_iter()
            .filter(|c| c.project_id.is_none_or(|p| projects.contains(p)))
            .collect())
    }

    /// Creates a counter for a person or an agent.
    pub(crate) async fn create(
        &self,
        cx: &Ctx,
        name: &str,
        project_id: Option<Uuid>,
    ) -> Result<(Uuid, Counter)> {
        if !module_writable(cx.principal(), MODULE)
            || project_id.is_some_and(|p| !cx.principal().projects.contains(p))
        {
            return Err(CountersError::Forbidden);
        }
        // Where projects are kept apart, a counter without one would be open to everybody.
        if project_id.is_none() && self.0.settings.get(&ISOLATION) {
            return Err(CountersError::NoProject);
        }
        let mut tx = self.begin(cx).await?;
        let by = Some(cx.principal().user_id.as_uuid());
        let created = self.create_in(&mut tx, cx, name, project_id, by).await?;
        tx.commit().await?;
        Ok(created)
    }

    /// Creates a counter in the caller's transaction. Answers its id too.
    pub(crate) async fn create_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        name: &str,
        project_id: Option<Uuid>,
        created_by: Option<Uuid>,
    ) -> Result<(Uuid, Counter)> {
        let id = Uuid::now_v7();
        let record = NewEntity {
            id,
            prefix: PREFIX,
            title: name.to_owned(),
            chip_state: None,
            acl: Acl::org(),
        };
        let key = self
            .0
            .graph
            .register_entity_in_project(tx, record, project_id)
            .await?
            .to_string();
        sqlx::query(
            "INSERT INTO counters.counter (id, key, name, project_id, created_by, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(&key)
        .bind(name)
        .bind(project_id)
        .bind(created_by)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        let counter = Counter {
            key,
            name: name.to_owned(),
            value: 0,
            project_id,
        };
        Ok((id, counter))
    }

    /// Asks for `amount` to be added. A job does it a moment later.
    pub(crate) async fn add_later(&self, cx: &Ctx, key: &str, amount: i64) -> Result<()> {
        if !module_writable(cx.principal(), MODULE) {
            return Err(CountersError::Forbidden);
        }
        let largest = self.0.settings.get(&LARGEST_STEP);
        if amount.unsigned_abs() > u64::from(largest) {
            return Err(CountersError::TooMuch(largest));
        }
        let mut tx = self.begin(cx).await?;
        let found: Option<(Uuid, Option<Uuid>)> =
            sqlx::query_as("SELECT id, project_id FROM counters.counter WHERE key = $1")
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        let projects = &cx.principal().projects;
        let counter_id = match found {
            Some((id, project)) if project.is_none_or(|p| projects.contains(p)) => id,
            _ => return Err(CountersError::NotFound),
        };
        let jobs = self
            .0
            .jobs
            .get()
            .ok_or_else(|| JobsError::Invalid("the plugin is starting".to_owned()))?;
        // In the same transaction: a job exists exactly when the request succeeded.
        jobs.enqueue(
            &mut tx,
            JobDraft::new(ADD.kind, &AddArgs { counter_id, amount }),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Adds to a counter and says so with an event. `change` is the job's id: the second attempt
    /// of a job that had already done its work changes nothing.
    pub(crate) async fn add(&self, cx: &Ctx, change: Uuid, args: &AddArgs) -> Result<()> {
        let mut tx = self.begin(cx).await?;
        let new = sqlx::query(
            "INSERT INTO counters.change (id, counter_id, amount, made_by, made_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (id) DO NOTHING",
        )
        .bind(change)
        .bind(args.counter_id)
        .bind(args.amount)
        .bind(cx.principal().user_id.as_uuid())
        .bind(cx.now())
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if new {
            let (key, value): (String, i64) = sqlx::query_as(
                "UPDATE counters.counter SET value = value + $2 WHERE id = $1 RETURNING key, value",
            )
            .bind(args.counter_id)
            .bind(args.amount)
            .fetch_one(&mut *tx)
            .await?;
            let subject = Subject {
                reference: key.parse::<Ref>().map_err(|_| CountersError::NotFound)?,
                id: args.counter_id,
                version: None,
            };
            let payload = ChangedV1 {
                amount: args.amount,
                value,
            };
            let event = EventDraft::new(CHANGED, subject, &payload, AclSnapshot::org())?;
            self.0.events.emit(&mut tx, event).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Every new project gets a counter, once.
    pub(crate) async fn for_project(
        &self,
        cx: &Ctx,
        consumer: &str,
        event: EventId,
        project: Uuid,
        name: &str,
    ) -> Result<()> {
        let mut tx = self.begin(cx).await?;
        if wrapt_events::dedupe(&mut tx, consumer, event).await? {
            self.create_in(&mut tx, cx, name, Some(project), None)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Forgets events that cannot arrive again.
    pub(crate) async fn tidy(&self, cx: &Ctx) -> Result<()> {
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "DELETE FROM counters.processed_event WHERE processed_at < now() - interval '90 days'",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
