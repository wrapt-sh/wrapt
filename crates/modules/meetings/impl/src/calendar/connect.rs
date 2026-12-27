//! The "Connect your Google Calendar" prompt (plan G6 7): when a
//! meeting has imported content and an internal invitee has no active Google connection, that
//! person is asked once. Meetings emits `meetings.calendar.connect_needed`; the Inbox describer
//! turns it into one `meetings.connect_calendar` item. The item ends when the person connects:
//! `integrations.connection.connected` is consumed (`calendar_connected_consumer`) and the item
//! with the person's dedupe key is resolved.

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_meetings_api::events::{CALENDAR_CONNECT_NEEDED, CalendarConnectNeededV1};

use crate::deps::MeetingsDeps;
use crate::events::emit;
use crate::failure::Failure;
use crate::meeting;

/// The Inbox dedupe key of one person's prompt.
#[must_use]
pub fn dedupe_key(user: Uuid) -> String {
    format!("connect:{user}")
}

/// Prompts every internal invitee of `meeting` who has no active Google connection and was never
/// prompted. Called in the transaction that imported content; `connected` is read before it opens.
pub(crate) async fn prompt_missing(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
    connected: &[UserId],
) -> Result<(), Failure> {
    let users: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT user_id FROM meetings.participant \
         WHERE meeting_id = $1 AND internal AND user_id IS NOT NULL AND NOT is_room \
           AND role IN ('organiser', 'invitee') ORDER BY user_id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?;
    for user in users {
        let prompted: Option<Option<wrapt_core::Timestamp>> = sqlx::query_scalar(
            "SELECT connect_calendar_prompted_at FROM meetings.user_pref WHERE user_id = $1",
        )
        .bind(user)
        .fetch_optional(&mut **tx)
        .await?;
        if prompted.flatten().is_some() {
            continue;
        }
        if connected.contains(&UserId::from_uuid(user)) {
            continue;
        }
        sqlx::query(
            "INSERT INTO meetings.user_pref (user_id, connect_calendar_prompted_at, updated_at) \
             VALUES ($1, $2, $2) ON CONFLICT (user_id) DO UPDATE SET \
               connect_calendar_prompted_at = EXCLUDED.connect_calendar_prompted_at, updated_at = EXCLUDED.updated_at",
        )
        .bind(user)
        .bind(deps.clock.now())
        .execute(&mut **tx)
        .await?;
        let facts = meeting::facts(tx, meeting).await?;
        emit(
            deps,
            tx,
            &facts,
            CALENDAR_CONNECT_NEEDED,
            &CalendarConnectNeededV1 {
                meeting_id: meeting,
                meeting: facts.key(),
                user_id: user,
            },
        )
        .await?;
    }
    Ok(())
}
