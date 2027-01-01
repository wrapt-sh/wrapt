//! D3 handler registrations and their refusals.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use wrapt_core::Ctx;
use wrapt_shell::{RegistryError, ShellRegistry};
use wrapt_shell_api::*;

struct Handler(&'static str);

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        self.0
    }
    fn class(&self) -> ProposalClass {
        ProposalClass::EntityPatch
    }
    async fn validate(
        &self,
        _: &Ctx,
        _: &ProposalView,
        _: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        Err(ApplyError::Unsupported)
    }
    async fn apply(&self, _: &Ctx, _: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        Err(ApplyError::Unsupported)
    }
    async fn revert(&self, _: &Ctx, _: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        Err(ApplyError::Unsupported)
    }
    async fn settle(
        &self,
        _: ProposalId,
        _: Operation,
        _: Attempt,
    ) -> Result<Settled, SettleError> {
        Ok(Settled::NotApplied)
    }
    async fn render_diff(&self, _: &Ctx, _: &ProposalView) -> Result<DiffDoc, ApplyError> {
        Err(ApplyError::Unsupported)
    }
}

#[test]
fn review_handler_registry_preserves_the_registered_handler() {
    let handler: Arc<dyn ApplyHandler> = Arc::new(Handler("crm.fixture_field2"));
    let reg = ShellRegistry::builder()
        .apply_handler(handler.clone())
        .build()
        .unwrap();
    assert!(Arc::ptr_eq(
        &reg.apply_handler("crm.fixture_field2").unwrap(),
        &handler
    ));
    assert!(reg.apply_handler("notes.missing").is_none());
    assert_eq!(handler.expires_after(), None);
}

#[test]
fn review_handler_registry_refuses_bad_kinds() {
    for kind in [
        "field",
        "CRM.field",
        "crm.",
        ".field",
        "crm.a.b",
        "crm.A",
        "crm.1a",
        "crm._field",
        "cr_m.field",
        "crm.f-1",
        "crm.f\n",
    ] {
        let error = ShellRegistry::builder()
            .apply_handler(Arc::new(Handler(kind)))
            .build()
            .unwrap_err();
        assert!(
            matches!(error, RegistryError::BadProposalKind(_)),
            "{kind}: {error:?}"
        );
    }
}

#[test]
fn review_handler_registry_refuses_unknown_module_duplicates_and_review() {
    let error = ShellRegistry::builder()
        .apply_handler(Arc::new(Handler("widgets.field")))
        .build()
        .unwrap_err();
    assert!(matches!(error, RegistryError::UnknownProposalModule { .. }));
    let error = ShellRegistry::builder()
        .apply_handler(Arc::new(Handler("crm.field")))
        .apply_handler(Arc::new(Handler("crm.field")))
        .build()
        .unwrap_err();
    assert_eq!(
        error,
        RegistryError::DuplicateProposalKind("crm.field".into())
    );
    let error = ShellRegistry::builder()
        .apply_handler(Arc::new(Handler("review.field")))
        .build()
        .unwrap_err();
    assert_eq!(error, RegistryError::ReviewHandler("review.field".into()));
}

#[test]
fn installed_plugins_bring_kinds_and_take_none_of_others() {
    let part = |module, kind| {
        let handler = Arc::new(Handler(kind));
        (module, ShellRegistry::builder().apply_handler(handler))
    };
    let reg = ShellRegistry::builder()
        .apply_handler(Arc::new(Handler("crm.field")))
        .build()
        .unwrap();
    // The name of a plugin of others can have more than one word.
    assert_eq!(reg.set_plugins([part("acme_desk", "acme_desk.reply")]), []);
    assert!(reg.apply_handler("acme_desk.reply").is_some());
    for (module, kind) in [
        ("acme_desk", "crm.field"),
        ("acme_desk", "notes.edit"),
        ("crm", "crm.field"),
        ("review", "review.field"),
    ] {
        assert_eq!(reg.set_plugins([part(module, kind)]).len(), 1, "{kind}");
        assert!(reg.apply_handler("notes.edit").is_none());
        assert!(reg.apply_handler("review.field").is_none());
        assert!(reg.apply_handler("crm.field").is_some());
    }
}
