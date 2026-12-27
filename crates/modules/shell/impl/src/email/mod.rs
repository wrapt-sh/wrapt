//! Notification email (plan SV8c): pure local-time rules (D7), templates (D8, D9), and the
//! immediate channel (D4): the consumer `shell.email` schedules, the job `shell.deliver` sends.

mod deliver;
mod digest;
mod local_time;
mod repo;
mod schedule;
mod send;
mod templates;

pub use deliver::{DELIVER_KIND, deliver_job};
pub use digest::{
    DIGEST_KIND, DIGEST_SWEEP_KIND, digest_job, digest_sweep_job, digest_sweep_schedule,
};
pub(crate) use local_time::zone_and_name_of;
pub use local_time::{digest_due, quiet_until, zone_of};
pub use schedule::{EMAIL_CONSUMER, IMMEDIATE_DELAY, MAIL_QUEUE, email_consumer};
pub use templates::{
    DIGEST_CONTENT_BUDGET, DigestContent, DigestEmail, ImmediateContent, ImmediateEmail, ItemLine,
    fit_digest, freeze_title, module_label,
};
