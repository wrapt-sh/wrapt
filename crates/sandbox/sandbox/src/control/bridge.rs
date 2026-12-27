//! The ready sandbox's relay lifecycle and core API bridge.
mod archive;
mod events;
mod operations;
mod runtime;
mod wire;

pub use runtime::CoreRelayBridge;
pub(crate) use wire::{FromGuest, ToGuest};

use super::core_client::{CoreClient, CoreError};
use crate::GuestSession;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use tokio::sync::{mpsc, watch};
use wrapt_threads_api::internal::ReportError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stopped {
    pub dirty: bool,
    pub write_back_confirmed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShutdownRequest {
    pub generation: u64,
    pub deadline_ms: u64,
}

/// Worker -> bridge shutdown requests and bridge -> worker stopped notifications.
/// G8c must service this handle while forwarding traffic, including during shutdown.
pub struct BridgeControl {
    shutdown: watch::Receiver<Option<ShutdownRequest>>,
    stopped: watch::Sender<Option<Stopped>>,
    bindings: watch::Receiver<Option<Value>>,
    initial_binding: Option<Value>,
    fatal: mpsc::UnboundedSender<FatalReport>,
}
impl BridgeControl {
    /// Returns an already queued request immediately; None means the worker disappeared.
    pub async fn shutdown_requested(&mut self) -> Option<ShutdownRequest> {
        loop {
            if let Some(request) = *self.shutdown.borrow_and_update() {
                return Some(request);
            }
            if self.shutdown.changed().await.is_err() {
                return None;
            }
        }
    }
    pub fn report_stopped(&self, stopped: Stopped) {
        self.stopped.send_replace(Some(stopped));
    }
    /// Fatal results retain the generation of the operation that failed.
    pub fn report_fatal(&self, generation: u64, error: ReportError) {
        let _ = self.fatal.send(FatalReport { generation, error });
    }
}

#[derive(Clone)]
pub(crate) struct FatalReport {
    pub generation: u64,
    pub error: ReportError,
}

pub struct BridgeContext {
    pub sandbox: String,
    pub generation: u64,
    pub core: CoreClient,
    pub repo_url_template: String,
    pub control: BridgeControl,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeExit {
    Closed,
    Stopped(Stopped),
}
#[async_trait::async_trait]
pub trait RelayBridge: Send + Sync {
    async fn run(&self, ctx: BridgeContext, session: GuestSession) -> BridgeExit;
}

#[derive(Default)]
pub struct KeepAliveBridge;
#[async_trait::async_trait]
impl RelayBridge for KeepAliveBridge {
    async fn run(&self, mut ctx: BridgeContext, mut session: GuestSession) -> BridgeExit {
        let mut shutdown_sent = false;
        let mut bindings = ctx.control.bindings.clone();
        loop {
            tokio::select! {
                changed=bindings.changed()=>{
                    if changed.is_err(){return BridgeExit::Closed;}
                    let binding=bindings.borrow_and_update().clone();
                    if let Some(binding)=binding {
                        let Ok(generation)=binding_generation(&binding) else {continue;};
                        if generation<ctx.generation {continue;}
                        let repo_urls=repo_urls(&binding,&ctx.repo_url_template);
                        if send(&session,&ToGuest::Binding {binding:&binding,repo_urls}).await.is_err(){return BridgeExit::Closed;}
                        ctx.generation=generation;
                    }
                }
                request=ctx.control.shutdown_requested(),if !shutdown_sent=>{
                    let Some(request)=request else{return BridgeExit::Closed;};
                    ctx.generation=ctx.generation.max(request.generation);
                    if send(&session,&ToGuest::Shutdown {deadline_ms:request.deadline_ms}).await.is_err(){return BridgeExit::Closed;}
                    shutdown_sent=true;
                }
                line=session.rx.recv()=>{
                    let Some(line)=line else{return BridgeExit::Closed;};
                    match serde_json::from_str::<FromGuest>(&line) {
                        Ok(FromGuest::Hello {..})=>if send(&session,&ToGuest::HelloAck {generation:ctx.generation}).await.is_err(){return BridgeExit::Closed;},
                        Ok(FromGuest::Stopped {dirty,write_back_confirmed})=>{
                            let stopped=Stopped {dirty,write_back_confirmed};ctx.control.report_stopped(stopped);return BridgeExit::Stopped(stopped);
                        }
                        _=>{}, // G8c owns all other envelopes; never log their contents.
                    }
                }
            }
        }
    }
}

pub(crate) fn binding_generation(binding: &Value) -> Result<u64, CoreError> {
    binding
        .get("generation")
        .and_then(Value::as_u64)
        .ok_or(CoreError::Decode)
}

/// Read only the fields this control plane needs; send the original document.
pub(crate) fn repo_urls(binding: &Value, template: &str) -> BTreeMap<String, String> {
    binding
        .get("repos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| r.get("repo").and_then(Value::as_str))
        .map(|repo| (repo.into(), template.replace("{repo}", repo)))
        .collect()
}

pub(crate) async fn send(session: &GuestSession, message: &impl Serialize) -> Result<(), ()> {
    let line = serde_json::to_string(message).map_err(|_| ())?;
    session.tx.send(line).await.map_err(|_| ())
}

pub(crate) struct RelayHandle {
    pub shutdown: watch::Sender<Option<ShutdownRequest>>,
    pub stopped: watch::Receiver<Option<Stopped>>,
    pub bindings: watch::Sender<Option<Value>>,
    pub fatal: mpsc::UnboundedReceiver<FatalReport>,
    pub task: tokio::task::JoinHandle<BridgeExit>,
}
impl RelayHandle {
    pub fn spawn(
        bridge: std::sync::Arc<dyn RelayBridge>,
        sandbox: String,
        generation: u64,
        core: CoreClient,
        session: GuestSession,
        repo_url_template: String,
        binding: Option<Value>,
    ) -> Self {
        let (shutdown, requests) = watch::channel(None);
        let (stopped, notifications) = watch::channel(None);
        let (bindings, mut updates) = watch::channel(binding.clone());
        updates.borrow_and_update();
        let (fatal, errors) = mpsc::unbounded_channel();
        let ctx = BridgeContext {
            sandbox,
            generation,
            core,
            repo_url_template,
            control: BridgeControl {
                shutdown: requests,
                stopped,
                bindings: updates,
                initial_binding: binding,
                fatal,
            },
        };
        let task = tokio::spawn(async move { bridge.run(ctx, session).await });
        Self {
            shutdown,
            stopped: notifications,
            bindings,
            fatal: errors,
            task,
        }
    }
}
impl Drop for RelayHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}
