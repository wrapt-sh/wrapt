//! At-least-once non-delta events and ephemeral attached-relay deltas.

use crate::{Error, redact::Redactor, socket::MAX_LINE_BYTES};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, watch};

/// Maximum non-delta events retained until core delivery acknowledgement.
pub const EVENT_CAPACITY: usize = 10_000;

/// See [`Outbox::delivery`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// At least one event still waits for the core's confirmation.
    Waiting,
    /// The core has confirmed all of them.
    Done,
    /// At least one was dropped before the core had it.
    Lost,
}

struct Inner {
    events: VecDeque<(u64, Value)>,
    position: u64,
    dropped: Option<(String, u64)>,
    /// Console events dropped for want of room: they can be read again (OS5c-2 D4).
    lost: HashSet<String>,
    delta: Option<(u64, mpsc::Sender<Value>)>,
    /// Held-back tails of open delta streams, by `(kind, message or call id)`.
    streams: HashMap<(String, String), Stream>,
}

/// A delta stream's withheld tail (a possible secret prefix) and the delta it came from.
struct Stream {
    carry: String,
    template: Value,
}

/// The text field of a delta and the id field that names its stream.
fn delta_fields(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "message.agent.delta" => Some(("msg_id", "text")),
        "tool.output.delta" => Some(("call_id", "chunk")),
        _ => None,
    }
}

/// The delta stream a final event closes.
fn closes(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "message.agent" => Some(("message.agent.delta", "msg_id")),
        "tool.completed" => Some(("tool.output.delta", "call_id")),
        _ => None,
    }
}

/// Shared event outbox. Clones refer to one queue; values are never decoded or logged.
#[derive(Clone)]
pub struct Outbox {
    inner: Arc<Mutex<Inner>>,
    changed: watch::Sender<u64>,
    redactor: Redactor,
}

impl Default for Outbox {
    fn default() -> Self {
        Self::with_redactor(Redactor::default())
    }
}

impl Outbox {
    /// An outbox that replaces the redactor's credential values in every event it accepts.
    #[must_use]
    pub fn with_redactor(redactor: Redactor) -> Self {
        let (changed, _) = watch::channel(0);
        Self {
            inner: Arc::new(Mutex::new(Inner {
                events: VecDeque::new(),
                position: 0,
                dropped: None,
                lost: HashSet::new(),
                delta: None,
                streams: HashMap::new(),
            })),
            changed,
            redactor,
        }
    }

    /// Queue an opaque core NewEvent. Deltas are offered only to the currently attached relay.
    ///
    /// # Errors
    /// Refuses an event without a stable id/kind or one too large for a JSON line.
    pub fn push(&self, mut event: Value) -> Result<(), Error> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A delta is checked together with the tail held back from its stream, so a secret
        // split across chunks is never emitted; the tail leaves with the stream's end.
        if !self.hold_back(&mut inner, &mut event) {
            return Ok(());
        }
        self.redactor.redact_value(&mut event);
        let valid_id = event
            .get("event_id")
            .and_then(Value::as_str)
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok());
        let kind = event
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Message("event has no kind".into()))?;
        if !valid_id
            || serde_json::to_vec(&event)
                .map_err(|_| Error::Message("invalid event".into()))?
                .len()
                + 26
                > MAX_LINE_BYTES
        {
            return Err(Error::Message(
                "event has an invalid id or exceeds the line limit".into(),
            ));
        }
        if kind.ends_with(".delta") {
            if let Some((_, tx)) = &inner.delta {
                let _ = tx.try_send(event);
            }
            return Ok(());
        }
        if kind == "git.status" || kind == "context.report" {
            // Only the newest report of each kind matters and the core keeps no receipt for one.
            inner.events.retain(|(_, v)| v["kind"] != kind);
        }
        if inner.events.len() >= EVENT_CAPACITY {
            let mut count = 0;
            if let Some((id, n)) = inner.dropped.take() {
                count = n;
                inner
                    .events
                    .retain(|(_, v)| v["event_id"].as_str() != Some(&id));
            }
            while inner.events.len() + 2 > EVENT_CAPACITY {
                if let Some((_, old)) = inner.events.pop_front()
                    && old["origin"] == "console"
                    && let Some(id) = old["event_id"].as_str()
                {
                    inner.lost.insert(id.to_owned());
                }
                count += 1;
            }
            append(&mut inner, event);
            let id = uuid::Uuid::new_v4().to_string();
            // A superseding notice gets a new id; an already-sent event is never mutated.
            let notice = json!({"event_id":id,"at":crate::now().to_string(),"origin":"system","kind":"system","data":{"code":"events.dropped","count":count}});
            inner.dropped = Some((id, count));
            append(&mut inner, notice);
        } else {
            append(&mut inner, event);
        }
        self.changed.send_replace(inner.position);
        Ok(())
    }

    /// Apply the per-stream holdback to `event`. Returns false when a delta has nothing to emit
    /// yet. A closing event first flushes its stream's tail (redacted) to the attached relay.
    fn hold_back(&self, inner: &mut Inner, event: &mut Value) -> bool {
        let kind = event["kind"].as_str().unwrap_or_default().to_owned();
        if let Some((id_field, text_field)) = delta_fields(&kind) {
            let (Some(id), Some(text)) = (
                event["data"][id_field].as_str().map(str::to_owned),
                event["data"][text_field].as_str().map(str::to_owned),
            ) else {
                return true;
            };
            let stream = inner.streams.entry((kind, id)).or_insert_with(|| Stream {
                carry: String::new(),
                template: Value::Null,
            });
            let joined = format!("{}{text}", stream.carry);
            let clean = self.redactor.redact_str(&joined).into_owned();
            let keep = self.redactor.held_tail(&clean);
            let split = clean.len() - keep;
            stream.carry = clean[split..].to_owned();
            let mut template = event.clone();
            template["data"][text_field] = Value::String(String::new());
            stream.template = template;
            if split == 0 {
                return false;
            }
            event["data"][text_field] = Value::String(clean[..split].to_owned());
            return true;
        }
        if kind == "turn.completed" {
            let streams: Vec<_> = inner.streams.keys().cloned().collect();
            for key in streams {
                self.flush(inner, &key);
            }
        } else if let Some((delta_kind, id_field)) = closes(&kind)
            && let Some(id) = event["data"][id_field].as_str()
        {
            self.flush(inner, &(delta_kind.to_owned(), id.to_owned()));
        }
        true
    }

    /// Close a stream and offer its withheld tail (redacted) to the attached relay.
    fn flush(&self, inner: &mut Inner, key: &(String, String)) {
        let Some(stream) = inner.streams.remove(key) else {
            return;
        };
        if stream.carry.is_empty() {
            return;
        }
        let Some((_, text_field)) = delta_fields(&key.0) else {
            return;
        };
        let mut event = stream.template;
        event["event_id"] = Value::String(uuid::Uuid::new_v4().to_string());
        event["data"][text_field] =
            Value::String(self.redactor.redact_str(&stream.carry).into_owned());
        if let Some((_, tx)) = &inner.delta {
            let _ = tx.try_send(event);
        }
    }

    /// Current retained events in production order, for inspection and shutdown adapters.
    #[must_use]
    pub fn pending(&self) -> Vec<Value> {
        self.after(0).into_iter().map(|(_, v)| v).collect()
    }

    /// Remove only events confirmed stored by the core.
    pub fn delivered(&self, ids: &[String]) {
        let ids: HashSet<_> = ids.iter().map(String::as_str).collect();
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .events
            .retain(|(_, v)| !v["event_id"].as_str().is_some_and(|id| ids.contains(id)));
        if inner
            .dropped
            .as_ref()
            .is_some_and(|(id, _)| ids.contains(id.as_str()))
        {
            inner.dropped = None;
        }
    }

    /// What became of these events, as far as this process knows.
    #[must_use]
    pub fn delivery(&self, ids: &HashSet<String>) -> Delivery {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if ids.iter().any(|id| inner.lost.contains(id)) {
            return Delivery::Lost;
        }
        let waiting = inner
            .events
            .iter()
            .any(|(_, v)| v["event_id"].as_str().is_some_and(|id| ids.contains(id)));
        if waiting {
            Delivery::Waiting
        } else {
            Delivery::Done
        }
    }

    pub(crate) fn after(&self, cursor: u64) -> Vec<(u64, Value)> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .events
            .iter()
            .filter(|(pos, _)| *pos > cursor)
            .cloned()
            .collect()
    }
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
    pub(crate) fn attach(&self, id: u64, tx: mpsc::Sender<Value>) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .delta = Some((id, tx));
    }
    pub(crate) fn detach(&self, id: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner
            .delta
            .as_ref()
            .is_some_and(|(current, _)| *current == id)
        {
            inner.delta = None;
            // Deltas are ephemeral and the final event carries the full redacted text.
            inner.streams.clear();
        }
    }
}

fn append(inner: &mut Inner, event: Value) {
    inner.position += 1;
    inner.events.push_back((inner.position, event));
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "sk-ant-oat01-FICTIONAL-example-token";

    fn outbox() -> (Outbox, mpsc::Receiver<Value>) {
        let r = Redactor::default();
        r.learn(TOKEN);
        let o = Outbox::with_redactor(r);
        let (tx, rx) = mpsc::channel(64);
        o.attach(1, tx);
        (o, rx)
    }
    #[allow(clippy::needless_pass_by_value)]
    fn ev(kind: &str, data: Value) -> Value {
        json!({"event_id":uuid::Uuid::new_v4().to_string(),"at":"2026-01-01T00:00:00Z","origin":"chat","kind":kind,"data":data})
    }
    fn msg(text: &str) -> Value {
        ev("message.agent.delta", json!({"msg_id":"m1","text":text}))
    }
    fn tool(chunk: &str) -> Value {
        ev("tool.output.delta", json!({"call_id":"c1","chunk":chunk}))
    }
    fn drain(rx: &mut mpsc::Receiver<Value>) -> String {
        let mut out = String::new();
        while let Ok(e) = rx.try_recv() {
            out.push_str(
                e["data"]["text"]
                    .as_str()
                    .or_else(|| e["data"]["chunk"].as_str())
                    .unwrap(),
            );
        }
        out
    }

    #[test]
    fn token_split_across_two_deltas_is_never_emitted() {
        let (o, mut rx) = outbox();
        let (a, b) = TOKEN.split_at(14);
        o.push(msg(&format!("key {a}"))).unwrap();
        let mut seen = drain(&mut rx);
        o.push(msg(&format!("{b} done"))).unwrap();
        seen.push_str(&drain(&mut rx));
        assert!(!seen.contains(a), "prefix leaked: {seen}");
        assert!(!seen.contains(b), "suffix leaked: {seen}");
        o.push(ev("message.agent", json!({"msg_id":"m1","text":"x"})))
            .unwrap();
        seen.push_str(&drain(&mut rx));
        assert_eq!(seen, "key [redacted] done");
    }

    #[test]
    fn token_split_across_three_deltas_and_tool_stream() {
        let (o, mut rx) = outbox();
        let mut seen = String::new();
        for part in [&TOKEN[..5], &TOKEN[5..20], &TOKEN[20..]] {
            o.push(tool(part)).unwrap();
            seen.push_str(&drain(&mut rx));
            assert!(!seen.contains(&TOKEN[..5]), "leaked: {seen}");
        }
        o.push(ev("tool.completed", json!({"call_id":"c1","status":"ok"})))
            .unwrap();
        seen.push_str(&drain(&mut rx));
        assert_eq!(seen, "[redacted]");
    }

    #[test]
    fn partial_prefix_of_ordinary_text_is_flushed_at_the_end() {
        let (o, mut rx) = outbox();
        o.push(msg("the prefix is sk-ant")).unwrap();
        let mut seen = drain(&mut rx);
        o.push(msg(" and more")).unwrap();
        seen.push_str(&drain(&mut rx));
        assert_eq!(seen, "the prefix is sk-ant and more");
        o.push(msg(" end sk-an")).unwrap();
        seen.push_str(&drain(&mut rx));
        o.push(ev("message.agent", json!({"msg_id":"m1","text":"x"})))
            .unwrap();
        seen.push_str(&drain(&mut rx));
        assert_eq!(seen, "the prefix is sk-ant and more end sk-an");
    }

    #[test]
    fn streams_are_independent_and_turn_end_flushes() {
        let (o, mut rx) = outbox();
        o.push(msg("a sk-ant")).unwrap();
        o.push(tool("b sk-ant")).unwrap();
        let mut seen = drain(&mut rx);
        o.push(msg("-oat01-FICTIONAL-example-token")).unwrap();
        seen.push_str(&drain(&mut rx));
        assert!(!seen.contains(TOKEN));
        assert!(!seen.contains("sk-ant-oat"));
        o.push(ev("turn.completed", json!({"status":"ok"})))
            .unwrap();
        seen.push_str(&drain(&mut rx));
        assert_eq!(seen.matches("[redacted]").count(), 1);
        assert!(seen.ends_with("sk-ant"), "tool tail lost: {seen}");
    }

    #[test]
    fn a_console_event_dropped_for_room_is_lost_not_delivered() {
        let outbox = Outbox::default();
        let event = |origin: &str| json!({"event_id":uuid::Uuid::new_v4().to_string(),"origin":origin,"kind":"system","data":{}});
        let first = event("console");
        let id = HashSet::from([first["event_id"].as_str().unwrap().to_owned()]);
        assert_eq!(outbox.delivery(&id), Delivery::Done);
        outbox.push(first).unwrap();
        assert_eq!(outbox.delivery(&id), Delivery::Waiting);
        for _ in 0..EVENT_CAPACITY {
            outbox.push(event("chat")).unwrap();
        }
        assert_eq!(outbox.delivery(&id), Delivery::Lost);
    }
}
