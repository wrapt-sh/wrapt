#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::fake_core;
use crate::fixtures;
use crate::provider;
use secrecy::SecretString;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use wrapt_sandbox::{
    GuestSession,
    control::{
        bridge::{BridgeContext, BridgeExit, KeepAliveBridge, RelayBridge},
        core_client::CoreClient,
        worker::{Worker, WorkerOptions},
    },
    provider::SandboxProvider,
};
struct Spy(Arc<Mutex<Vec<(String, u64)>>>);
#[async_trait::async_trait]
impl RelayBridge for Spy {
    async fn run(&self, ctx: BridgeContext, session: GuestSession) -> BridgeExit {
        self.0
            .lock()
            .unwrap()
            .push((ctx.sandbox.clone(), ctx.generation));
        assert!(!format!("{:?}", ctx.core).contains("fictional-token"));
        KeepAliveBridge.run(ctx, session).await
    }
}
#[tokio::test]
async fn bridge_is_replaceable_and_reconnect_refetches_binding() {
    let f = fake_core::FakeCore::start(fixtures::command()).await;
    let p = Arc::new(provider::Provider::scripted());
    *p.disconnect.lock().unwrap() = true;
    let calls = Arc::new(Mutex::new(vec![]));
    let core = CoreClient::new(&f.url, SecretString::from("fictional-token")).unwrap();
    let mut w = Worker::new(p.clone(), p.clone(), core, WorkerOptions::default())
        .with_bridge(Arc::new(Spy(calls.clone())));
    w.converge(f.command()).await.unwrap();
    // Allow the scripted peer to close the first session after its binding.
    for _ in 0..256 {
        tokio::task::yield_now().await;
    }
    *p.disconnect.lock().unwrap() = false;
    tokio::time::pause();
    let reconnect = w.maintain_relay();
    tokio::pin!(reconnect);
    loop {
        let mut done = None;
        for _ in 0..256 {
            tokio::select! {biased;result=&mut reconnect=>{done=Some(result);break;},()=tokio::task::yield_now()=>{}}
        }
        if let Some(result) = done {
            result.unwrap();
            break;
        }
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    for _ in 0..128 {
        tokio::task::yield_now().await;
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(
        f.records()
            .iter()
            .filter(|r| r.path.ends_with("/binding"))
            .count(),
        2
    );
    assert_eq!(p.inventory().await.unwrap().machines.len(), 1);
    assert_eq!(
        p.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m["t"] == "binding")
            .count(),
        2
    );
}
