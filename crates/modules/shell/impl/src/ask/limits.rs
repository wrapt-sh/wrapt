//! The use limits (ADR-0129 decision 4): 20 new turns an hour per person,
//! counted from `shell.ask_turn` rows so the count holds across instances; one running turn per
//! person (the unique index); six turns per ask. And when a turn counts as interrupted.

use std::time::Duration;

use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

use super::{AskError, AskLimits, store};

/// The hourly window.
const HOUR: Duration = Duration::from_secs(3_600);

fn minus(at: Timestamp, d: Duration) -> Timestamp {
    let d = jiff::SignedDuration::try_from(d).unwrap_or(jiff::SignedDuration::MAX);
    Timestamp::from_jiff(at.as_jiff().checked_sub(d).unwrap_or(jiff::Timestamp::MIN))
}

pub(crate) fn plus(at: Timestamp, d: Duration) -> Timestamp {
    let d = jiff::SignedDuration::try_from(d).unwrap_or(jiff::SignedDuration::MAX);
    Timestamp::from_jiff(at.as_jiff().checked_add(d).unwrap_or(jiff::Timestamp::MAX))
}

/// Turns that started before this and still run are interrupted: their process died.
pub(crate) fn stale_before(limits: &AskLimits, now: Timestamp) -> Timestamp {
    minus(now, limits.wall_clock + limits.stale_grace)
}

/// Whether a turn `running` since `started_at` reads as interrupted at `now`.
pub(crate) fn is_stale(limits: &AskLimits, started_at: Timestamp, now: Timestamp) -> bool {
    started_at < stale_before(limits, now)
}

/// Refuses a new turn past the hourly limit, with the seconds until a turn leaves the hour.
pub(crate) async fn check_hourly(
    limits: &AskLimits,
    tx: &mut Tx,
    user: Uuid,
    now: Timestamp,
) -> Result<(), AskError> {
    let (count, oldest) = store::recent_turns(tx, user, minus(now, HOUR)).await?;
    if count < i64::from(limits.turns_per_hour) {
        return Ok(());
    }
    let free_at = oldest.map_or(plus(now, HOUR), |at| plus(at, HOUR));
    let left = free_at.as_jiff().as_second() - now.as_jiff().as_second();
    Err(AskError::RateLimited {
        retry_after: u64::try_from(left).unwrap_or(1).max(1),
        quota: limits.turns_per_hour,
    })
}
