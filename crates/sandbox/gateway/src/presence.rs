use crate::lock;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Mutex,
};
use tokio::sync::watch;
use wrapt_console_api::{
    Mode,
    frames::{GatewayFrame, SetupState, Viewer},
};
use wrapt_tunnel_api::proto;

#[derive(Default)]
struct Thread {
    viewers: BTreeMap<String, Viewer>,
    sized_by: Option<(String, String)>,
}
pub(crate) struct Presence {
    threads: Mutex<HashMap<String, Thread>>,
    changes: watch::Sender<u64>,
}
impl Default for Presence {
    fn default() -> Self {
        Self {
            threads: Mutex::new(HashMap::new()),
            changes: watch::channel(0).0,
        }
    }
}
impl Presence {
    fn changed(&self) {
        self.changes.send_modify(|r| *r = r.wrapping_add(1));
    }
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    pub fn join(&self, thread: &str, id: &str, user: &str, mode: Mode) {
        lock(&self.threads)
            .entry(thread.into())
            .or_default()
            .viewers
            .insert(
                id.into(),
                Viewer {
                    user: user.into(),
                    mode,
                },
            );
        self.changed();
    }
    pub fn leave(&self, thread: &str, id: &str) {
        let mut threads = lock(&self.threads);
        if let Some(t) = threads.get_mut(thread) {
            t.viewers.remove(id);
            if t.sized_by.as_ref().is_some_and(|(s, _)| s == id) {
                t.sized_by = None;
            }
            if t.viewers.is_empty() {
                threads.remove(thread);
            }
        }
        drop(threads);
        self.changed();
    }
    pub fn downgrade(&self, thread: &str, id: &str) {
        let mut threads = lock(&self.threads);
        if let Some(t) = threads.get_mut(thread) {
            if let Some(v) = t.viewers.get_mut(id) {
                v.mode = Mode::ReadOnly;
            }
            if t.sized_by.as_ref().is_some_and(|(s, _)| s == id) {
                t.sized_by = None;
            }
        }
        drop(threads);
        self.changed();
    }
    pub fn sized(&self, thread: &str, id: &str) {
        let mut threads = lock(&self.threads);
        let mut changed = false;
        if let Some(t) = threads.get_mut(thread)
            && let Some(v) = t.viewers.get(id)
            && v.mode == Mode::Interactive
            && t.sized_by.as_ref().is_none_or(|(s, _)| s != id)
        {
            t.sized_by = Some((id.into(), v.user.clone()));
            changed = true;
        }
        drop(threads);
        if changed {
            self.changed();
        }
    }
    pub fn status(&self, thread: &str, status: &proto::Status) -> GatewayFrame {
        let threads = lock(&self.threads);
        let t = threads.get(thread);
        GatewayFrame::Status {
            driver: status.driver.clone(),
            windows: status.windows.clone(),
            viewers: t.map_or_else(Vec::new, |t| t.viewers.values().cloned().collect()),
            sized_by: t.and_then(|t| t.sized_by.as_ref().map(|(_, hdl)| hdl.clone())),
            tabs: status.tabs,
            setup: SetupState::parse(&status.setup),
        }
    }
}
