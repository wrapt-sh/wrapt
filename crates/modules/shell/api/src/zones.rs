//! Effective user time zones shared by modules.

use wrapt_core::id::UserId;

use crate::ShellError;

/// The effective time zone for a person's local calendar.
#[wrapt_core::contract(remote = "time-zones")]
#[async_trait::async_trait]
pub trait TimeZones: Send + Sync {
    /// The IANA name of `user`'s effective time zone: the preference (`shell.user_pref.time_zone`)
    /// when it names a known zone, else identity's `timezone` when it does, else "UTC".
    async fn time_zone(&self, user: UserId) -> Result<String, ShellError>;
}
