//! Wrapt domain events, activity feed and audit trail (ADR-0006): the outbox and the audit
//! schemas, their derived grants and the partition helper.

use std::sync::LazyLock;

use sqlx::migrate::Migrator;
use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

pub mod activity;
pub mod admin;
pub mod audit;
pub mod audit_privacy;
pub mod audit_read;
pub mod causation;
pub mod consumer;
pub mod consumers;
mod dedupe;
mod emit;
mod envelope;
mod error;
pub mod feed;
pub mod grants;
pub mod maintenance;
pub mod metrics;
pub mod partitions;
pub mod privacy;
pub mod project_backfill;
pub mod publisher;
mod registry;
pub mod retention;
pub mod retention_logs;
mod runner;
mod singleton;
pub mod startup;
mod version;
mod wake;

pub use activity::{
    ActivityDescriber, ActivityDraft, ActivityEntry, ActivityNotice, ActivityNotifier,
    NoopActivityNotifier, NoticeKind, history_consumer,
};
pub use audit::{AuditCategory, AuditDraft, AuditOutcome, AuditWriter, AuditWriterConfig};
pub use consumer::{
    Backoff, ConsumerSpec, EventFilter, EventHandler, HandlerCtx, HandlerError, OnFailure,
    StartFrom,
};
pub use dedupe::dedupe;
pub use emit::{EventDraft, MAX_FACETS_BYTES, MAX_PAYLOAD_BYTES};
pub use envelope::{
    AclSnapshot, ActivityEntryId, AuditId, ContactTerm, Event, EventId, ProjectAudience, Subject,
    UnknownClass, Visibility,
};
pub use error::{EventsError, RegistryError};
pub use feed::{FeedListener, Payloads};
pub use metrics::{Metrics, MetricsSnapshot};
pub use publisher::{BatchOutcome, Publisher, PublisherConfig};
pub use registry::{
    BatchGate, BatchHold, ConsumerGate, Emitter, EventSpec, EventTypeInfo, Events, EventsBuilder,
    ModuleEvents, Upcast, UpcastError, VersionInfo, VersionSpec,
};
pub use runner::{ConsumerRunner, FALLBACK_POLL, LAG_STEP, RunOutcome, RunStatus};
pub use singleton::{PUBLISHER_SINGLETON, consumer_singleton_name};
pub use startup::{StartupCheckError, StartupProblem, check_database};
pub use version::Upcasted;
pub use wake::{ConsumerWakes, WAKE_CHANNEL};

/// The schema of the outbox, consumers and the activity feed.
pub const SCHEMA: Schema = Schema::new("events");

/// The append-only audit schema.
pub const AUDIT_SCHEMA: Schema = Schema::new("audit");

/// The embedded `events` migrations.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The embedded `audit` migrations. The macro takes the history table from this crate's
/// `sqlx.toml` (`events._sqlx_migrations`), so the audit history table is set by hand.
pub static AUDIT_MIGRATOR: LazyLock<Migrator> = LazyLock::new(|| {
    let mut migrator = sqlx::migrate!("./migrations-audit");
    migrator.dangerous_set_table_name("audit._sqlx_migrations");
    migrator
});

/// Both migrators as `wrapt-db` registers them: `events` first, then `audit`.
#[must_use]
pub fn migrator_specs() -> [MigratorSpec; 2] {
    [
        MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR),
        MigratorSpec::new(
            AUDIT_SCHEMA,
            env!("CARGO_PKG_NAME"),
            LazyLock::force(&AUDIT_MIGRATOR),
        ),
    ]
}

impl Events {
    /// Starts an [`audit::AuditWriter`](crate::audit::AuditWriter) that counts dropped records
    /// in this handle's metrics (`audit_async_dropped_total`).
    #[must_use]
    pub fn audit_writer(
        &self,
        db: wrapt_db::Db,
        config: audit::AuditWriterConfig,
    ) -> (audit::AuditWriter, tokio::task::JoinHandle<()>) {
        audit::AuditWriter::spawn_with(db, config, self.metrics.clone())
    }

    /// Deletes the outbox rows of `module` that are not yet published (`feed_seq` is null), for
    /// a module that is being uninstalled: its events never reach the feed. Published rows stay,
    /// as the feed is replayable history owned by retention. Returns the rows deleted. Idempotent.
    /// The events role owns the outbox; no grant to the module's role is involved.
    ///
    /// # Errors
    /// A database failure.
    pub async fn drop_outbox_for_module(
        &self,
        db: &wrapt_db::Db,
        cx: &wrapt_core::Ctx,
        module: &str,
    ) -> Result<u64, EventsError> {
        let mut tx = wrapt_db::Tx::begin(db, SCHEMA, cx).await?;
        let gone: i64 = sqlx::query_scalar("SELECT wrapt_api_v1.event_drop_unpublished($1)")
            .bind(module)
            .fetch_one(&mut *tx)
            .await
            .map_err(wrapt_db::DbError::from)?;
        tx.commit().await?;
        Ok(u64::try_from(gone).unwrap_or(0))
    }

    /// Removes what a purged plugin left here: the content of its published events and of its
    /// lines of history (the rows leave with their normal retention), its events that were never
    /// published, and the cursors and set-aside events of its consumers. The audit trail stays as
    /// it is. `module` is the first part of the plugin's event types and consumer names.
    /// Idempotent.
    ///
    /// # Errors
    /// A database failure.
    pub async fn purge_module(
        &self,
        db: &wrapt_db::Db,
        cx: &wrapt_core::Ctx,
        module: &str,
    ) -> Result<(), EventsError> {
        self.drop_outbox_for_module(db, cx, module).await?;
        let own = format!("{module}.");
        let mut tx = wrapt_db::Tx::begin(db, SCHEMA, cx).await?;
        for statement in [
            "UPDATE events.outbox SET payload = '{}', facets = NULL, client_key = NULL \
             WHERE starts_with(type, $1) AND (payload <> '{}' OR facets IS NOT NULL)",
            "UPDATE events.activity a SET summary = '', data = '{}' FROM events.outbox o \
             WHERE o.id = a.event_id AND starts_with(o.type, $1) \
               AND (a.summary <> '' OR a.data <> '{}')",
            "DELETE FROM events.dead_letter WHERE starts_with(consumer, $1)",
            "DELETE FROM events.consumer_gap WHERE starts_with(consumer, $1)",
            "DELETE FROM events.consumer WHERE starts_with(name, $1)",
        ] {
            sqlx::query(statement)
                .bind(&own)
                .execute(&mut *tx)
                .await
                .map_err(wrapt_db::DbError::from)?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// How many events of `event_type` whose payload member `field` equals `value` the consumer
    /// `consumer` has not been delivered yet: published after its cursor, or not published at
    /// all, or parked unresolved in the dead letters (a failed delivery advances the cursor). A module that must settle an obligation before it deletes its data (the Mail purge,
    /// PL7) asks it; it reads only the feed and the consumer cursor. A consumer that never ran
    /// has a cursor of 0. Not counted: events retention already removed (the cursor is past
    /// them).
    ///
    /// # Errors
    /// A database failure.
    pub async fn undelivered_to(
        &self,
        db: &wrapt_db::Db,
        cx: &wrapt_core::Ctx,
        consumer: &str,
        event_type: &str,
        field: &str,
        value: &str,
    ) -> Result<u64, EventsError> {
        let mut tx = wrapt_db::Tx::begin(db, SCHEMA, cx).await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM events.outbox o \
             WHERE o.type = $2 AND o.payload ->> $3 = $4 \
               AND (o.feed_seq IS NULL OR o.feed_seq > \
                    COALESCE((SELECT last_feed_seq FROM events.consumer WHERE name = $1), 0) \
                    OR EXISTS (SELECT 1 FROM events.dead_letter d \
                               WHERE d.consumer = $1 AND d.event_id = o.id \
                                 AND d.resolved_at IS NULL))",
        )
        .bind(consumer)
        .bind(event_type)
        .bind(field)
        .bind(value)
        .fetch_one(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
        tx.rollback().await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// Checks that the database matches this crate and the registered modules (see
    /// [`startup::check_database`]).
    ///
    /// # Errors
    /// Every problem found, all at once.
    pub async fn check_database(
        &self,
        db: &wrapt_db::Db,
        module_schemas: &[Schema],
    ) -> Result<(), StartupCheckError> {
        check_database(db, module_schemas).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_db::migrate::MigrationPlan;

    #[test]
    fn each_schema_has_its_own_history_table() {
        assert_eq!(MIGRATOR.table_name.to_string(), "events._sqlx_migrations");
        assert_eq!(
            AUDIT_MIGRATOR.table_name.to_string(),
            "audit._sqlx_migrations"
        );
    }

    #[test]
    fn both_specs_register_in_declared_order() {
        let [events, audit] = migrator_specs();
        // Declared order is events, then audit; the plan accepts them in either argument order.
        let plan = MigrationPlan::declared([audit.clone(), events.clone()]).unwrap();
        let schemas: Vec<_> = plan.specs().iter().map(|s| s.schema().name()).collect();
        assert_eq!(schemas, ["events", "audit"]);
        assert!(events.migrator().iter().next().is_some());
        assert!(audit.migrator().iter().next().is_some());
    }
}
