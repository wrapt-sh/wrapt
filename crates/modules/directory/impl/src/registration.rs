//! What the Directory registers with the platform's graph and events (ADR-0126 sections 12 and
//! 15, plan DR5b): the `P` and `C` prefixes, and the `directory.*` event types.

use wrapt_core::refs::Prefix;
use wrapt_directory_api::{
    EntityCreatedV1, EntityErasedV1, EntityMergedV1, EntityUnmergedV1, EntityUpdatedV1,
    IdentifierAssertedV1, IdentifierRetractedV1, MODULE, RelationAssertedV1, RelationRetractedV1,
};
use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_graph::{ModuleGraph, PrefixSpec};

use crate::SCHEMA;

/// The person key prefix, `P-1`.
pub(crate) const PERSON_PREFIX: Prefix = Prefix::new("P");
/// The organization key prefix, `C-1` (the prefix and routes keep the name they had as the CRM's
/// companies).
pub(crate) const ORGANIZATION_PREFIX: Prefix = Prefix::new("C");

/// The graph registration of the Directory: it owns the person and company prefixes since release
/// R2 (DR5b). Entity types, routes and detection are exactly what the CRM registered before, so
/// chips, links and search results do not change; `previous_owner` names the CRM, the owner of
/// both prefixes until the flip, so the release accepts databases and rows of either owner
/// (ADR-0126 section 15). The link kinds (`works_at`, `deal_of`) stay the CRM's.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[
            PrefixSpec {
                prefix: ORGANIZATION_PREFIX,
                module: MODULE,
                entity_type: "company",
                children: &[],
                autodetect: false,
                route: "/crm/companies/{key}",
                previous_owner: Some("crm"),
            },
            PrefixSpec {
                prefix: PERSON_PREFIX,
                module: MODULE,
                entity_type: "person",
                children: &[],
                autodetect: false,
                route: "/crm/people/{key}",
                previous_owner: Some("crm"),
            },
        ],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The Directory's events, all at version one. None is an activity entry (a feed shows the
/// plugins' own events), and none carries a value (see the payload types).
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("directory.person.created").version::<EntityCreatedV1>(1),
            EventSpec::new("directory.person.updated").version::<EntityUpdatedV1>(1),
            EventSpec::new("directory.person.merged").version::<EntityMergedV1>(1),
            EventSpec::new("directory.person.unmerged").version::<EntityUnmergedV1>(1),
            EventSpec::new("directory.person.erased").version::<EntityErasedV1>(1),
            EventSpec::new("directory.organization.created").version::<EntityCreatedV1>(1),
            EventSpec::new("directory.organization.updated").version::<EntityUpdatedV1>(1),
            EventSpec::new("directory.organization.merged").version::<EntityMergedV1>(1),
            EventSpec::new("directory.organization.unmerged").version::<EntityUnmergedV1>(1),
            EventSpec::new("directory.organization.erased").version::<EntityErasedV1>(1),
            EventSpec::new("directory.account.created").version::<EntityCreatedV1>(1),
            EventSpec::new("directory.account.updated").version::<EntityUpdatedV1>(1),
            EventSpec::new("directory.account.merged").version::<EntityMergedV1>(1),
            EventSpec::new("directory.account.erased").version::<EntityErasedV1>(1),
            EventSpec::new("directory.identifier.asserted").version::<IdentifierAssertedV1>(1),
            EventSpec::new("directory.identifier.retracted").version::<IdentifierRetractedV1>(1),
            EventSpec::new("directory.relation.asserted").version::<RelationAssertedV1>(1),
            EventSpec::new("directory.relation.retracted").version::<RelationRetractedV1>(1),
        ],
        describer: None,
    }
}
