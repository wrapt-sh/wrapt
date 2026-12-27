//! Due notices use the assignee's local calendar and commit each date marker with its event.
use super::*;
use jiff::tz::TimeZone;
use std::collections::HashMap;
use tokio::sync::Mutex;
use wrapt_core::id::UserId;

impl Service {
    pub(crate) async fn run_due(&self, cx: &Ctx) -> Result<(), Failure> {
        let mut after = None;
        // Shared only across retry closures in this run; a later run reads current preferences.
        let zones = Arc::new(Mutex::new(HashMap::new()));
        loop {
            self.enabled(cx)?;
            let ids = self.maintenance_page(cx, "t.status NOT IN ('done','canceled') AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.assignee_id IS NOT NULL AND t.due_date IS NOT NULL AND t.created_at <= $2", after, cx.now()).await?;
            if ids.is_empty() {
                return Ok(());
            }
            for id in &ids {
                let (s, caller, id) = (self.clone(), cx.clone(), *id);
                let zones = zones.clone();
                crate::fence::retry_tx(&self.deps.db, cx, move |tx| {
                    let (s, cx, zones) = (s.clone(), caller.clone(), zones.clone());
                    Box::pin(async move {
                        let mut zones = zones.lock().await;
                        s.due_notice_in(tx, &cx, id, &mut zones).await
                    })
                })
                .await?;
            }
            after = ids.last().copied();
        }
    }

    async fn due_notice_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        zones: &mut HashMap<UserId, TimeZone>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let Some(mut row) = self.maintenance_row(tx, cx, id).await? else {
            return Ok(());
        };
        if matches!(row.status.as_str(), "done" | "canceled")
            || row.deleted_at.is_some()
            || row.archived_at.is_some()
        {
            return Ok(());
        }
        let (Some(assignee_id), Some(due_date)) = (row.assignee_id, row.due_date) else {
            return Ok(());
        };
        let user = UserId::from_uuid(assignee_id);
        let zone = if let Some(zone) = zones.get(&user) {
            zone.clone()
        } else {
            let name = self.deps.zones.time_zone(user).await.map_err(unavailable)?;
            let zone = TimeZone::get(&name).map_err(unavailable)?;
            zones.insert(user, zone.clone());
            zone
        };
        let today = cx.now().as_jiff().to_zoned(zone).date();
        let soon = due_date.as_jiff() == today
            || today.checked_add(jiff::Span::new().days(1)).ok() == Some(due_date.as_jiff());
        let overdue = due_date.as_jiff() < today;
        if (row.overdue_notified_for == Some(due_date) && !overdue)
            || (row.due_soon_notified_for == Some(due_date) && !soon && !overdue)
        {
            row.due_soon_notified_for = None;
            row.overdue_notified_for = None;
            stamp(&mut row, cx)?;
            repo::save(tx, &row).await?;
            self.emit(
                tx,
                "tasks.task.due_cleared",
                &row,
                &DueClearedV1 {
                    assignee_id: Some(assignee_id),
                    due_date: Some(due_date),
                },
                None,
                None,
            )
            .await?;
        }
        if soon && row.due_soon_notified_for != Some(due_date) {
            row.due_soon_notified_for = Some(due_date);
            stamp(&mut row, cx)?;
            repo::save(tx, &row).await?;
            self.emit(
                tx,
                "tasks.task.due_soon",
                &row,
                &DueSoonV1 {
                    assignee_id,
                    due_date,
                },
                None,
                None,
            )
            .await?;
        } else if overdue && row.overdue_notified_for != Some(due_date) {
            row.overdue_notified_for = Some(due_date);
            stamp(&mut row, cx)?;
            repo::save(tx, &row).await?;
            self.emit(
                tx,
                "tasks.task.overdue",
                &row,
                &OverdueV1 {
                    assignee_id,
                    due_date,
                },
                None,
                None,
            )
            .await?;
        }
        Ok(())
    }
}
