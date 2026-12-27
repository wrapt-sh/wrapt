//! Deduplicated access timestamps, sent at most once per twenty seconds.
use crate::{
    core::{CoreClient, PreviewTouch},
    lock,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

type Pending = HashMap<(String, String, u16), PreviewTouch>;
#[derive(Clone, Default)]
pub(super) struct Touches(Arc<Mutex<Pending>>);
impl Touches {
    pub fn record(&self, touch: PreviewTouch) {
        lock(&self.0).insert(
            (
                touch.thread_key.clone(),
                touch.machine_id.clone(),
                touch.port,
            ),
            touch,
        );
    }
    pub async fn run(self, core: CoreClient, stop: CancellationToken) {
        let every = Duration::from_secs(20);
        let mut tick = tokio::time::interval_at(Instant::now() + every, every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! { ()=stop.cancelled()=>return, _=tick.tick()=>{} }
            let batch: Vec<_> = std::mem::take(&mut *lock(&self.0)).into_values().collect();
            if batch.is_empty() {
                continue;
            }
            // A delayed tick must not let the next anchored tick send sooner than 20 s.
            tick.reset_at(Instant::now() + every);
            let result = tokio::select! { ()=stop.cancelled()=>return, result=core.touch_previews(&batch)=>result };
            if result.is_err() {
                for touch in batch {
                    self.record(touch);
                }
                tracing::warn!("preview touch batch unavailable");
            }
        }
    }
}
