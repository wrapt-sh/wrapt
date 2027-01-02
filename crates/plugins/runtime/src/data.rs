//! What Wrapt asks about the plugin's records: the documents of the search index, who may use the
//! files of a record, and the rows for the nightly check of the register.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::{IntoResponse as _, Json, Response};
use axum::routing::post;
use futures_util::StreamExt as _;
use futures_util::future::BoxFuture;
use http::StatusCode;
use tokio::sync::{Mutex, mpsc};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_db::{Schema, Tx};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_files_api::{AttachmentPolicy, serve_attachment_policy};
use wrapt_graph::{EntityKey, EntityMeta, GraphError, RegistrySource};
use wrapt_plugin_link::CallerOf;
use wrapt_plugin_link::wire::{OFF, Record, RecordPage, RecordRow, RecordsAfter};
use wrapt_search_api::{SearchProvider, serve_search_provider};

use crate::builder::{Host, PluginBuilder};
use crate::contracts::answer_of;
use crate::gate::Work;
use crate::serve::{Plugin, Refused, Served, context, input, system, unavailable};

/// The name under which Wrapt waits for records to index, on the channel that wakes its jobs.
const QUEUE_WAKE: &str = "search.queue";
/// The most records in one page.
const PAGE: usize = 1_000;
/// A page ends after this many bytes. An answer may have 10 MB.
const PAGE_BYTES: usize = 4_000_000;
/// How long the rest of a list stays open for the next page.
const OPEN: Duration = Duration::from_secs(60);

/// What answers for the records.
#[derive(Default)]
pub(crate) struct Data {
    search: Option<Arc<dyn SearchProvider>>,
    files: Option<Arc<dyn AttachmentPolicy>>,
    records: Option<Arc<dyn RegistrySource>>,
    /// The list that Wrapt reads now, and the record its next page begins after.
    open: Mutex<Option<(Uuid, Rows)>>,
}

/// The rest of a list. `None` is its end: without it, the list was given up.
type Rows = mpsc::Receiver<Option<Result<EntityMeta, GraphError>>>;

impl Data {
    /// Takes the registrations out of `plugin`.
    pub(crate) fn of(
        plugin: &mut PluginBuilder,
        host: &Host,
        records: &[Record],
    ) -> Result<Self, String> {
        let data = Self {
            search: plugin.search.take().map(|f| f(host)),
            files: plugin.files.take().map(|f| f(host)),
            records: plugin.records.take().map(|f| f(host)),
            open: Mutex::default(),
        };
        let Some(search) = &data.search else {
            return Ok(data);
        };
        for prefix in search.prefixes() {
            let of = records.iter().find(|r| r.prefix == *prefix);
            if of.is_none_or(|r| !search.kinds().contains(&r.entity_type.as_str())) {
                return Err(format!(
                    "the search offers the records {prefix}, which the plugin does not have"
                ));
            }
        }
        plugin.consumers.push(Box::new({
            let search = search.clone();
            move |host| changes(search, host.schema.clone())
        }));
        Ok(data)
    }

    /// The prefixes whose records can be found.
    pub(crate) fn searched(&self) -> Vec<String> {
        let prefixes = self.search.iter().flat_map(|s| s.prefixes());
        prefixes.map(|p| (*p).to_owned()).collect()
    }
}

/// The consumer that puts the records an event changed into the queue of the search index.
fn changes(search: Arc<dyn SearchProvider>, schema: Schema) -> ConsumerSpec {
    let name = format!("{}.search", search.module()).leak();
    let types = EventFilter::Types(search.triggers().to_vec());
    ConsumerSpec::new(name, types, Arc::new(Changes { search, schema }))
}

struct Changes {
    search: Arc<dyn SearchProvider>,
    schema: Schema,
}

impl EventHandler for Changes {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let again = |e: &dyn std::fmt::Display| HandlerError::retryable(e.to_string());
            let (subject, types) = (&event.subject, &event.event_type);
            let also = self.search.also_affected(cx.ctx(), types, subject.id);
            let mut changed = also.await.map_err(|e| again(&e))?;
            if matches!(&subject.reference, Ref::Key(key)
                if self.search.prefixes().contains(&key.key.prefix().as_str()))
            {
                changed.push(subject.id);
            }
            if changed.is_empty() {
                return Ok(());
            }
            let mut tx = Tx::begin(cx.db(), self.schema.clone(), cx.ctx())
                .await
                .map_err(|e| again(&e))?;
            sqlx::query("SELECT wrapt_api_v1.search_queue($1, $2), pg_notify($3, $4)")
                .bind(self.search.module())
                .bind(&changed)
                .bind(wrapt_jobs::WAKE_CHANNEL)
                .bind(QUEUE_WAKE)
                .execute(&mut *tx)
                .await
                .map_err(|e| again(&e))?;
            tx.commit().await.map_err(|e| again(&e))
        })
    }
}

pub(crate) fn router() -> Router<Arc<Served>> {
    Router::new()
        .route("/search/{method}", post(search))
        .route("/files-policy/{method}", post(files))
        .route("/graph/registry", post(registry))
}

pub(crate) fn nothing(what: &str) -> Refused {
    let text = format!("The plugin has no {what}.");
    Refused(StatusCode::NOT_FOUND, "not_found", text)
}

async fn search(
    State(plugin): Plugin,
    Path(method): Path<String>,
    who: CallerOf,
    body: Bytes,
) -> Result<Response, Refused> {
    let cx = system(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let provider = plugin.data.search.clone();
    let provider = provider.ok_or_else(|| nothing("search"))?;
    let _busy = match plugin.gate.enter(Work::Read) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let found = serve_search_provider(&*provider, &cx, &method, &body).await;
    Ok(answer_of(found))
}

/// The caller is the person who wants the file, after Wrapt's own check of the record.
async fn files(
    State(plugin): Plugin,
    Path(method): Path<String>,
    who: CallerOf,
    body: Bytes,
) -> Result<Response, Refused> {
    let cx = context(&who, &plugin.host.clock)?;
    let _known = plugin.host.core.hold(&who);
    let policy = plugin.data.files.clone();
    let policy = policy.ok_or_else(|| nothing("files"))?;
    let _busy = match plugin.gate.enter(Work::Read) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let said = serve_attachment_policy(&*policy, &cx, &method, &body).await;
    Ok(answer_of(said))
}

async fn registry(State(plugin): Plugin, who: CallerOf, body: Bytes) -> Result<Response, Refused> {
    let _: Ctx = system(&who, &plugin.host.clock)?;
    let asked: RecordsAfter = input(&body)?;
    let source = plugin.data.records.clone();
    let source = source.ok_or_else(|| nothing("list of its records"))?;
    let _busy = match plugin.gate.enter(Work::Read) {
        Ok(busy) => busy,
        Err(mode) => return Ok(unavailable(mode)),
    };
    let mut open = plugin.data.open.lock().await;
    let rows = match (asked.after, open.take()) {
        (None, _) => read(source),
        (Some(after), Some((last, rows))) if last == after => rows,
        _ => return Err(given_up()),
    };
    let (page, rest) = page(rows).await?;
    *open = page.next.zip(rest);
    Ok(Json(page).into_response())
}

/// The list cannot go on: the program started again, or nobody asked for a minute.
fn given_up() -> Refused {
    let text = "The list of records is not open any more.".to_owned();
    Refused(StatusCode::SERVICE_UNAVAILABLE, OFF, text)
}

/// Reads the plugin's records while somebody takes them.
fn read(source: Arc<dyn RegistrySource>) -> Rows {
    let (send, rows) = mpsc::channel(PAGE);
    tokio::spawn(async move {
        let mut all = source.registry_rows(None);
        while let Some(row) = all.next().await {
            if send.send_timeout(Some(row), OPEN).await.is_err() {
                return;
            }
        }
        let _ = send.send_timeout(None, OPEN).await;
    });
    rows
}

/// The next page, with the rest of the list if there is more.
async fn page(mut rows: Rows) -> Result<(RecordPage, Option<Rows>), Refused> {
    let (mut found, mut bytes) = (Vec::new(), 0);
    while found.len() < PAGE && bytes < PAGE_BYTES {
        match rows.recv().await {
            Some(Some(Ok(row))) => {
                bytes += 300 + row.title.len() + 40 * row.acl.principals.len();
                found.push(described(row));
            }
            Some(Some(Err(error))) => {
                tracing::error!(%error, "the plugin cannot list its records");
                let text = "The plugin cannot read its records.".to_owned();
                return Err(Refused(StatusCode::INTERNAL_SERVER_ERROR, "internal", text));
            }
            Some(None) => {
                return Ok((
                    RecordPage {
                        rows: found,
                        next: None,
                    },
                    None,
                ));
            }
            None => return Err(given_up()),
        }
    }
    let next = found.last().map(|row| row.id);
    Ok((RecordPage { rows: found, next }, Some(rows)))
}

fn described(row: EntityMeta) -> RecordRow {
    RecordRow {
        id: row.id,
        key: match &row.key {
            EntityKey::Key(key) => key.to_string(),
            EntityKey::Child { parent, child } => format!("{parent}/{child}"),
            EntityKey::External(external) => format!("{}:{}", external.namespace(), external.id()),
        },
        title: row.title,
        chip_state: row.chip_state,
        visibility: row.acl.visibility.as_str().to_owned(),
        principals: row.acl.principals,
        data_class: row.acl.data_class.map(|c| c.as_str().to_owned()),
        state: row.state.as_str().to_owned(),
        updated_at: row.updated_at,
    }
}
