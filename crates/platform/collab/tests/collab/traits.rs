//! Compile-level contract test: an in-memory store and authority implement every method of the
//! traits, and the runtime's seams are usable as trait objects. Methods that take a transaction
//! are never called here (no database); they only have to exist with the right signature.
#![allow(clippy::unwrap_used, clippy::too_many_arguments)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_collab::{
    AppendRow, AuthzError, CandidateRule, ClientHint, CollabAuthority, CollabConfig, CollabError,
    CollabHooks, CollabStore, DocAccess, DocId, DocumentHook, FoldWindow, HandledRequest, Need,
    NewRequest, OpError, QueuedRequest, RequestCx, RequestHandler, StoredDoc, StoredSnapshot,
    UpdateRow, Verdict,
};
use wrapt_core::principal::Principal;
use wrapt_core::time::Timestamp;
use wrapt_db::{Schema, Tx};
use yrs::Doc;

#[derive(Default)]
struct MemStore {
    epoch: Mutex<i64>,
    updates: Mutex<Vec<(DocId, UpdateRow)>>,
}

#[async_trait]
impl CollabStore for MemStore {
    fn schema(&self) -> Schema {
        Schema::new("fake")
    }
    fn request_channel(&self) -> &str {
        "fake_doc_request"
    }
    async fn take_epoch(&self, _: &mut Tx, _: &str, _: Timestamp) -> Result<i64, CollabError> {
        let mut epoch = self.epoch.lock().unwrap();
        *epoch += 1;
        Ok(*epoch)
    }
    async fn current_epoch_shared(&self, _: &mut Tx) -> Result<Option<i64>, CollabError> {
        Ok(Some(*self.epoch.lock().unwrap()))
    }
    async fn lock_doc_write(&self, _: &mut Tx, _: DocId) -> Result<(), CollabError> {
        Ok(())
    }
    async fn lock_doc_read(&self, _: &mut PgConnection, _: DocId) -> Result<(), CollabError> {
        Ok(())
    }
    async fn unlock_doc_read(&self, _: &mut PgConnection, _: DocId) -> Result<bool, CollabError> {
        Ok(true)
    }
    async fn lock_compaction(&self, _: &mut Tx, _: DocId) -> Result<(), CollabError> {
        Ok(())
    }
    async fn doc_live(&self, _: &mut PgConnection, _: DocId) -> Result<bool, CollabError> {
        Ok(true)
    }
    async fn load_stored(
        &self,
        _: &mut PgConnection,
        doc: DocId,
    ) -> Result<StoredDoc, CollabError> {
        let updates = self
            .updates
            .lock()
            .unwrap()
            .iter()
            .filter(|(d, _)| *d == doc)
            .map(|(_, r)| r.clone())
            .collect();
        Ok(StoredDoc {
            snapshot: None,
            updates,
        })
    }
    async fn append_updates(
        &self,
        _: &mut Tx,
        doc: DocId,
        rows: &[AppendRow],
        _: Timestamp,
    ) -> Result<i64, CollabError> {
        let mut all = self.updates.lock().unwrap();
        let mut seq = i64::try_from(all.len()).unwrap();
        for row in rows {
            seq += 1;
            all.push((
                doc,
                UpdateRow {
                    seq,
                    bytes: row.bytes.clone(),
                },
            ));
        }
        Ok(seq)
    }
    async fn upsert_client_hints(
        &self,
        _: &mut Tx,
        _: DocId,
        _: &[ClientHint],
        _: Timestamp,
    ) -> Result<(), CollabError> {
        Ok(())
    }
    async fn compaction_watermark(&self, _: &mut Tx, _: DocId) -> Result<Option<i64>, CollabError> {
        Ok(None)
    }
    async fn ensure_snapshot(&self, _: &mut Tx, _: DocId, _: Timestamp) -> Result<(), CollabError> {
        Ok(())
    }
    async fn snapshot_for_update(
        &self,
        _: &mut Tx,
        _: DocId,
    ) -> Result<StoredSnapshot, CollabError> {
        Ok(StoredSnapshot {
            upto_seq: 0,
            state: Vec::new(),
        })
    }
    async fn updates_to_fold(
        &self,
        _: &mut Tx,
        _: DocId,
        _: FoldWindow,
    ) -> Result<Vec<UpdateRow>, CollabError> {
        Ok(Vec::new())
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
        Ok(true)
    }
    async fn delete_updates(&self, _: &mut Tx, _: DocId, _: &[i64]) -> Result<(), CollabError> {
        Ok(())
    }
    async fn compaction_candidates(
        &self,
        _: &mut Tx,
        _: CandidateRule,
    ) -> Result<Vec<DocId>, CollabError> {
        Ok(Vec::new())
    }
    async fn enqueue_request(&self, _: &mut Tx, _: &NewRequest) -> Result<f64, CollabError> {
        Ok(10.0)
    }
    async fn pending_requests(&self, _: &mut Tx, _: i64) -> Result<Vec<Uuid>, CollabError> {
        Ok(Vec::new())
    }
    async fn load_request(
        &self,
        _: &mut Tx,
        _: Uuid,
    ) -> Result<Option<QueuedRequest>, CollabError> {
        Ok(None)
    }
    async fn claim_request(&self, _: &mut Tx, _: Uuid) -> Result<bool, CollabError> {
        Ok(true)
    }
    async fn finish_request(&self, _: &mut Tx, _: Uuid, _: &Value) -> Result<(), CollabError> {
        Ok(())
    }
    async fn abandon_request(&self, _: &mut Tx, _: Uuid) -> Result<bool, CollabError> {
        Ok(true)
    }
    async fn request_result(&self, _: &mut Tx, _: Uuid) -> Result<Option<Value>, CollabError> {
        Ok(None)
    }
    async fn purge_requests(&self, _: &mut Tx, _: Duration) -> Result<u64, CollabError> {
        Ok(0)
    }
}

struct OpenAuthority;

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

struct NoopHooks;
impl CollabHooks for NoopHooks {}

struct Normalizer;
impl DocumentHook for Normalizer {
    fn on_load(&self, _: &mut Doc) {}
    fn after_update(&self, _: &mut Doc, _: Option<i64>) {}
}

struct Echo;
#[async_trait]
impl RequestHandler for Echo {
    fn need(&self, kind: &str) -> Option<Need> {
        (kind == "read").then_some(Need::Read)
    }
    async fn handle(&self, _: &mut Tx, cx: &RequestCx<'_>) -> Result<HandledRequest, OpError> {
        Ok(HandledRequest::result(cx.body.clone()))
    }
}

#[tokio::test]
async fn traits_are_object_safe_and_usable_without_a_database() {
    let store: Arc<dyn CollabStore> = Arc::new(MemStore::default());
    let authority: Arc<dyn CollabAuthority> = Arc::new(OpenAuthority);
    let config = CollabConfig {
        hooks: Some(Arc::new(NoopHooks)),
        document_hook: Some(Arc::new(Normalizer)),
        request_handler: Some(Arc::new(Echo)),
        ..CollabConfig::default()
    };
    assert_eq!(store.schema().name(), "fake");
    assert_eq!(store.leader_lock_key(), "fake.collab");
    assert_eq!(store.request_channel(), "fake_doc_request");
    assert_eq!(authority.access_channel(), "fake_access");
    assert!(authority.subscribe().is_none());
    assert!(config.request_handler.as_ref().unwrap().need("read") == Some(Need::Read));
    assert!(
        config
            .request_handler
            .as_ref()
            .unwrap()
            .need("write")
            .is_none()
    );
}

#[tokio::test]
async fn authority_batch_verdicts_cover_every_document() {
    let authority = OpenAuthority;
    let principal = Principal::new(
        wrapt_core::id::UserId::new(),
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Session,
    );
    let docs = [Uuid::now_v7(), Uuid::now_v7()];
    let verdicts = authority.verdicts(&principal, &docs).await.unwrap();
    assert_eq!(verdicts.len(), 2);
    assert!(matches!(
        verdicts[&docs[0]],
        Verdict::Open(DocAccess {
            may_write: true,
            scope: None,
            ..
        })
    ));
    assert_eq!(
        authority.parse_notice("anything"),
        wrapt_collab::AccessEvent::All
    );
}
