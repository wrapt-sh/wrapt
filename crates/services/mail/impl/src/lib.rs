//! The mail service (ADR-0015 as built, SV4): SMTP or SES delivery with idempotent records, direct and
//! queued sends, retention and a privacy handler.

mod attempt;
mod config;
mod message;
mod privacy;
mod purge;
mod reply;
mod repo;
mod send_job;
mod service;
mod ses;
mod smtp;
mod state;
pub mod templates;
#[cfg(feature = "testing")]
pub mod testing;
mod transport;

use wrapt_db::{Schema, migrate::MigratorSpec};

pub use attempt::{MAX_SEND_ATTEMPTS, SendTiming};
pub use config::{MailConfig, SesConfig, SmtpConfig, TlsMode, TransportKind};
pub use privacy::{MailPrivacy, privacy_entry};
pub use purge::{PurgeReport, purge_job, purge_schedule};
pub use send_job::{queue_spec, send_job, send_job_with};
pub use service::{Mail, MailBuildError, MailCore, WeakMailHandle, verify_buildable};
pub use ses::SesTransport;
pub use smtp::SmtpTransport;
pub use state::{
    Candidate, ConfigSource, FILE_GENERATION, MailState, REFRESH_TTL_SECS, Reconfigured,
    SourceError,
};
pub use transport::{OutgoingEmail, SmtpStatus, Transport, TransportError, TransportReceipt};

/// The schema owned by the mail service.
pub const SCHEMA: Schema = Schema::new("mail");

/// Embedded forward-only mail migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registration for the platform migration plan.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The outbound email queue.
pub const QUEUE: &str = "mail";
