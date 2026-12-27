#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncBufReadExt, BufReader};
use wrapt_sandbox::{GuestLink, GuestSession, provider::*, testing::FakeProvider};
#[derive(Clone, Default)]
pub struct Provider {
    pub inner: FakeProvider,
    pub calls: Arc<Mutex<Vec<String>>>,
    pub messages: Arc<Mutex<Vec<Value>>>,
    pub files: Arc<Mutex<Vec<(String, RuntimeOwner, u32)>>>,
    pub claim_errors: Arc<Mutex<VecDeque<SandboxError>>>,
    pub detach_errors: Arc<Mutex<VecDeque<SandboxError>>>,
    pub dirty: Arc<Mutex<Option<bool>>>,
    pub hello: Arc<Mutex<bool>>,
    pub open_gate: Option<Arc<tokio::sync::Semaphore>>,
    pub disconnect: Arc<Mutex<bool>>,
    /// Replaces the fake's declared capabilities (OS4a planner tests).
    pub caps: Option<Capabilities>,
    /// `detach` records, then waits for a permit here (OS4b lease tests).
    pub detach_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// `claim` waits for a permit here before it does anything (never returns while closed).
    pub claim_gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Every machine died by itself: the inventory says so, and no guest answers.
    pub dead: Arc<Mutex<bool>>,
}
impl Provider {
    pub fn scripted() -> Self {
        Self {
            dirty: Arc::new(Mutex::new(Some(true))),
            hello: Arc::new(Mutex::new(true)),
            ..Self::default()
        }
    }
    fn record(&self, name: impl Into<String>) {
        self.calls.lock().unwrap().push(name.into());
    }
    pub fn recorded(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}
#[async_trait::async_trait]
impl GuestLink for Provider {
    async fn open(&self, m: &Machine) -> Result<GuestSession, SandboxError> {
        self.record("open");
        if *self.dead.lock().unwrap() {
            return Err(SandboxError::Backend("nothing listens".into()));
        }
        if let Some(gate) = self.open_gate.as_ref() {
            gate.acquire().await.unwrap().forget();
        }
        let mut peer = self.inner.guest(&m.id)?;
        let session = self.inner.open(m).await?;
        let messages = self.messages.clone();
        let calls = self.calls.clone();
        let dirty = *self.dirty.lock().unwrap();
        let hello = *self.hello.lock().unwrap();
        let disconnect = self.disconnect.clone();
        tokio::spawn(async move {
            if hello {
                peer.stdout.send(Ok(b"{\"t\":\"hello\",\"boot_id\":\"fictional-boot\",\"version\":\"1\",\"driver\":\"none\"}\n".to_vec())).await.unwrap();
            }
            let mut reader = BufReader::new(&mut peer.stdin);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap() > 0 {
                let v: Value = serde_json::from_str(&line).unwrap();
                let shutdown = v["t"] == "shutdown";
                let binding = v["t"] == "binding";
                calls
                    .lock()
                    .unwrap()
                    .push(format!("relay:{}", v["t"].as_str().unwrap()));
                messages.lock().unwrap().push(v);
                line.clear();
                if binding && *disconnect.lock().unwrap() {
                    break;
                }
                if shutdown && let Some(dirty) = dirty {
                    let v = serde_json::json!({"t":"stopped","dirty":dirty,"write_back_confirmed":true});
                    let _ = peer.stdout.send(Ok(format!("{v}\n").into_bytes())).await;
                }
            }
        });
        Ok(session)
    }
}
#[async_trait::async_trait]
impl SandboxProvider for Provider {
    fn capabilities(&self) -> Capabilities {
        self.caps
            .clone()
            .unwrap_or_else(|| self.inner.capabilities())
    }
    async fn claim(&self, r: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.record(format!("claim:{}", r.token));
        if let Some(gate) = self.claim_gate.as_ref() {
            gate.acquire().await.unwrap().forget();
        }
        if let Some(e) = self.claim_errors.lock().unwrap().pop_front() {
            return Err(e);
        }
        self.inner.claim(r).await
    }
    async fn create_workspace(&self, r: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.record(format!("workspace:{}", r.token));
        self.inner.create_workspace(r).await
    }
    async fn attach(&self, m: &Machine, w: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.record("attach");
        self.inner.attach(m, w).await
    }
    async fn detach(&self, m: &Machine, w: &WorkspaceId) -> Result<(), SandboxError> {
        self.record("detach");
        if let Some(gate) = self.detach_gate.as_ref() {
            gate.acquire().await.unwrap().forget();
        }
        if let Some(e) = self.detach_errors.lock().unwrap().pop_front() {
            return Err(e);
        }
        self.inner.detach(m, w).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.record("terminate");
        self.inner.terminate(m).await
    }
    async fn snapshot(&self, w: &WorkspaceId, t: &ClientToken) -> Result<SnapshotId, SandboxError> {
        self.record(format!("snapshot:{t}"));
        self.inner.snapshot(w, t).await
    }
    async fn delete_workspace(&self, w: &WorkspaceId) -> Result<(), SandboxError> {
        self.record("delete_workspace");
        self.inner.delete_workspace(w).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.record("delete_snapshot");
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.record("inventory");
        let mut inventory = self.inner.inventory().await?;
        for machine in &mut inventory.machines {
            machine.running &= !*self.dead.lock().unwrap();
        }
        Ok(inventory)
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.files
            .lock()
            .unwrap()
            .push((f.path().to_string(), f.owner(), f.mode()));
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        p: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.inner.remove_runtime_files(m, p).await
    }
}
