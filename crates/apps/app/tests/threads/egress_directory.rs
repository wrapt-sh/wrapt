//! The composite egress directory (AG3 plan D8): the union of the registered providers, the
//! first answer for a subject, denials to every provider, and an error from any provider is an
//! error of the whole.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_app::egress::CompositeEgressDirectory;
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_egress_api::internal::{Channel, EgressDenial, Integrations, SandboxEgress};
use wrapt_egress_api::{DirectoryError, EffectivePolicy, EgressDirectory};

struct Provider {
    sandboxes: Vec<SandboxEgress>,
    policy_for: Option<&'static str>,
    fail: bool,
    denials: Mutex<Vec<EgressDenial>>,
}

impl Provider {
    fn new(sandboxes: &[&str], policy_for: Option<&'static str>, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            sandboxes: sandboxes
                .iter()
                .map(|id| SandboxEgress {
                    sandbox: (*id).to_owned(),
                    subject: "TH-1".to_owned(),
                    addresses: vec!["10.20.0.5".parse().unwrap()],
                    policy: EffectivePolicy::deny_all(),
                    integrations: Integrations::default(),
                })
                .collect(),
            policy_for,
            fail,
            denials: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl EgressDirectory for Provider {
    async fn sandboxes(&self, _cx: &Ctx) -> Result<Vec<SandboxEgress>, DirectoryError> {
        if self.fail {
            Err(DirectoryError::Unavailable("fictional".to_owned()))
        } else {
            Ok(self.sandboxes.clone())
        }
    }

    async fn policy_for_subject(
        &self,
        _cx: &Ctx,
        subject: &str,
    ) -> Result<Option<EffectivePolicy>, DirectoryError> {
        if self.fail {
            return Err(DirectoryError::Internal("fictional".to_owned()));
        }
        Ok((self.policy_for == Some(subject)).then(EffectivePolicy::deny_all))
    }

    async fn record_denials(
        &self,
        _cx: &Ctx,
        denials: &[EgressDenial],
    ) -> Result<(), DirectoryError> {
        self.denials.lock().unwrap().extend_from_slice(denials);
        if self.fail {
            Err(DirectoryError::Internal("fictional".to_owned()))
        } else {
            Ok(())
        }
    }
}

fn cx() -> Ctx {
    Ctx::system("test", Arc::new(SystemClock))
}

fn denial() -> EgressDenial {
    EgressDenial {
        id: "den-1".to_owned(),
        sandbox: "sb-fictional-1".to_owned(),
        subject: "TH-1".to_owned(),
        channel: Channel::Connect,
        host: "blocked.example".to_owned(),
        port: 443,
        reason: "not_allowed".to_owned(),
        at: "2026-10-25T10:00:00Z".parse().unwrap(),
    }
}

fn composite(providers: &[&Arc<Provider>]) -> CompositeEgressDirectory {
    CompositeEgressDirectory::new(
        providers
            .iter()
            .map(|p| Arc::clone(*p) as Arc<dyn EgressDirectory>)
            .collect(),
    )
}

#[tokio::test]
async fn no_provider_is_an_empty_directory_with_no_policy() {
    let none = CompositeEgressDirectory::new(Vec::new());
    assert!(none.sandboxes(&cx()).await.unwrap().is_empty());
    assert_eq!(none.policy_for_subject(&cx(), "TH-1").await.unwrap(), None);
    none.record_denials(&cx(), &[denial()]).await.unwrap();
}

#[tokio::test]
async fn sandboxes_are_the_union_in_registration_order() {
    let a = Provider::new(&["sb-a1", "sb-a2"], None, false);
    let b = Provider::new(&["sb-b1"], None, false);
    let ids: Vec<String> = composite(&[&a, &b])
        .sandboxes(&cx())
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.sandbox)
        .collect();
    assert_eq!(ids, ["sb-a1", "sb-a2", "sb-b1"]);
}

#[tokio::test]
async fn one_failing_provider_fails_the_directory_and_a_lookup_that_reaches_it() {
    let ok = Provider::new(&["sb-a1"], Some("TH-1"), false);
    let bad = Provider::new(&["sb-b1"], None, true);
    let c = composite(&[&ok, &bad]);
    assert!(c.sandboxes(&cx()).await.is_err());
    // The first provider owns TH-1, so the lookup stops there; any other subject reaches the
    // failing provider and fails rather than being answered "nobody owns it".
    assert!(c.policy_for_subject(&cx(), "TH-1").await.unwrap().is_some());
    assert!(c.policy_for_subject(&cx(), "TH-9").await.is_err());
}

#[tokio::test]
async fn the_first_provider_that_owns_the_subject_answers() {
    let a = Provider::new(&[], None, false);
    let b = Provider::new(&[], Some("TH-2"), false);
    let c = Provider::new(&[], Some("TH-2"), false);
    let both = composite(&[&a, &b, &c]);
    assert!(
        both.policy_for_subject(&cx(), "TH-2")
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        both.policy_for_subject(&cx(), "TH-3")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn denials_reach_every_provider_even_when_one_fails() {
    let a = Provider::new(&[], None, false);
    let bad = Provider::new(&[], None, true);
    let b = Provider::new(&[], None, false);
    let c = composite(&[&a, &bad, &b]);
    assert!(c.record_denials(&cx(), &[denial()]).await.is_err());
    for p in [&a, &bad, &b] {
        assert_eq!(p.denials.lock().unwrap().len(), 1);
    }
}
