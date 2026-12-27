//! Seat pool helpers: a fixture wired to the real pool, administrators, buckets and seats.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
use wrapt_threads_api::{
    AcceptPooled, BucketId, BucketProvider, BucketSharing, CreateBucket, CredentialType,
    PoolBucket, SeatPoolService, SetCredential,
};

use super::{Fx, admin, user};

/// A fictional Claude token that must never appear in a response, log line or event.
pub const TOKEN_A: &str = "sk-ant-oat01-fictional-secret-AAAA1111";
pub const TOKEN_B: &str = "sk-ant-oat01-fictional-secret-BBBB2222";
pub const TOKEN_C: &str = "sk-ant-oat01-fictional-secret-CCCC3333";
pub const CODEX_JSON: &str = r#"{"tokens":{"account_id":"acct-fictional-0","access_token":"fictional-codex-access-CCCC3333"}}"#;

impl Fx {
    /// A fixture whose admission uses the real seat pool.
    pub async fn with_pool() -> Self {
        let mut fx = Self::new().await;
        fx.deps.leases = wrapt_threads::pool::pool(fx.events.clone(), fx.clock.clone());
        fx.service = wrapt_threads::service(fx.deps.clone());
        fx.set("threads.loop_reserved", json!(0)).await;
        fx
    }

    /// As [`with_pool`](Self::with_pool) without `[threads] seat_key`.
    pub async fn with_pool_without_key() -> Self {
        let mut fx = Self::with_pool().await;
        fx.deps.seats = Arc::new(AesSeatSecrets::new(None)) as Arc<dyn SeatSecrets>;
        fx.service = wrapt_threads::service(fx.deps.clone());
        fx
    }

    /// The pool service over the fixture's dependencies.
    pub fn pool_service(&self) -> Arc<dyn SeatPoolService> {
        wrapt_threads::pool::service(self.deps.clone())
    }

    /// Dana (user 4), an administrator with a sign-in from just now.
    pub fn admin_cx(&self) -> Ctx {
        let p =
            Principal::new(user(4), Role::Admin, PrincipalKind::Session).with_auth_time(self.now());
        self.cx(p)
    }

    /// An administrator whose last sign-in is old.
    pub fn stale_admin_cx(&self) -> Ctx {
        let p = Principal::new(user(4), Role::Admin, PrincipalKind::Session)
            .with_auth_time(super::plus(self.now(), -3600));
        self.cx(p)
    }

    /// Creates a bucket as the administrator.
    pub async fn bucket(
        &self,
        label: &str,
        provider: BucketProvider,
        sharing: BucketSharing,
        holder: Option<u128>,
        slots: i64,
    ) -> PoolBucket {
        self.pool_service()
            .create_bucket(
                &self.admin_cx(),
                CreateBucket {
                    label: Some(label.to_owned()),
                    provider,
                    plan: Some("Claude Max".to_owned()),
                    sharing,
                    holder_id: holder.map(user),
                    slots: Some(slots),
                    account_email: None,
                    credential: None,
                },
            )
            .await
            .unwrap()
    }

    /// A bucket with a credential, ready to lease.
    pub async fn seat(
        &self,
        label: &str,
        sharing: BucketSharing,
        holder: Option<u128>,
        slots: i64,
        token: &str,
    ) -> PoolBucket {
        let b = self
            .bucket(label, BucketProvider::Anthropic, sharing, holder, slots)
            .await;
        self.pool_service()
            .set_credential(
                &self.admin_cx(),
                b.id,
                SetCredential {
                    credential_type: CredentialType::ClaudeOauthToken,
                    secret: token.to_owned(),
                },
            )
            .await
            .unwrap()
    }

    /// Records the acceptance of pooled seats.
    pub async fn accept_pooled(&self) {
        self.pool_service()
            .accept_pooled(
                &self.admin_cx(),
                AcceptPooled {
                    note: Some("Decided by the owner (fictional).".to_owned()),
                    reference: Some("N-1".to_owned()),
                },
            )
            .await
            .unwrap();
    }

    pub async fn bucket_status(&self, id: BucketId) -> String {
        sqlx::query_scalar("SELECT status FROM threads.capacity_bucket WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// `(state, fence)` of every lease of a thread, oldest first.
    pub async fn leases_of(&self, key: &str) -> Vec<(String, i64)> {
        sqlx::query_as(
            "SELECT l.state, l.fence FROM threads.pool_lease l JOIN threads.thread t ON t.id = l.thread_id
             WHERE t.number = $1 ORDER BY l.fence",
        )
        .bind(super::number_of(key))
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    /// The label of the bucket the thread's active lease holds (members do not see it in the
    /// thread detail any more).
    pub async fn seat_label(&self, key: &str) -> String {
        sqlx::query_scalar(
            "SELECT b.label FROM threads.pool_lease l
             JOIN threads.capacity_bucket b ON b.id = l.bucket_id
             JOIN threads.thread t ON t.id = l.thread_id
             WHERE t.number = $1 AND l.state = 'active'",
        )
        .bind(super::number_of(key))
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// Lease counts by state across the pool.
    pub async fn lease_count(&self, state: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.pool_lease WHERE state = $1")
            .bind(state)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn desired_state(&self, key: &str) -> String {
        sqlx::query_scalar(
            "SELECT s.desired_state FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1",
        )
        .bind(super::number_of(key))
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// Pretends the driver is working: the thread is `idle` with its sandbox ready.
    pub async fn mark_idle(&self, key: &str) {
        self.exec(
            "UPDATE threads.thread SET status = 'idle' WHERE id = $1",
            key,
        )
        .await;
    }
}

pub fn admin_principal() -> Principal {
    admin(4)
}
