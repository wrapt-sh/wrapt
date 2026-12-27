//! Root-owned adapter of the relocation service (OV4f, ADR-0125 section 5): the schema, the
//! migrator and the privacy classification of its tables. Later groups add the freeze hooks, the
//! protocol routes and the fenced server modes here.

use wrapt_privacy_api::{Category, CategoryUse, LegalBasis, PrivacyEntry};

use crate::AppBuilder;

/// Registers the service's schema, migrator and privacy entry.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_relocation_api::MODULE, wrapt_relocation::SCHEMA)
        .migrations(wrapt_relocation::migrator_spec());
    // Servers a move creates to run Wrapt (OV4g) are settled by a job that waits for each one.
    app.job_kind_with(crate::relocation::servers::job::job);
    app.schedule(crate::relocation::servers::job::schedule());
    app.privacy_with(|_| {
        PrivacyEntry::new(wrapt_relocation_api::MODULE)
            .category(CategoryUse::new(
                Category::Staff,
                "Record which administrator started a move and which people it concerns",
                LegalBasis::LegitimateInterest,
                &[
                    "relocation.attempt",
                    "relocation.link",
                    "relocation.thread_decision",
                    "relocation.reconnect_done",
                    "relocation.server",
                    "relocation.reverse_wait",
                ],
            ))
            .not_personal(&[
                "relocation.instance",
                "relocation.process",
                "relocation.attempt_event",
                "relocation.receive",
                "relocation.key",
                "relocation.provider_test",
                "relocation.receive_provider_test",
                "relocation.reverse_dial",
            ])
            .no_handler(
                "state of a move: staff user ids only, sealed secrets, no personal data of \
                 other people (ADR-0019, ADR-0125)",
            )
    });
}
