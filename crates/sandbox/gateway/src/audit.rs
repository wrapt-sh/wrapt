use crate::core::CoreClient;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wrapt_console_api::dto::SessionEvent;

/// Bounded, ordered audit forwarding. No audit HTTP request runs in a user's session loop.
#[derive(Clone)]
pub(crate) struct AuditLog {
    tx: mpsc::Sender<SessionEvent>,
    stop: CancellationToken,
}
impl AuditLog {
    pub fn start(core: CoreClient) -> (Self, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<SessionEvent>(1024);
        let stop = CancellationToken::new();
        let stopping = stop.clone();
        let task = tokio::spawn(async move {
            loop {
                let event = tokio::select! {biased;
                    ()=stopping.cancelled()=>{rx.close();rx.recv().await},
                    event=rx.recv()=>event,
                };
                let Some(event) = event else {
                    return;
                };
                if let Err(error) = core.session(&event).await {
                    tracing::warn!(%error,"session audit failed");
                }
            }
        });
        (Self { tx, stop }, task)
    }
    pub fn record(&self, event: SessionEvent) {
        if self.tx.try_send(event).is_err() {
            tracing::warn!("session audit queue unavailable");
        }
    }
    pub fn shutdown(&self) {
        self.stop.cancel();
    }
}
