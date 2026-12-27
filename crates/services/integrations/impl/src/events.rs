//! The service's events: registration, subjects and ACLs (D8, D10, D12).
//!
//! Subjects are external references (`ExternalRef`, the grammar of `wrapt_core::refs`) with a
//! stable UUID derived from the reference text, so the same pull request always has the same
//! subject id: `integrations:connection:<uuid>`, `integrations:provider:<id>` and, for synced
//! items, the item's own key (`github:<repo_id>:pr:<number>`).

use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};
use wrapt_integrations_api::ads::{AdReportDayV1, AdReportRunV1};
use wrapt_integrations_api::events::{
    ACTION_EXECUTED, ACTION_FAILED, AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED,
    ActionExecutedV1, ActionFailedV1, CONNECTION_CONNECTED, CONNECTION_REAUTH_REQUIRED,
    CONNECTION_REVOKED, CONNECTION_STATUS_CHANGED, ConnectionConnectedV1,
    ConnectionReauthRequiredV1, ConnectionRevokedV1, ConnectionStatusChangedV1,
    GITHUB_BRANCH_SYNCED, GITHUB_CHECK_SUITE_SYNCED, GITHUB_PULL_REQUEST_SYNCED,
    GOOGLE_CALENDAR_EVENT_SYNCED, GOOGLE_CALENDAR_RESYNCED, GOOGLE_MEET_RECORDING_SYNCED,
    GRANOLA_NOTE_SYNCED, GithubBranchSyncedV1, GithubCheckSuiteSyncedV1, GithubPullRequestSyncedV1,
    GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1, GoogleMeetRecordingSyncedV1,
    GranolaNoteSyncedV1, PROVIDER_DEGRADED, ProviderDegradedV1, ZOOM_RECORDING_SYNCED,
    ZoomRecordingSyncedV1,
};
use wrapt_integrations_api::sdk::NormalizedItem;

use crate::SCHEMA;
use crate::error::{CoreError, CoreResult};

/// The longest external id the reference grammar admits.
const MAX_ID: usize = 200;

/// Registers every integrations event (D8, D10, D12). Pass to `Events::builder().module(..)`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: wrapt_integrations_api::MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(CONNECTION_CONNECTED).version::<ConnectionConnectedV1>(1),
            EventSpec::new(CONNECTION_REAUTH_REQUIRED).version::<ConnectionReauthRequiredV1>(1),
            EventSpec::new(CONNECTION_REVOKED).version::<ConnectionRevokedV1>(1),
            EventSpec::new(CONNECTION_STATUS_CHANGED).version::<ConnectionStatusChangedV1>(1),
            EventSpec::new(PROVIDER_DEGRADED).version::<ProviderDegradedV1>(1),
            EventSpec::new(GITHUB_PULL_REQUEST_SYNCED).version::<GithubPullRequestSyncedV1>(1),
            EventSpec::new(GITHUB_BRANCH_SYNCED).version::<GithubBranchSyncedV1>(1),
            EventSpec::new(GITHUB_CHECK_SUITE_SYNCED).version::<GithubCheckSuiteSyncedV1>(1),
            EventSpec::new(GOOGLE_CALENDAR_EVENT_SYNCED).version::<GoogleCalendarEventSyncedV1>(1),
            EventSpec::new(GOOGLE_CALENDAR_RESYNCED).version::<GoogleCalendarResyncedV1>(1),
            EventSpec::new(GOOGLE_MEET_RECORDING_SYNCED).version::<GoogleMeetRecordingSyncedV1>(1),
            EventSpec::new(GRANOLA_NOTE_SYNCED).version::<GranolaNoteSyncedV1>(1),
            EventSpec::new(ZOOM_RECORDING_SYNCED).version::<ZoomRecordingSyncedV1>(1),
            EventSpec::new(AD_REPORT_DAY_SYNCED).version::<AdReportDayV1>(1),
            EventSpec::new(AD_REPORT_RUN_COMPLETED).version::<AdReportRunV1>(1),
            EventSpec::new(ACTION_EXECUTED).version::<ActionExecutedV1>(1),
            EventSpec::new(ACTION_FAILED).version::<ActionFailedV1>(1),
        ],
        describer: None,
    }
}

/// A stable UUID (version 8, from the SHA-256 of `key`) for something that has no id of its own.
#[must_use]
pub fn derive_uuid(key: &str) -> Uuid {
    let digest = Sha256::digest(key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// Makes an external id valid for the reference grammar: other characters become `_xx`, and a
/// long id is cut and ends with a hash of the whole.
fn sanitize_id(id: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "_{b:02x}");
        }
    }
    if out.len() > MAX_ID {
        let digest = Sha256::digest(id.as_bytes());
        let mut tag = String::new();
        for b in &digest[..8] {
            let _ = write!(tag, "{b:02x}");
        }
        out.truncate(MAX_ID - tag.len() - 1);
        out.push('-');
        out.push_str(&tag);
    }
    out
}

/// The reference for `namespace:id`, with the id made valid.
///
/// # Errors
/// [`CoreError::Invariant`] when `namespace` is not a valid reference namespace.
pub fn external_ref(namespace: &str, id: &str) -> CoreResult<Ref> {
    ExternalRef::new(namespace, &sanitize_id(id))
        .map(Ref::External)
        .map_err(|e| CoreError::Invariant(format!("reference namespace `{namespace}`: {e}")))
}

/// The subject of a connection event.
///
/// # Errors
/// Never in practice (the namespace is a constant).
pub fn connection_subject(connection_id: Uuid) -> CoreResult<Subject> {
    Ok(Subject {
        reference: external_ref("integrations", &format!("connection:{connection_id}"))?,
        id: connection_id,
        version: None,
    })
}

/// The subject of a provider event.
///
/// # Errors
/// Never in practice (the namespace is a constant).
pub fn provider_subject(provider: &str) -> CoreResult<Subject> {
    let key = format!("integrations:provider:{provider}");
    Ok(Subject {
        reference: external_ref("integrations", &format!("provider:{provider}"))?,
        id: derive_uuid(&key),
        version: None,
    })
}

/// The subject of a synced item: its external reference, a UUID derived from the key, and the
/// item's version.
///
/// # Errors
/// [`CoreError::Invariant`] when the item's key does not start with a valid namespace.
pub fn item_subject(item: &NormalizedItem) -> CoreResult<Subject> {
    let (namespace, rest) = item
        .subject_key
        .split_once(':')
        .unwrap_or(("integrations", item.subject_key.as_str()));
    Ok(Subject {
        reference: external_ref(namespace, rest)?,
        id: derive_uuid(&item.subject_key),
        version: Version::try_from(item.version).ok(),
    })
}

/// Who may see events about a connection: everyone but guests for an org connection, its owner
/// for a user connection.
#[must_use]
pub fn connection_acl(owner_user_id: Option<Uuid>) -> AclSnapshot {
    owner_user_id.map_or_else(AclSnapshot::org, |owner| {
        AclSnapshot::restricted(vec![owner])
    })
}

/// Writes an event in `tx`.
///
/// # Errors
/// [`crate::error::CoreError::Events`] for an unregistered type or a failed write.
pub async fn emit(
    events: &Events,
    tx: &mut wrapt_db::Tx,
    event_type: &str,
    subject: Subject,
    payload: &impl serde::Serialize,
    acl: AclSnapshot,
) -> crate::error::CoreResult<()> {
    let draft = EventDraft::new(event_type, subject, payload, acl)?;
    events.emit(tx, draft).await?;
    Ok(())
}

/// [`emit_item`] for an item bound to projects (ADR-0112): one event per project in `projects`,
/// each stamped with its project in the snapshot and carrying a dedupe key suffixed by the project
/// (`<subject key>@<version>:<project>`), so two projects that bind one shared repo each get their
/// own event and neither is mistaken for the other's. No project leaves the single event
/// unstamped and without a key, exactly as [`emit_item`] writes it.
///
/// # Errors
/// As [`emit_item`].
pub async fn emit_item_in_projects(
    events: &Events,
    tx: &mut wrapt_db::Tx,
    item: &NormalizedItem,
    acl: AclSnapshot,
    projects: &[Uuid],
) -> CoreResult<()> {
    if projects.is_empty() {
        return emit_item(events, tx, item, acl).await;
    }
    let payload = item.payload_json()?;
    for project in projects {
        let draft = EventDraft::new(
            item.event_type(),
            item_subject(item)?,
            &payload,
            acl.clone(),
        )?
        .in_project(Some(*project))
        .client_key(format!("{}@{}:{project}", item.subject_key, item.version));
        events.emit(tx, draft).await?;
    }
    Ok(())
}

/// Emits the event of a synced item in `tx`: the type and payload come from the item, the
/// subject from its key (stable across runs) and version.
///
/// # Errors
/// [`CoreError::Invariant`] for a malformed subject key; event failures.
pub async fn emit_item(
    events: &Events,
    tx: &mut wrapt_db::Tx,
    item: &NormalizedItem,
    acl: AclSnapshot,
) -> CoreResult<()> {
    let payload = item.payload_json()?;
    emit(
        events,
        tx,
        item.event_type(),
        item_subject(item)?,
        &payload,
        acl,
    )
    .await
}
