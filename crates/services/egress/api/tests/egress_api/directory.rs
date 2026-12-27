#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_egress_api::internal::{EgressDenial, SandboxEgress};
use wrapt_egress_api::{DirectoryError, EffectivePolicy, EgressDirectory};

struct Fake;

#[async_trait]
impl EgressDirectory for Fake {
    async fn sandboxes(&self, _cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        Ok(Vec::new())
    }
    async fn policy_for_subject(
        &self,
        _cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        Ok((subject == "TH-1").then(EffectivePolicy::deny_all))
    }
    async fn record_denials(&self, _cx: &Ctx, _d: &[EgressDenial]) -> Result<(), DirectoryError> {
        Err(DirectoryError::Unavailable("down".into()))
    }
}

/// The trait must stay object safe: the core holds providers as `Arc<dyn EgressDirectory>`.
#[test]
fn the_trait_is_object_safe_and_send_sync() {
    fn assert_send_sync<T: Send + Sync + ?Sized>(_: &T) {}
    let dir: Arc<dyn EgressDirectory> = Arc::new(Fake);
    assert_send_sync(&*dir);
    assert!(
        DirectoryError::Unavailable("down".into())
            .to_string()
            .contains("down")
    );
}
