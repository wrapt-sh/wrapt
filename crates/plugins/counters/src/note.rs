//! The note of a counter: a text that several people write at the same time.
//!
//! The document engine of Wrapt (`wrapt-collab`) does the work. It keeps the open documents, saves
//! them several times a second and tells a browser what is saved. The plugin says who may open a
//! note, and where it lies. A change that a browser was not told is saved is sent again when it
//! connects the next time, so a pause or a crash loses nothing.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_authz::{module_readable, module_writable};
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
use wrapt_plugin_runtime::{Host, NotSaved, WebSockets};
use wrapt_privacy_api::{Redactor, SubjectIdentifiers};
use yrs::{GetString as _, Text as _, Transact as _, WriteTxn as _};

use crate::MODULE;
use crate::counters::{Counters, SCHEMA, reaches};

/// The path in the manifest (`process.websockets`).
pub(crate) const PATH: &str = "/api/v1/counters/live";
/// The name of the text in the document.
const TEXT: &str = "t";
/// The request that takes a person's names out of a note.
const FORGET: &str = "forget";
/// How long a stop tries to save the last changes. A pause waits two seconds longer.
const SAVE: Duration = Duration::from_secs(5);

/// The notes that are open. The sockets and whoever changes a note without one share them.
#[derive(Clone, Default)]
pub(crate) struct OpenNotes(Arc<OnceLock<CollabRuntime>>);

impl OpenNotes {
    fn engine(&self, host: &Host) -> CollabRuntime {
        let engine = || {
            CollabRuntime::with_config(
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
            )
        };
        self.0.get_or_init(engine).clone()
    }

    /// Changes notes, also those that people write in at this moment.
    pub(crate) fn changes(&self, host: &Host) -> DocOps {
        DocOps::in_process(self.engine(host))
    }
}

/// What the plugin answers at [`PATH`].
pub(crate) fn live(host: &Host, notes: &OpenNotes) -> WebSockets {
    let collab = notes.engine(host);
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
            Box::pin(async move { collab.run(end).await.map_err(|_| NotSaved) })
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
    let sees = module_readable(who, MODULE) && reaches(who, project);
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
        if cx.kind != FORGET {
            return Err(refused("there is no such request".to_owned()));
        }
        let who: SubjectIdentifiers =
            serde_json::from_value(cx.body.clone()).map_err(|e| refused(e.to_string()))?;
        let names = Redactor::new(&who).map_err(|e| refused(e.to_string()))?;
        // The text is read here, where the change is written: what somebody wrote a moment ago is
        // neither overwritten nor left as it is.
        let note = cx.live.get_or_insert_text(TEXT);
        let text = note.get_string(&cx.live.transact());
        let Some(text) = names.redact(&text) else {
            return Ok(HandledRequest::result(json!(false)));
        };
        let update = yjs::diff_update(cx.live, None, |change, _| {
            let note = change.get_or_insert_text(TEXT);
            let length = note.len(change);
            note.remove_range(change, 0, length);
            note.insert(change, 0, &text);
        })
        .map_err(|e| refused(e.to_string()))?;
        let row = AppendRow {
            bytes: update.clone(),
            actor_ids: vec![cx.caller.principal().user_id.as_uuid()],
            agent_edit_id: None,
        };
        let seq = cx.store.append_updates(tx, cx.doc, &[row], cx.now).await?;
        Ok(HandledRequest {
            result: json!(true),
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

    /// Makes one of the many stored changes of each note.
    pub(crate) async fn fold_notes(&self) -> Result<(), CollabError> {
        let (db, store, clock) = (self.db(), store(), self.clock());
        for note in compact::candidates(db, &*store, &clock, 1000).await? {
            compact::compact_doc(db, &*store, &clock, None, note, compact::MIN_ROW_AGE).await?;
        }
        Ok(())
    }

    /// Takes a person's name out of every note, also out of one that people write in at this
    /// moment and out of what was deleted from it before. Answers how many notes changed.
    pub(crate) async fn forget_in_notes(
        &self,
        open: &DocOps,
        cx: &Ctx,
        who: &SubjectIdentifiers,
    ) -> Result<u64, CollabError> {
        let mut tx = Tx::begin(self.db(), SCHEMA, cx).await?;
        let written: Vec<Uuid> = sqlx::query_scalar(
            "SELECT doc_id FROM counters.doc_update UNION SELECT doc_id FROM counters.doc_snapshot",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        tx.rollback().await?;
        let itself = Caller::new(cx.actor().clone(), Principal::system());
        let mut changed = 0;
        for note in written {
            // Whoever has the note open makes the change, and everybody sees it at once.
            let request = DocRequest::new(FORGET, json!(who));
            let named = open.call(note, request, &itself).await;
            let named = named.map_err(|e| CollabError::Hook(e.to_string()))?;
            changed += u64::from(named == Value::Bool(true));
            // The stored changes keep what was deleted until they become one.
            let (store, clock) = (store(), self.clock());
            compact::compact_doc(self.db(), &*store, &clock, None, note, Duration::ZERO).await?;
        }
        Ok(changed)
    }
}
