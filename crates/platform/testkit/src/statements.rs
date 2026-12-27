//! Counts the SQL statements sqlx logs (its `sqlx::query` tracing events) on the current thread.
//! Use it in a current-thread test (`#[tokio::test]`).
//!
//! The pool's release check (`Db::pool_options` in `wrapt-db`) runs in sqlx's background task
//! on the same runtime, so it can fall inside a capture window; it is ignored. sqlx logs an empty
//! `db.statement` when the four-word `summary` is the whole text, so the check is recognised by
//! its `summary`, and a statement with an empty text is recorded as its summary.

use std::sync::{Arc, Mutex};

use tracing::subscriber::DefaultGuard;
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt};

#[derive(Clone, Default)]
struct StatementLog(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> Layer<S> for StatementLog {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        #[derive(Default)]
        struct Grab {
            statement: String,
            summary: String,
        }
        impl Grab {
            fn put(&mut self, field: &tracing::field::Field, value: String) {
                match field.name() {
                    "db.statement" => self.statement = value,
                    "summary" => self.summary = value,
                    _ => {}
                }
            }
        }
        impl tracing::field::Visit for Grab {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.put(field, format!("{value:?}"));
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.put(field, value.to_owned());
            }
        }
        if event.metadata().target() == "sqlx::query" {
            let mut grab = Grab::default();
            event.record(&mut grab);
            if grab.summary == wrapt_db::RELEASE_CHECK_SQL {
                return;
            }
            let text = if grab.statement.is_empty() {
                grab.summary
            } else {
                grab.statement
            };
            // A connection opened inside the window runs the test pool's session setup.
            if text.starts_with("SET SESSION AUTHORIZATION") {
                return;
            }
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(text);
        }
    }
}

/// A running capture; statements issued on this thread until [`Capture::finish`] are recorded.
pub struct Capture {
    log: StatementLog,
    guard: DefaultGuard,
}

/// Starts capturing.
pub fn capture() -> Capture {
    let log = StatementLog::default();
    let guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.clone()));
    Capture { log, guard }
}

impl Capture {
    /// Stops capturing and returns the statement texts in order.
    pub fn finish(self) -> Vec<String> {
        drop(self.guard);
        std::mem::take(
            &mut *self
                .log
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// Number of transactions a captured code path used. sqlx sends `Tx::begin`'s
/// `BEGIN; SET LOCAL ROLE ...` batch without a `sqlx::query` event, so the count is of the
/// transactions that ended with an explicit `COMMIT` or `ROLLBACK` (one event each). A transaction
/// dropped without either is not counted; code under test must finish its transactions. A
/// request's transaction count is its pool checkouts for transactional work (performance plan
/// section 2.5).
pub fn begin_count(statements: &[String]) -> usize {
    statements
        .iter()
        .filter(|s| {
            let s = s.trim().trim_end_matches(';').trim_end();
            s.eq_ignore_ascii_case("COMMIT") || s.eq_ignore_ascii_case("ROLLBACK")
        })
        .count()
}
