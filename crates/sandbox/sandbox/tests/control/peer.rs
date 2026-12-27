#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use wrapt_sandbox::{
    GuestLink, GuestSession,
    provider::{Machine, SandboxError},
};

#[derive(Default)]
pub struct Peer {
    sessions: Mutex<Vec<Option<mpsc::Sender<String>>>>,
    pub messages: Arc<Mutex<Vec<(usize, Value)>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Announced in the guest's `hello`; empty like an older guest.
    pub capabilities: Mutex<Vec<String>>,
}
impl Peer {
    pub async fn send(&self, message: Value) {
        let tx = self
            .sessions
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        tx.send(message.to_string()).await.unwrap();
    }
    pub fn close(&self) {
        self.sessions.lock().unwrap().last_mut().unwrap().take();
    }
    pub fn opens(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }
    pub fn received(&self, kind: &str) -> Vec<Value> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, m)| m["t"] == kind)
            .map(|(_, m)| m.clone())
            .collect()
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        for task in self.tasks.get_mut().unwrap().drain(..) {
            task.abort();
        }
    }
}
#[async_trait::async_trait]
impl GuestLink for Peer {
    async fn open(&self, _: &Machine) -> Result<GuestSession, SandboxError> {
        let (input, rx) = mpsc::channel(256);
        let (tx, mut output) = mpsc::channel::<String>(256);
        let capabilities = self.capabilities.lock().unwrap().clone();
        let mut hello =
            json!({"t":"hello","boot_id":"fictional-boot","version":"1","driver":"none"});
        if !capabilities.is_empty() {
            hello["capabilities"] = json!(capabilities);
        }
        input.send(hello.to_string()).await.unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        let id = sessions.len();
        sessions.push(Some(input));
        let messages = self.messages.clone();
        let task = tokio::spawn(async move {
            while let Some(line) = output.recv().await {
                messages
                    .lock()
                    .unwrap()
                    .push((id, serde_json::from_str(&line).unwrap()));
            }
        });
        self.tasks.lock().unwrap().push(task);
        Ok(GuestSession { tx, rx })
    }
}
