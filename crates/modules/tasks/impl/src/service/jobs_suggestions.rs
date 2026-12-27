//! Suggestion markers and their events share each locked task's transaction (plan D7).
use super::*;
use wrapt_core::Timestamp;

/// Counts UTC weekdays after the creation date, excluding that date. At most five are
/// needed, so old suggestions never require an unbounded calendar walk after downtime.
fn working_days(created: Timestamp, now: Timestamp) -> Result<u8, TasksError> {
    let mut date = created.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    let today = now.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    let mut days = 0;
    while date < today && days < 5 {
        date = date
            .checked_add(jiff::Span::new().days(1))
            .map_err(unavailable)?;
        if !matches!(
            date.weekday(),
            jiff::civil::Weekday::Saturday | jiff::civil::Weekday::Sunday
        ) {
            days += 1;
        }
    }
    Ok(days)
}
fn hint(row: &TaskRow, key: &str) -> Option<Uuid> {
    row.suggestion.as_ref()?.get(key)?.as_str()?.parse().ok()
}

impl Service {
    pub(crate) async fn run_suggestions(&self, cx: &Ctx) -> Result<(), Failure> {
        let mut after = None;
        loop {
            self.enabled(cx)?;
            let ids = self
                .maintenance_page(
                    cx,
                    "t.status='suggested' AND t.deleted_at IS NULL AND t.created_at <= $2",
                    after,
                    cx.now(),
                )
                .await?;
            if ids.is_empty() {
                return Ok(());
            }
            for id in &ids {
                let (s, caller, id) = (self.clone(), cx.clone(), *id);
                crate::fence::retry_tx(&self.deps.db, cx, move |tx| {
                    let (s, cx) = (s.clone(), caller.clone());
                    Box::pin(async move { s.suggestion_lifecycle_in(tx, &cx, id).await })
                })
                .await?;
            }
            after = ids.last().copied();
        }
    }

    async fn suggestion_lifecycle_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let Some(mut row) = self.maintenance_row(tx, cx, id).await? else {
            return Ok(());
        };
        if row.status != "suggested" || row.deleted_at.is_some() {
            return Ok(());
        }
        let days = working_days(row.created_at, cx.now())?;
        let suggestion = row
            .suggestion
            .as_ref()
            .ok_or_else(|| unavailable("suggestion"))?;
        let remind = days >= 3 && suggestion["reminded_at"].is_null();
        let escalate = days >= 5 && suggestion["escalated_at"].is_null();
        let recipient = hint(&row, "assignee_hint").or_else(|| hint(&row, "owner_hint"));
        let owner = hint(&row, "owner_hint");
        if remind || escalate {
            let suggestion = row
                .suggestion
                .as_mut()
                .ok_or_else(|| unavailable("suggestion"))?;
            if remind {
                suggestion["reminded_at"] = json!(cx.now());
            }
            if escalate {
                suggestion["escalated_at"] = json!(cx.now());
            }
            stamp(&mut row, cx)?;
            repo::save(tx, &row).await?;
            if remind && recipient.is_some() {
                self.emit(
                    tx,
                    "tasks.task.suggestion_reminder_due",
                    &row,
                    &SuggestionReminderDueV1 { recipient },
                    None,
                    None,
                )
                .await?;
            }
            if escalate && owner.is_some() {
                self.emit(
                    tx,
                    "tasks.task.suggestion_escalation_due",
                    &row,
                    &SuggestionEscalationDueV1 { recipient: owner },
                    None,
                    None,
                )
                .await?;
            }
        }
        if row.created_at <= jobs::days_before(cx.now(), 14) {
            self.suggestion_dismiss_in(
                tx,
                cx,
                Which::Id(id),
                DismissSuggestion {
                    reason: CancelReason::Stale,
                    merged_into: None,
                },
                None,
                None,
            )
            .await?;
        }
        Ok(())
    }
}
