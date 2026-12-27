//! OS4c T4: the worker opens through the transport the runner declares, and a dial-out guest
//! that arrives late still completes bring-up.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::provider;

use secrecy::SecretString;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use wrapt_sandbox::{
    GuestLink, GuestSession,
    control::{
        ControlClock,
        core_client::CoreClient,
        dial_out::{DialOut, RelayEndpoint},
        worker::{Worker, WorkerOptions},
    },
    provider::*,
};
use wrapt_threads_api::SandboxState as S;

/// A link that counts opens and either fails or delegates.
struct Scripted {
    opens: AtomicUsize,
    /// The first `fail_first` opens fail with a retryable timeout.
    fail_first: usize,
    /// Fail every open with `Unsupported`.
    unsupported: bool,
    inner: Option<Arc<dyn GuestLink>>,
}
impl Scripted {
    fn never() -> Arc<Self> {
        Arc::new(Self {
            opens: AtomicUsize::new(0),
            fail_first: 0,
            unsupported: false,
            inner: None,
        })
    }
    /// A dial-out guest that never attaches: every open times out (retryable).
    fn never_attaches() -> Arc<Self> {
        Arc::new(Self {
            opens: AtomicUsize::new(0),
            fail_first: usize::MAX,
            unsupported: false,
            inner: Some(Self::never()),
        })
    }
    fn to(inner: Arc<dyn GuestLink>, fail_first: usize) -> Arc<Self> {
        Arc::new(Self {
            opens: AtomicUsize::new(0),
            fail_first,
            unsupported: false,
            inner: Some(inner),
        })
    }
    fn opens(&self) -> usize {
        self.opens.load(Ordering::SeqCst)
    }
}
#[async_trait::async_trait]
impl GuestLink for Scripted {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        let n = self.opens.fetch_add(1, Ordering::SeqCst);
        if self.unsupported {
            return Err(SandboxError::Unsupported("scripted"));
        }
        match &self.inner {
            Some(inner) if n >= self.fail_first => inner.open(machine).await,
            Some(_) => Err(SandboxError::Timeout("no dial-out guest attached".into())),
            None => Err(SandboxError::Backend("this link must not be used".into())),
        }
    }
}

fn caps(transport: GuestTransport) -> Capabilities {
    Capabilities {
        guest_transport: transport,
        ..Capabilities::default()
    }
}

fn endpoint() -> RelayEndpoint {
    RelayEndpoint {
        addr: "relay.example:8444".into(),
        server_name: "relay.example".into(),
    }
}

fn worker(
    f: &fake_core::FakeCore,
    p: &Arc<provider::Provider>,
    exec: Arc<dyn GuestLink>,
    dial_out: Option<Arc<dyn GuestLink>>,
) -> Worker {
    let ca = Arc::new(
        wrapt_tunnel_api::TunnelCa::generate("2026-10-26T12:00:00Z".parse().unwrap()).unwrap(),
    );
    let mut w = Worker::new(
        p.clone(),
        exec,
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        WorkerOptions {
            tunnel_ca: Some(ca),
            repo_url_template: "https://git.example/{repo}.git".into(),
            ..WorkerOptions::default()
        },
    )
    .with_clock(ControlClock::new("2026-10-26T12:00:00Z".parse().unwrap()));
    if let Some(link) = dial_out {
        w = w.with_dial_out(DialOut {
            link,
            endpoint: endpoint(),
        });
    }
    w
}

fn provider(transport: GuestTransport) -> Arc<provider::Provider> {
    Arc::new(provider::Provider {
        caps: Some(caps(transport)),
        ..provider::Provider::scripted()
    })
}

fn relay_json(p: &provider::Provider) -> Vec<(String, RuntimeOwner, u32)> {
    p.files
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, ..)| path.ends_with("relay.json"))
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_dial_out_machine_opens_only_through_the_dial_out_link_and_gets_relay_json() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::DialOut);
    let exec = Scripted::never();
    let dial = Scripted::to(p.clone(), 0);
    let mut w = worker(&f, &p, exec.clone(), Some(dial.clone()));
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.states().last().unwrap().state, S::Ready);
    assert_eq!(exec.opens(), 0, "the exec link must not be used");
    assert!(dial.opens() >= 1);
    assert_eq!(
        relay_json(&p),
        vec![(
            "/run/wrapt/tunnel/relay.json".into(),
            RuntimeOwner::Root,
            // Root-only like key.pem (the runtime-file mode check allows 0644 only for the two
            // certificates); threadd runs as root and reads both.
            0o600
        )]
    );
    let machine: Machine = p.inventory().await.unwrap().machines[0].clone().into();
    let bytes = p
        .inner
        .read_runtime_file(&machine, &"/run/wrapt/tunnel/relay.json".parse().unwrap())
        .unwrap()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"relay_addr":"relay.example:8444","relay_server_name":"relay.example"})
    );
}

#[tokio::test]
async fn an_exec_machine_opens_only_through_the_exec_link_and_writes_no_relay_json() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::Exec);
    let dial = Scripted::never();
    let mut w = worker(&f, &p, p.clone(), Some(dial.clone()));
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.states().last().unwrap().state, S::Ready);
    assert_eq!(dial.opens(), 0, "the dial-out link must not be used");
    assert!(relay_json(&p).is_empty());
}

#[tokio::test]
async fn a_dial_out_runner_without_a_listener_fails_unsupported_without_exec() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::DialOut);
    let exec = Scripted::never();
    let mut w = worker(&f, &p, exec.clone(), None);
    w.converge(f.command()).await.unwrap();
    let last = f.states().last().unwrap().clone();
    assert_eq!(last.state, S::Failed);
    let error = last.error.expect("a typed error is reported");
    assert!(
        !error.retryable,
        "an unconfigured listener is not retryable"
    );
    assert_eq!(exec.opens(), 0);
}

#[tokio::test]
async fn an_unsupported_open_is_returned_at_once_and_never_swallowed() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::DialOut);
    let dial = Arc::new(Scripted {
        opens: AtomicUsize::new(0),
        fail_first: 0,
        unsupported: true,
        inner: None,
    });
    let mut w = worker(&f, &p, Scripted::never(), Some(dial.clone()));
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.states().last().unwrap().state, S::Failed);
    assert_eq!(dial.opens(), 1, "no retry after Unsupported");
}

#[tokio::test]
async fn a_guest_that_arrives_after_the_first_open_timed_out_still_completes_bring_up() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::DialOut);
    let dial = Scripted::to(p.clone(), 1);
    let mut w = worker(&f, &p, Scripted::never(), Some(dial.clone()));
    w.converge(f.command()).await.unwrap();
    assert_eq!(f.states().last().unwrap().state, S::Ready);
    assert!(dial.opens() >= 2, "the open was retried after the timeout");
}

#[tokio::test]
async fn a_stop_ends_the_wait_for_a_dial_out_guest_that_never_attaches_without_a_report() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = provider(GuestTransport::DialOut);
    let dial = Scripted::never_attaches();
    let ca = Arc::new(
        wrapt_tunnel_api::TunnelCa::generate("2026-10-26T12:00:00Z".parse().unwrap()).unwrap(),
    );
    let controller = wrapt_sandbox::control::Controller::new(
        p.clone(),
        Scripted::never(),
        CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap(),
        WorkerOptions {
            tunnel_ca: Some(ca),
            repo_url_template: "https://git.example/{repo}.git".into(),
            ..WorkerOptions::default()
        },
        1,
    )
    .unwrap()
    .with_clock(ControlClock::new("2026-10-26T12:00:00Z".parse().unwrap()))
    .with_dial_out(DialOut {
        link: dial.clone(),
        endpoint: endpoint(),
    });
    let (stop, rx) = tokio::sync::watch::channel(false);
    let run = tokio::spawn(controller.run(rx));
    // A deadlock guard, not a performance assertion.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while dial.opens() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the worker waited for the guest");
    stop.send_replace(true);
    tokio::time::timeout(std::time::Duration::from_secs(10), run)
        .await
        .expect("the stop ended the wait")
        .unwrap();
    let reports = f.states();
    let last = reports.last().expect("a report");
    assert_eq!(last.state, S::Booting, "{reports:?}");
    assert!(last.machine.is_some());
    assert!(
        reports
            .iter()
            .all(|r| r.state != S::Ready && r.error.is_none()),
        "{reports:?}"
    );
}
