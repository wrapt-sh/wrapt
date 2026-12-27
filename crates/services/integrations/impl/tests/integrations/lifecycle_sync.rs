//! SV3b D11: `LifecycleChange::Sync` and `TokenSource::webhook`.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::sync::{Arc, Mutex};

use secrecy::{ExposeSecret, SecretString};
use support::World;
use tracing::field::{Field, Visit};
use tracing::span;
use tracing::{Event, Metadata, Subscriber};
use wrapt_integrations::PutOptions;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::sdk::{CredentialKind, Handled, LifecycleChange};
use wrapt_jobs::JobState;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

const SYNC: &str = "integrations.sync";

struct Hooked {
    w: World,
    id: ConnectionId,
    token: String,
}

async fn hooked() -> Hooked {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    // finish the connect-time backfill
    drain_until_idle(&w.jobs, &w.db, DrainOptions::new())
        .await
        .unwrap();
    Hooked { w, id, token }
}

impl Hooked {
    async fn sync_delivery(&self, key: &str) {
        self.w
            .connectors
            .fake
            .state()
            .handle_script
            .lock()
            .unwrap()
            .push_back(Ok(Handled::Lifecycle(vec![LifecycleChange::Sync {
                stream: "items".to_owned(),
            }])));
        let delivery = self.w.receive(&self.token, "acct-1", key, "r1").await;
        self.w.svc.process_delivery(delivery, 1, 10).await.unwrap();
        assert_eq!(
            self.w.delivery_status(key).await,
            ("processed".to_owned(), None)
        );
    }

    async fn open_syncs(&self) -> Vec<serde_json::Value> {
        jobs_of_kind(&self.w.jobs, &self.w.db, SYNC)
            .await
            .unwrap()
            .into_iter()
            .filter(|j| j.state != JobState::Completed)
            .map(|j| j.args)
            .collect()
    }
}

#[tokio::test]
async fn lifecycle_sync_enqueues_incremental_for_active_connection() {
    let h = hooked().await;
    h.sync_delivery("d-1").await;
    let open = h.open_syncs().await;
    assert_eq!(open.len(), 1, "{open:?}");
    assert_eq!(open[0]["connection_id"], h.id.as_uuid().to_string());
    assert_eq!(open[0]["stream"], "items");
    assert_eq!(open[0]["mode"], "incremental");
}

#[tokio::test]
async fn lifecycle_sync_is_noop_while_run_queued_or_running() {
    let h = hooked().await;
    h.sync_delivery("d-1").await;
    // a job is already queued for the key: nothing new
    h.sync_delivery("d-2").await;
    assert_eq!(h.open_syncs().await.len(), 1);
    // a run under way (its job finished or not): nothing new, nothing fails
    drain_until_idle(&h.w.jobs, &h.w.db, DrainOptions::new())
        .await
        .unwrap();
    sqlx::query("UPDATE integrations.sync_cursor SET status = 'running' WHERE connection_id = $1")
        .bind(h.id.as_uuid())
        .execute(h.w.test.admin())
        .await
        .unwrap();
    h.sync_delivery("d-3").await;
    assert!(h.open_syncs().await.is_empty());
}

#[tokio::test]
async fn lifecycle_sync_ignored_for_paused_and_revoked() {
    let h = hooked().await;
    sqlx::query("UPDATE integrations.sync_cursor SET status = 'paused' WHERE connection_id = $1")
        .bind(h.id.as_uuid())
        .execute(h.w.test.admin())
        .await
        .unwrap();
    h.sync_delivery("d-1").await;
    assert!(h.open_syncs().await.is_empty(), "paused stream");
    sqlx::query("UPDATE integrations.sync_cursor SET status = 'idle' WHERE connection_id = $1")
        .bind(h.id.as_uuid())
        .execute(h.w.test.admin())
        .await
        .unwrap();
    h.w.svc
        .set_status(&h.w.system(), h.id, Status::NeedsReauth, Some("x"))
        .await
        .unwrap();
    h.sync_delivery("d-2").await;
    assert!(h.open_syncs().await.is_empty(), "needs_reauth");
    h.w.svc
        .set_status(&h.w.system(), h.id, Status::Revoked, Some("x"))
        .await
        .unwrap();
    // a delivery for a revoked connection is ignored before its handler runs
    let delivery = h.w.receive(&h.token, "acct-1", "d-3", "r1").await;
    h.w.svc.process_delivery(delivery, 1, 10).await.unwrap();
    assert!(h.open_syncs().await.is_empty(), "revoked");
}

/// Records the `purpose` of every event on the credential audit target.
#[derive(Clone, Default)]
struct AuditLog(Arc<Mutex<Vec<String>>>);

struct Purpose(Option<String>);

impl Visit for Purpose {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "purpose" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

impl Subscriber for AuditLog {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        if event.metadata().target() == "wrapt_integrations::audit" {
            let mut purpose = Purpose(None);
            event.record(&mut purpose);
            if let Some(p) = purpose.0 {
                self.0.lock().unwrap().push(p);
            }
        }
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
}

#[tokio::test]
async fn token_source_webhook_returns_path_and_newest_secret() {
    let w = World::new().await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;
    // a second webhook_secret version, the first still active (a rotation overlap)
    let mut tx = w.tx().await;
    w.svc
        .credentials()
        .put_secret(
            &mut tx,
            id,
            CredentialKind::WebhookSecret,
            &SecretString::from("whs-newer".to_owned()),
            PutOptions {
                keep_previous_active: true,
                ..PutOptions::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let info = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap().connection;
    let log = AuditLog::default();
    let guard = tracing::subscriber::set_default(log.clone());
    let endpoint = w
        .svc
        .token_source(&info)
        .webhook()
        .await
        .unwrap()
        .expect("a webhook");
    drop(guard);
    assert_eq!(endpoint.path, format!("/v1/fake/{token}"));
    assert_eq!(endpoint.secret.unwrap().expose_secret(), "whs-newer");
    let purposes = log.0.lock().unwrap().clone();
    assert!(
        !purposes.is_empty() && purposes.iter().all(|p| p == "webhook_endpoint"),
        "{purposes:?}"
    );
}

#[tokio::test]
async fn token_source_webhook_none_without_token_and_no_secret() {
    let w = World::new().await;
    // a connection without a webhook token (a connector that takes no webhooks)
    let id = w.connect_fake("acct-1").await;
    sqlx::query("UPDATE integrations.connection SET webhook_token = NULL WHERE id = $1")
        .bind(id.as_uuid())
        .execute(w.test.admin())
        .await
        .unwrap();
    let info = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap().connection;
    assert!(w.svc.token_source(&info).webhook().await.unwrap().is_none());
    // a token but no secret
    let id = w.connect_fake("acct-2").await;
    let info = w.svc.conn_ctx_by_id(id).await.unwrap().unwrap().connection;
    let endpoint = w.svc.token_source(&info).webhook().await.unwrap().unwrap();
    assert!(endpoint.secret.is_none());
}
