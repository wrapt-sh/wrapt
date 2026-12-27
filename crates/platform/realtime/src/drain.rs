//! The drain (KR8 plan D17): what a server does on SIGTERM before it stops.

use std::collections::HashSet;
use std::time::Duration;

use rand::Rng;
use tokio::time::{Instant, sleep};

use crate::Realtime;
use crate::outbound::QueuedFrame;
use crate::protocol::{CloseCode, ServerFrame};

/// How often the drain looks at the connections.
const TICK: Duration = Duration::from_millis(10);

/// How long the drain waits for the sockets it closed after the grace to disappear.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

impl Realtime {
    /// Drains the realtime socket (SIGTERM; D17):
    ///
    /// 1. new upgrades are refused with `503`;
    /// 2. every connection, including one that registers during the drain, gets `reconnect
    ///    {after_ms}` with a random delay in `[0, reconnect_spread)`, so that clients do not
    ///    return all at once;
    /// 3. it waits until every socket is gone or `grace` has passed, then closes the remaining
    ///    ones with `1012`;
    /// 4. it stops the tailer and the broadcaster fan-in started by [`spawn`](Self::spawn), whose
    ///    handle then completes.
    pub async fn drain(&self, grace: Duration) {
        self.set_draining();
        let hub = self.hub();
        let spread = u32::try_from(self.config().timings.reconnect_spread.as_millis())
            .unwrap_or(u32::MAX)
            .max(1);
        let deadline = Instant::now() + grace;
        let mut told = HashSet::new();
        loop {
            for id in hub.connection_ids() {
                if told.insert(id) {
                    let after_ms = rand::thread_rng().gen_range(0..spread);
                    hub.push_to(id, QueuedFrame::plain(ServerFrame::Reconnect { after_ms }));
                }
            }
            if self.active_connections() == 0 {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                self.close_all(CloseCode::Restart).await;
                break;
            }
            sleep(TICK.min(deadline - now)).await;
        }
        self.stop_tasks();
    }

    /// Closes every connection with `code` and waits a short while for them to end.
    async fn close_all(&self, code: CloseCode) {
        let deadline = Instant::now() + CLOSE_WAIT;
        loop {
            for id in self.hub().connection_ids() {
                self.hub().close_connection(id, code);
            }
            if self.active_connections() == 0 || Instant::now() >= deadline {
                return;
            }
            sleep(TICK).await;
        }
    }
}
