//! The import's own events (plan D13): `campaigns.import.run_completed` and
//! `campaigns.import.account_status_changed` have no one campaign to be about, so their subject is
//! an external reference (`campaigns:import_run:<id>`, `campaigns:ad_account:<id>`) and they carry
//! the project stamp of the account. `campaigns.import.object_mapped` is about the campaign the
//! object moved to or from and is emitted by [`Service::emit_object_mapped`]. Payloads carry
//! counts, statuses and keys only: no account, object or campaign name.

use uuid::Uuid;
use wrapt_campaigns_api::{
    ImportAccountStatusChangedV1, ImportObjectMappedV1, ImportRunCompletedV1,
};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Events, Subject};

use super::repo::{AccountRow, Counts, ObjectRow, RunRow};
use crate::repo::{CampaignRow, project_of};
use crate::service::{Failure, Service, unavailable};

fn subject(kind: &str, id: Uuid) -> Result<Subject, Failure> {
    let reference = ExternalRef::new("campaigns", &format!("{kind}:{id}")).map_err(unavailable)?;
    Ok(Subject {
        reference: Ref::External(reference),
        id,
        version: None,
    })
}

fn acl(account: &AccountRow) -> AclSnapshot {
    AclSnapshot::org().in_project(Some(project_of(account.project_id)))
}

/// An account moved to `to`.
pub(crate) async fn account_status_changed(
    events: &Events,
    tx: &mut Tx,
    account: &AccountRow,
    to: &str,
) -> Result<(), Failure> {
    let payload = ImportAccountStatusChangedV1 {
        account_id: account.id,
        platform: account.platform.clone(),
        from: account.status.clone(),
        to: to.to_owned(),
    };
    let draft = EventDraft::new(
        "campaigns.import.account_status_changed",
        subject("ad_account", account.id)?,
        &payload,
        acl(account),
    )
    .map_err(unavailable)?;
    events.emit(tx, draft).await?;
    Ok(())
}

/// A run was promoted.
pub(crate) async fn run_completed(
    events: &Events,
    tx: &mut Tx,
    account: &AccountRow,
    run: &RunRow,
    counts: Counts,
) -> Result<(), Failure> {
    let payload = ImportRunCompletedV1 {
        run_id: run.id,
        account_id: account.id,
        platform: account.platform.clone(),
        kind: run.kind.clone(),
        window_from: run.window_from.to_string(),
        window_to: run.window_to.to_string(),
        days_read: counts.days_read,
        days_changed: counts.days_changed,
        entries_written: counts.entries_written,
    };
    let draft = EventDraft::new(
        "campaigns.import.run_completed",
        subject("import_run", run.id)?,
        &payload,
        acl(account),
    )
    .map_err(unavailable)?;
    events.emit(tx, draft).await?;
    Ok(())
}

impl Service {
    /// An object was mapped to `to` (`mapped`, about that campaign) or left `from` (`unmapped`,
    /// about that campaign).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit_object_mapped(
        &self,
        tx: &mut Tx,
        account: &AccountRow,
        object: &ObjectRow,
        about: &CampaignRow,
        action: &str,
        how: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<(), Failure> {
        let payload = ImportObjectMappedV1 {
            object_id: object.id,
            platform: account.platform.clone(),
            object_kind: object.kind.clone(),
            action: action.to_owned(),
            how: how.map(str::to_owned),
            from: from.map(str::to_owned),
            to: to.map(str::to_owned),
        };
        self.emit(
            tx,
            "campaigns.import.object_mapped",
            about,
            &payload,
            crate::events::facets(&about.status, &about.kind),
        )
        .await
    }
}
