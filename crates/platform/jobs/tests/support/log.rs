//! Captures `tracing` events of the current thread (use it in a current-thread test).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tracing::Level;
use tracing::subscriber::DefaultGuard;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

#[derive(Debug, Clone)]
pub struct Logged {
    pub level: Level,
    pub target: String,
    pub text: String,
}

/// A span captured at creation, with subsequent field recordings included.
#[derive(Debug, Clone)]
pub struct LoggedSpan {
    /// The span's tracing name.
    pub name: String,
    /// Its immediate parent's name, if present.
    pub parent: Option<String>,
    /// The final debug-formatted values of its recorded attributes.
    pub fields: BTreeMap<String, String>,
}

#[derive(Default)]
struct Captured {
    events: Vec<Logged>,
    spans: BTreeMap<u64, LoggedSpan>,
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Captured>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

impl<S: tracing::Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Sink {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: Context<'_, S>,
    ) {
        let parent = ctx
            .span(id)
            .and_then(|span| span.parent().map(|p| p.name().to_owned()));
        let mut fields = BTreeMap::new();
        attrs.record(&mut Fields(&mut fields));
        self.0.lock().unwrap().spans.insert(
            id.into_u64(),
            LoggedSpan {
                name: attrs.metadata().name().to_owned(),
                parent,
                fields,
            },
        );
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        _ctx: Context<'_, S>,
    ) {
        if let Some(span) = self.0.lock().unwrap().spans.get_mut(&id.into_u64()) {
            values.record(&mut Fields(&mut span.fields));
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        struct Grab(String);
        impl tracing::field::Visit for Grab {
            fn record_debug(&mut self, f: &tracing::field::Field, v: &dyn std::fmt::Debug) {
                self.0.push_str(&format!("{}={v:?} ", f.name()));
            }
        }
        let mut grab = Grab(String::new());
        event.record(&mut grab);
        self.0.lock().unwrap().events.push(Logged {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            text: grab.0,
        });
    }
}

pub struct Capture {
    sink: Sink,
    _guard: DefaultGuard,
}

pub fn capture() -> Capture {
    let sink = Sink::default();
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(sink.clone()));
    Capture {
        sink,
        _guard: guard,
    }
}

impl Capture {
    pub fn events(&self) -> Vec<Logged> {
        self.sink.0.lock().unwrap().events.clone()
    }

    /// Captured spans, including those that have already closed.
    pub fn spans(&self) -> Vec<LoggedSpan> {
        self.sink
            .0
            .lock()
            .unwrap()
            .spans
            .values()
            .cloned()
            .collect()
    }

    pub fn errors(&self) -> Vec<Logged> {
        self.events()
            .into_iter()
            .filter(|e| e.level == Level::ERROR && !e.target.starts_with("sqlx"))
            .collect()
    }
}

impl Capture {
    /// Forgets what was captured so far.
    pub fn clear(&self) {
        let mut captured = self.sink.0.lock().unwrap();
        captured.events.clear();
        captured.spans.clear();
    }
}
