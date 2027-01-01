//! The names of the calls to Wrapt, so that none is done twice.
//!
//! An answer can get lost after Wrapt did the work. Whoever asks again then sends the same key, and
//! Wrapt, or the plugin that it passes the call on to, answers as the first time and does nothing.
//! [`Core`](crate::Core) gives every call a key. In a job, for an event and in a request that has a
//! key itself, it comes from that piece of work and from what the call says, so the next attempt of
//! the same work has the same keys. Everywhere else each call has a key of its own.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_events::{Event, EventHandler, HandlerCtx, HandlerError};

tokio::task_local! {
    /// The work that the running code belongs to.
    static WORK: Arc<Keys>;
}

struct Keys {
    work: String,
    /// How often the work has made each call.
    made: Mutex<HashMap<[u8; 32], u32>>,
}

/// Names the calls that `work` makes to Wrapt after `key`, which is for a job that puts itself off
/// and does the same again, or for work that begins again without a job. With the same key the same
/// calls are done once, for a day at least. It counts for the code that runs in `work`, not for
/// tasks it spawns.
pub fn with_key<F: Future>(key: &str, work: F) -> impl Future<Output = F::Output> + use<F> {
    in_work(format!("author:{key}"), work)
}

/// Runs a piece of work that can begin again under the same name.
pub(crate) fn in_work<F: Future>(
    name: String,
    work: F,
) -> impl Future<Output = F::Output> + use<F> {
    let keys = Keys {
        work: name,
        made: Mutex::default(),
    };
    WORK.scope(Arc::new(keys), work)
}

/// The key of a call that is made now for the caller of `cx`.
pub(crate) fn next(cx: Option<&Ctx>, path: &str, body: &[u8]) -> String {
    let who = cx.map(|cx| cx.principal().user_id.to_string());
    let call = digest(&[who.unwrap_or_default().as_bytes(), path.as_bytes(), body]);
    let named = WORK.try_with(|keys| {
        let mut made = keys.made.lock().unwrap_or_else(PoisonError::into_inner);
        let times = made.entry(call).or_default();
        *times += 1;
        digest(&[keys.work.as_bytes(), &call, &times.to_be_bytes()])
    });
    named.map_or_else(|_| Uuid::new_v4().to_string(), |key| hex(&key))
}

fn digest(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// A consumer whose calls are named after the event.
pub(crate) struct Named {
    pub(crate) consumer: &'static str,
    pub(crate) inner: Arc<dyn EventHandler>,
}

impl EventHandler for Named {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        let name = format!("event:{}:{}", self.consumer, event.id);
        Box::pin(in_work(name, self.inner.handle(cx, event)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_same_work_gives_the_same_calls_the_same_keys() {
        let attempt = |order: &'static [&'static str]| {
            in_work("job:1".to_owned(), async move {
                let calls = order.iter().map(|body| next(None, "x/y", body.as_bytes()));
                calls.collect::<Vec<_>>()
            })
        };
        let first = attempt(&["a", "a", "b"]).await;
        assert!(first[0] != first[1] && first[1] != first[2]);
        assert!(first.iter().all(|key| key.len() == 64), "{first:?}");
        assert_eq!(attempt(&["a", "a", "b"]).await, first);
        // The next attempt leaves out what it finds done, and comes in another order.
        let again = attempt(&["b", "a"]).await;
        assert_eq!(again, [first[2].clone(), first[0].clone()]);

        let other = in_work("job:2".to_owned(), async { next(None, "x/y", b"a") });
        assert_ne!(other.await, first[0]);
        let own = || with_key("monthly", async { next(None, "x/y", b"a") });
        assert_eq!(own().await, own().await);
        // Outside of any work nothing is a repeat.
        assert_ne!(next(None, "x/y", b"a"), next(None, "x/y", b"a"));
    }
}
