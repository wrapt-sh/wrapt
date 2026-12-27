//! The identity job's domain events (ADR-0062, ADR-0082): `product.account.created` and
//! `product.account.updated`, emitted inside the identity transaction. The event family is
//! `product` (the segment ADR-0081's consumers subscribe to); the owning schema is analytics.

use sha2::{Digest, Sha256};
use wrapt_analytics_api::events::{
    ACCOUNT_CREATED, ACCOUNT_UPDATED, ACCOUNT_USAGE_SUMMARIZED, ANNOTATION_CREATED,
    AccountCreatedV1, AccountFacts, AccountUpdatedV1, AccountUsageSummarizedV1,
    AnnotationCreatedV1, EVENT_DEFINITION_CREATED, EVENT_DEFINITION_DEPRECATED,
    EVENT_DEFINITION_UPDATED, EventDefinitionCreatedV1, EventDefinitionDeprecatedV1,
    EventDefinitionUpdatedV1, IMPACT_COMPUTED, ImpactComputedV1, TRACKING_HEALTH_DEGRADED,
    TrackingHealthDegradedV1,
};
use wrapt_core::Version;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject};

use crate::SCHEMA;
use crate::service::unavailable;
use wrapt_analytics_api::AnalyticsError;

/// The first segment of the account events.
pub const EVENTS_MODULE: &str = "product";

/// Registers the account events. Pass to `AppBuilder::events`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: EVENTS_MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(ACCOUNT_CREATED).version::<AccountCreatedV1>(1),
            EventSpec::new(ACCOUNT_UPDATED).version::<AccountUpdatedV1>(1),
            EventSpec::new(ACCOUNT_USAGE_SUMMARIZED).version::<AccountUsageSummarizedV1>(1),
            EventSpec::new(ANNOTATION_CREATED).version::<AnnotationCreatedV1>(1),
            EventSpec::new(IMPACT_COMPUTED).version::<ImpactComputedV1>(1),
            EventSpec::new(EVENT_DEFINITION_CREATED).version::<EventDefinitionCreatedV1>(1),
            EventSpec::new(EVENT_DEFINITION_UPDATED).version::<EventDefinitionUpdatedV1>(1),
            EventSpec::new(EVENT_DEFINITION_DEPRECATED).version::<EventDefinitionDeprecatedV1>(1),
            EventSpec::new(TRACKING_HEALTH_DEGRADED).version::<TrackingHealthDegradedV1>(1),
        ],
        describer: None,
    }
}

const MAX_ID: usize = 200;

/// `[A-Za-z0-9_.:-]` kept, anything else `_xx`; long ids are cut and end with a hash.
pub(crate) fn sanitize(id: &str) -> String {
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
        let tag = super::hex(&Sha256::digest(id.as_bytes())[..8]);
        out.truncate(MAX_ID - tag.len() - 1);
        out.push('-');
        out.push_str(&tag);
    }
    out
}

/// The subject of an account event: `product:account:<namespace>:<account>` with a stable id.
pub(crate) fn subject(
    namespace: &str,
    account_id: &str,
    seq: i64,
) -> Result<Subject, AnalyticsError> {
    let key = format!("account:{namespace}:{account_id}");
    let reference = ExternalRef::new(EVENTS_MODULE, &sanitize(&key))
        .map(Ref::External)
        .map_err(unavailable)?;
    let digest = Sha256::digest(format!("{EVENTS_MODULE}:{key}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(Subject {
        reference,
        id: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
        version: Version::try_from(seq).ok(),
    })
}

/// Emits the account event in `tx`.
///
/// # Errors
/// A registry or store failure.
pub(crate) async fn emit_account(
    events: &Events,
    tx: &mut Tx,
    created: bool,
    facts: AccountFacts,
    seq: i64,
) -> Result<(), AnalyticsError> {
    let subject = subject(&facts.namespace, &facts.account_id, seq)?;
    let project = crate::project::namespace_project(tx, &facts.namespace).await?;
    let draft = if created {
        EventDraft::new(
            ACCOUNT_CREATED,
            subject,
            &AccountCreatedV1 { account: facts },
            AclSnapshot::org(),
        )
    } else {
        EventDraft::new(
            ACCOUNT_UPDATED,
            subject,
            &AccountUpdatedV1 { account: facts },
            AclSnapshot::org(),
        )
    }
    .map_err(unavailable)?
    .in_project(project);
    events.emit(tx, draft).await.map_err(unavailable)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_subject_is_stable_and_a_valid_external_reference() {
        let a = subject("acme.example", "acct 1", 3).unwrap();
        let b = subject("acme.example", "acct 1", 9).unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(
            a.reference.to_string(),
            "product:account:acme.example:acct_201"
        );
    }
}
