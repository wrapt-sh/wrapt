//! In-crate test support: a store that has no database (every method fails with `Db`), an
//! authority that allows everything, and a lazy pool that never connects. Tests of the actor
//! that need a database run in the contract suite (task 6) over the Postgres store.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::PgConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_db::{Db, Schema, Tx};

use crate::authority::{AuthzError, CollabAuthority, DocAccess, DocId, Need, Verdict};
use crate::deps::CollabDeps;
use crate::error::CollabError;
use crate::store::{
    AppendRow, CandidateRule, ClientHint, CollabStore, FoldWindow, NewRequest, QueuedRequest,
    StoredDoc, StoredSnapshot, UpdateRow,
};

fn no_database<T>() -> Result<T, CollabError> {
    Err(CollabError::Db("no database in this test".to_owned()))
}

/// A store whose every method fails with [`CollabError::Db`].
pub(crate) struct NullStore;

#[async_trait]
#[allow(clippy::too_many_arguments)]
impl CollabStore for NullStore {
    fn schema(&self) -> Schema {
        Schema::new("fake")
    }
    fn request_channel(&self) -> &str {
        "fake_doc_request"
    }
    async fn take_epoch(&self, _: &mut Tx, _: &str, _: Timestamp) -> Result<i64, CollabError> {
        no_database()
    }
    async fn current_epoch_shared(&self, _: &mut Tx) -> Result<Option<i64>, CollabError> {
        no_database()
    }
    async fn lock_doc_write(&self, _: &mut Tx, _: DocId) -> Result<(), CollabError> {
        no_database()
    }
    async fn lock_doc_read(&self, _: &mut PgConnection, _: DocId) -> Result<(), CollabError> {
        no_database()
    }
    async fn unlock_doc_read(&self, _: &mut PgConnection, _: DocId) -> Result<bool, CollabError> {
        no_database()
    }
    async fn lock_compaction(&self, _: &mut Tx, _: DocId) -> Result<(), CollabError> {
        no_database()
    }
    async fn doc_live(&self, _: &mut PgConnection, _: DocId) -> Result<bool, CollabError> {
        no_database()
    }
    async fn load_stored(&self, _: &mut PgConnection, _: DocId) -> Result<StoredDoc, CollabError> {
        no_database()
    }
    async fn append_updates(
        &self,
        _: &mut Tx,
        _: DocId,
        _: &[AppendRow],
        _: Timestamp,
    ) -> Result<i64, CollabError> {
        no_database()
    }
    async fn upsert_client_hints(
        &self,
        _: &mut Tx,
        _: DocId,
        _: &[ClientHint],
        _: Timestamp,
    ) -> Result<(), CollabError> {
        no_database()
    }
    async fn compaction_watermark(&self, _: &mut Tx, _: DocId) -> Result<Option<i64>, CollabError> {
        no_database()
    }
    async fn ensure_snapshot(&self, _: &mut Tx, _: DocId, _: Timestamp) -> Result<(), CollabError> {
        no_database()
    }
    async fn snapshot_for_update(
        &self,
        _: &mut Tx,
        _: DocId,
    ) -> Result<StoredSnapshot, CollabError> {
        no_database()
    }
    async fn updates_to_fold(
        &self,
        _: &mut Tx,
        _: DocId,
        _: FoldWindow,
    ) -> Result<Vec<UpdateRow>, CollabError> {
        no_database()
    }
    async fn write_snapshot(
        &self,
        _: &mut Tx,
        _: DocId,
        _: i64,
        _: &[u8],
        _: &[u8],
        _: Timestamp,
    ) -> Result<bool, CollabError> {
        no_database()
    }
    async fn delete_updates(&self, _: &mut Tx, _: DocId, _: &[i64]) -> Result<(), CollabError> {
        no_database()
    }
    async fn compaction_candidates(
        &self,
        _: &mut Tx,
        _: CandidateRule,
    ) -> Result<Vec<DocId>, CollabError> {
        no_database()
    }
    async fn enqueue_request(&self, _: &mut Tx, _: &NewRequest) -> Result<f64, CollabError> {
        no_database()
    }
    async fn pending_requests(&self, _: &mut Tx, _: i64) -> Result<Vec<Uuid>, CollabError> {
        no_database()
    }
    async fn load_request(
        &self,
        _: &mut Tx,
        _: Uuid,
    ) -> Result<Option<QueuedRequest>, CollabError> {
        no_database()
    }
    async fn claim_request(&self, _: &mut Tx, _: Uuid) -> Result<bool, CollabError> {
        no_database()
    }
    async fn finish_request(&self, _: &mut Tx, _: Uuid, _: &Value) -> Result<(), CollabError> {
        no_database()
    }
    async fn abandon_request(&self, _: &mut Tx, _: Uuid) -> Result<bool, CollabError> {
        no_database()
    }
    async fn request_result(&self, _: &mut Tx, _: Uuid) -> Result<Option<Value>, CollabError> {
        no_database()
    }
    async fn purge_requests(&self, _: &mut Tx, _: Duration) -> Result<u64, CollabError> {
        no_database()
    }
}

/// An authority that lets everyone write everything.
pub(crate) struct OpenAuthority;

#[async_trait]
impl CollabAuthority for OpenAuthority {
    fn enabled(&self, _: &Principal) -> bool {
        true
    }
    async fn verdicts(
        &self,
        _: &Principal,
        docs: &[DocId],
    ) -> Result<HashMap<DocId, Verdict>, CollabError> {
        Ok(docs
            .iter()
            .map(|d| {
                (
                    *d,
                    Verdict::Open(DocAccess {
                        role: "editor".to_owned(),
                        may_write: true,
                        scope: None,
                    }),
                )
            })
            .collect())
    }
    async fn authorize_in_tx(
        &self,
        _: &mut Tx,
        _: &Principal,
        _: DocId,
        _: Need,
    ) -> Result<(), AuthzError> {
        Ok(())
    }
    fn access_channel(&self) -> &str {
        "fake_access"
    }
}

/// A pool that connects lazily to a port nobody listens on: the first use fails fast.
pub(crate) fn dead_db() -> Db {
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(1)
        .username("x");
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(300))
        .connect_lazy_with(options);
    Db::from_pool(pool, Duration::from_secs(5))
}

/// Dependencies over [`NullStore`], [`OpenAuthority`] and [`dead_db`].
pub(crate) fn null_deps() -> CollabDeps {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    CollabDeps {
        db: dead_db(),
        clock,
        store: Arc::new(NullStore),
        authority: Arc::new(OpenAuthority),
    }
}
