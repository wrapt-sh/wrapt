//! The note of a counter: a text that several people write at the same time.
//!
//! The document engine of Wrapt (`wrapt-collab`) does the work. It keeps the open documents, saves
//! them several times a second and tells a browser what is saved. The plugin says who may open a
//! note, and where it lies. A change that a browser was not told is saved is sent again when it
//! connects the next time, so a pause or a crash loses nothing.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_authz::{ProjectFacts, module_readable, module_writable, project_visible};
use wrapt_collab::{
    AppendRow, AuthzError, Caller, ClosedReason, CollabAuthority, CollabConfig, CollabDeps,
    CollabError, CollabRuntime, CollabStore, DocAccess, DocId, DocMeta, DocOps, DocRequest,
    HandledRequest, LoadOptions, Need, OpError, PgCollabStore, RequestCx, RequestHandler,
    SocketDeps, Verdict, compact, load_document,
};
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_db::{DbError, Tx};
use wrapt_doc_format::yjs;
use wrapt_plugin_runtime::{Host, WebSockets};
use wrapt_privacy_api::Redactor;
use yrs::{GetString as _, Text as _, Transact as _, WriteTxn as _};

use crate::MODULE;
use crate::counters::{Counters, SCHEMA};

/// The path in the manifest (`process.websockets`).
pub(crate) const PATH: &str = "/api/v1/counters/live";
/// The name of the text in the document.
const TEXT: &str = "t";
/// The request that puts another text in the place of a note.
const REPLACE: &str = "replace";
/// How long a pause waits for the last changes. The runtime waits a little longer.
const SAVE: Duration = Duration::from_secs(3);

/// What the plugin answers at [`PATH`].
pub(crate) fn live(host: &Host) -> WebSockets {
    let collab = CollabRuntime::with_config(
        CollabDeps {
            db: host.db.clone(),
            clock: host.clock.clone(),
            store: store(),
            authority: Arc::new(Access(Counters::new(host))),
        },
        CollabConfig {
            graceful_flush_timeout: SAVE,
            request_handler: Some(Arc::new(Requests)),
            ..CollabConfig::default()
        },
    );
    let sign_in = host.sign_in.clone();
    let socket = SocketDeps {
        realtime: sign_in.realtime(),
        recheck: sign_in.recheck(),
        evict_cached_user: Arc::new(|_| {}),
        authenticator: Arc::new(sign_in),
    };
    WebSockets {
        routes: wrapt_collab::routes(collab.clone(), socket, PATH),
        run: Arc::new(move |end| {
            let collab = collab.clone();
            Box::pin(async move { collab.run(end).await })
        }),
    }
}

fn store() -> Arc<dyn CollabStore> {
    Arc::new(PgCollabStore::new(SCHEMA, Arc::new(Notes)))
}

/// Every counter has a note.
struct Notes;

#[async_trait]
impl DocMeta for Notes {
    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError> {
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM counters.counter WHERE id = $1)")
            .bind(doc)
            .fetch_one(conn)
            .await
            .map_err(|e| DbError::from_sqlx(e).into())
    }
}

/// Who sees a counter reads its note, and who may change a counter writes it. Nobody does in a
/// project where the plugin is off.
struct Access(Counters);

fn access(who: &Principal, project: Option<Uuid>) -> Option<DocAccess> {
    let here = |p| project_visible(who, MODULE, &ProjectFacts::in_project(p));
    let sees = module_readable(who, MODULE) && project.is_none_or(here);
    sees.then(|| {
        let may_write = module_writable(who, MODULE);
        DocAccess {
            role: if may_write { "editor" } else { "viewer" }.to_owned(),
            may_write,
            scope: project,
        }
    })
}

#[async_trait]
impl CollabAuthority for Access {
    /// A plugin that is off has no open sockets.
    fn enabled(&self, _: &Principal) -> bool {
        true
    }

    async fn verdicts(
        &self,
        who: &Principal,
        docs: &[DocId],
    ) -> Result<HashMap<DocId, Verdict>, CollabError> {
        let cx = Ctx::system("counters.note", self.0.clock());
        let mut tx = Tx::begin(self.0.db(), SCHEMA, &cx).await?;
        let found: Vec<(Uuid, Option<Uuid>)> =
            sqlx::query_as("SELECT id, project_id FROM counters.counter WHERE id = ANY($1)")
                .bind(docs)
                .fetch_all(&mut *tx)
                .await
                .map_err(DbError::from_sqlx)?;
        tx.rollback().await?;
        Ok(found
            .into_iter()
            .map(|(id, project)| {
                let closed = Verdict::Closed(ClosedReason::Removed);
                (id, access(who, project).map_or(closed, Verdict::Open))
            })
            .collect())
    }

    async fn authorize_in_tx(
        &self,
        tx: &mut Tx,
        who: &Principal,
        doc: DocId,
        need: Need,
    ) -> Result<(), AuthzError> {
        let found: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT project_id FROM counters.counter WHERE id = $1 FOR UPDATE")
                .bind(doc)
                .fetch_optional(&mut **tx)
                .await
                .map_err(|_| AuthzError::Unavailable)?;
        let project = found.ok_or(AuthzError::NotFound)?;
        if who.is_system() {
            return Ok(());
        }
        match access(who, project) {
            None => Err(AuthzError::NotFound),
            Some(access) if need == Need::Write && !access.may_write => Err(AuthzError::Forbidden),
            Some(_) => Ok(()),
        }
    }

    /// Nobody says anything there: the project of a counter never changes, and what changes about a
    /// person comes from Wrapt.
    fn access_channel(&self) -> &'static str {
        "counters_access"
    }
}

/// What the plugin itself does to an open note.
struct Requests;

#[async_trait]
impl RequestHandler for Requests {
    fn need(&self, _: &str) -> Option<Need> {
        Some(Need::Write)
    }

    async fn handle(&self, tx: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError> {
        let refused = |why: String| OpError::Refused { message: why };
        let Some(text) = cx.body["text"].as_str().filter(|_| cx.kind == REPLACE) else {
            return Err(refused("there is no such request".to_owned()));
        };
        let update = yjs::diff_update(cx.live, None, |change, _| {
            let note = change.get_or_insert_text(TEXT);
            let length = note.len(change);
            note.remove_range(change, 0, length);
            note.insert(change, 0, text);
        })
        .map_err(|e| refused(e.to_string()))?;
        let row = AppendRow {
            bytes: update.clone(),
            actor_ids: vec![cx.caller.principal().user_id.as_uuid()],
            agent_edit_id: None,
        };
        let seq = cx.store.append_updates(tx, cx.doc, &[row], cx.now).await?;
        Ok(HandledRequest {
            result: json!(null),
            update: Some(update),
            doc_seq: Some(seq),
            awareness: Vec::new(),
        })
    }
}

impl Counters {
    /// The saved note of a counter. A note that nobody has written is empty.
    pub(crate) async fn note(&self, counter: Uuid) -> Result<String, CollabError> {
        let options = LoadOptions::default();
        let loaded = load_document(self.db(), &*store(), counter, &options).await?;
        let note = loaded.doc.get_or_insert_text(TEXT);
        Ok(note.get_string(&loaded.doc.transact()))
    }

    /// Makes one of the many stored changes of each note, and forgets old requests.
    pub(crate) async fn fold_notes(&self) -> Result<(), CollabError> {
        let (db, store, clock) = (self.db(), store(), self.clock());
        for note in compact::candidates(db, &*store, &clock, 1000).await? {
            compact::compact_doc(db, &*store, &clock, None, note, compact::MIN_ROW_AGE).await?;
        }
        let day = Duration::from_secs(24 * 3600);
        wrapt_collab::purge_requests(db, &*store, &clock, day).await?;
        Ok(())
    }

    /// Takes a person's name out of every note, also out of one that people write in at this
    /// moment and out of what was deleted from it before. Answers how many notes changed.
    pub(crate) async fn forget_in_notes(
        &self,
        cx: &Ctx,
        names: &Redactor,
    ) -> Result<u64, CollabError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let written: Vec<Uuid> = sqlx::query_scalar(
            "SELECT doc_id FROM counters.doc_update UNION SELECT doc_id FROM counters.doc_snapshot",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        tx.rollback().await?;
        // Whoever has the documents open makes the change, and everybody sees it at once.
        let open = DocOps::queue_only(
            self.db().clone(),
            self.clock(),
            store(),
            CollabConfig::default().request_deadline,
        );
        let itself = Caller::new(cx.actor().clone(), Principal::system());
        let mut changed = 0;
        for note in written {
            if let Some(text) = names.redact(&self.note(note).await?) {
                let request = DocRequest::new(REPLACE, json!({ "text": text }));
                let done: Value = open
                    .call(note, request, &itself)
                    .await
                    .map_err(|e| CollabError::Hook(e.to_string()))?;
                debug_assert!(done.is_null());
                changed += 1;
            }
            // The stored changes keep what was deleted until they become one.
            let (store, clock) = (store(), self.clock());
            compact::compact_doc(self.db(), &*store, &clock, None, note, Duration::ZERO).await?;
        }
        Ok(changed)
    }
}
