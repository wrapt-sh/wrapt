//! The mode of the program, and what is under way.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use wrapt_plugin_link::Mode;
use wrapt_plugin_link::wire::Health;

/// Decides what may start now and counts what runs. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Gate {
    mode: Arc<watch::Sender<Mode>>,
    busy: Arc<watch::Sender<u32>>,
}

/// One piece of work under way; dropping it says that it is finished.
#[derive(Debug)]
pub(crate) struct Busy(Arc<watch::Sender<u32>>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n = n.saturating_sub(1));
    }
}

/// What wants to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    /// A person or an agent reads.
    Read,
    /// A person or an agent writes; jobs and events.
    Write,
    /// Privacy, retention and purge: also while the plugin is off or removed.
    Care,
}

impl Gate {
    pub(crate) fn new(mode: Mode) -> Self {
        Self {
            mode: Arc::new(watch::Sender::new(mode)),
            busy: Arc::new(watch::Sender::new(0)),
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        *self.mode.borrow()
    }

    pub(crate) fn changes(&self) -> watch::Receiver<Mode> {
        self.mode.subscribe()
    }

    /// Starts `work`, or says why not now.
    pub(crate) fn enter(&self, work: Work) -> Result<Busy, Mode> {
        // Counted before the mode is read: `pause` sets the mode first and then waits for the
        // count, so nothing slips in between.
        self.busy.send_modify(|n| *n += 1);
        let busy = Busy(self.busy.clone());
        let mode = self.mode();
        let allowed = match mode {
            Mode::Normal => true,
            Mode::Maintenance => work == Work::Care,
            Mode::Paused => work == Work::Read,
        };
        if allowed { Ok(busy) } else { Err(mode) }
    }

    /// Changes the mode. For [`Mode::Paused`] it waits up to `patience` until everything that
    /// writes has ended.
    pub(crate) async fn set(&self, mode: Mode, patience: Duration) -> Health {
        self.mode.send_replace(mode);
        if mode == Mode::Paused {
            let mut busy = self.busy.subscribe();
            let _ = tokio::time::timeout(patience, busy.wait_for(|n| *n == 0)).await;
        }
        self.health()
    }

    /// Returns when one piece of work at most is under way.
    pub(crate) async fn only_one(&self) {
        let _ = self.busy.subscribe().wait_for(|n| *n <= 1).await;
    }

    pub(crate) fn health(&self) -> Health {
        Health {
            mode: self.mode(),
            busy: *self.busy.borrow(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_pause_waits_for_what_runs_and_lets_nothing_new_in() {
        let gate = Gate::new(Mode::Normal);
        let running = gate.enter(Work::Write).unwrap();
        let waiting = tokio::spawn({
            let gate = gate.clone();
            async move { gate.set(Mode::Paused, Duration::from_secs(5)).await }
        });
        while gate.mode() != Mode::Paused {
            tokio::task::yield_now().await;
        }
        assert_eq!(gate.enter(Work::Write).unwrap_err(), Mode::Paused);
        assert!(!waiting.is_finished());
        drop(running);
        let health = waiting.await.unwrap();
        assert_eq!((health.mode, health.busy), (Mode::Paused, 0));
        // Reading goes on during an update.
        assert!(gate.enter(Work::Read).is_ok());
    }

    #[tokio::test]
    async fn a_plugin_that_is_off_only_takes_care_of_its_data() {
        let gate = Gate::new(Mode::Maintenance);
        assert!(gate.enter(Work::Care).is_ok());
        assert!(gate.enter(Work::Read).is_err());
        assert!(gate.enter(Work::Write).is_err());
        assert_eq!(gate.health().busy, 0);
    }

    #[tokio::test]
    async fn a_pause_gives_up_after_its_patience() {
        let gate = Gate::new(Mode::Normal);
        let _running = gate.enter(Work::Write).unwrap();
        let health = gate.set(Mode::Paused, Duration::from_millis(10)).await;
        assert_eq!(health.busy, 1);
    }
}
