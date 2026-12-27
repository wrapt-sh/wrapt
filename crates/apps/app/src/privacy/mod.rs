//! The C15 handlers of the platform stores (ADR-0019, SV7 G4), built in the composition root.
//!
//! Platform crates cannot depend on `wrapt-privacy-api` (ADR-0002 layering), so identity,
//! events (with audit), graph, jobs and http expose plain functions in a `privacy` module and
//! this directory wraps them into [`PrivacyHandler`]s and registers one entry per store with
//! [`AppBuilder::privacy_with`], plus the identity [`SubjectResolver`] and the entries that have no
//! handler (settings, ops, the test fixtures).

use std::sync::Arc;

use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::privacy::{Done, DoneKind, ExportedSection, Found, PrivacyFailure};
use wrapt_privacy_api::{
    EraseAction, EraseReport, ExportBundle, ExportRow, ExportSection, Finding, PrivacyCtx,
    PrivacyError, Redactor, RowAcl, RowVisibility, SubjectIdentifiers,
};

use crate::AppBuilder;

mod api;
mod audit;
mod events;
mod graph;
mod identity;
mod jobs;
mod resolver;
mod static_entries;

/// Registers every platform entry and the identity resolver.
pub(crate) fn register(app: &mut AppBuilder) {
    app.privacy_with(|p| {
        identity::entry(Arc::new(identity::IdentityPrivacy::new(p.identity.clone())))
    });
    app.privacy_with(|p| {
        audit::entry(Arc::new(audit::AuditPrivacy::new(
            p.db.clone(),
            p.ddl.clone(),
        )))
    });
    app.privacy_with(|p| events::entry(Arc::new(events::EventsPrivacy::new(p.db.clone()))));
    app.privacy_with(|p| graph::entry(Arc::new(graph::GraphPrivacy::new(p.db.clone()))));
    app.privacy_with(|p| jobs::entry(Arc::new(jobs::JobsPrivacy::new(p.db.clone()))));
    app.privacy_with(|p| api::entry(Arc::new(api::ApiPrivacy::new(p.db.clone()))));
    static_entries::register(app);
    app.privacy_resolver_with(|p| Arc::new(resolver::IdentityResolver::new(p.identity.clone())));
}

/// Handlers act for the system only.
fn authorize(cx: &PrivacyCtx) -> Result<(), PrivacyError> {
    if cx.ctx.principal().is_system() {
        Ok(())
    } else {
        Err(PrivacyError::Forbidden)
    }
}

fn failure(e: PrivacyFailure) -> PrivacyError {
    match e {
        PrivacyFailure::Invalid(m) => PrivacyError::Invalid(m),
        PrivacyFailure::Unavailable(m) => PrivacyError::Unavailable(m),
    }
}

fn findings(found: Vec<Found>) -> Vec<Finding> {
    found
        .into_iter()
        .filter(|f| f.count > 0)
        .map(|f| Finding {
            store: f.store.to_owned(),
            relation: f.relation.to_owned(),
            count: f.count,
        })
        .collect()
}

fn bundle(module: &str, sections: Vec<ExportedSection>) -> ExportBundle {
    let mut out = ExportBundle::new(module);
    for section in sections.into_iter().filter(|s| !s.rows.is_empty()) {
        out.sections.push(ExportSection {
            store: section.store.to_owned(),
            rows: section
                .rows
                .into_iter()
                .map(|row| ExportRow {
                    acl: row.access.map(|a| RowAcl {
                        visibility: if a.restricted {
                            RowVisibility::Restricted
                        } else {
                            RowVisibility::Org
                        },
                        principals: a.principals,
                        // The primary class and the rest of the entity's set, once each.
                        data_classes: a
                            .data_class
                            .iter()
                            .chain(&a.data_classes)
                            .filter_map(|c| c.parse::<DataClass>().ok())
                            .collect::<DataClassSet>()
                            .iter()
                            .collect(),
                        entity_id: a.entity_id,
                    }),
                    data: row.data,
                })
                .collect(),
        });
    }
    out
}

fn add_done(report: &mut EraseReport, done: Vec<Done>) {
    for d in done {
        let action = match d.kind {
            DoneKind::Deleted => EraseAction::Deleted,
            DoneKind::Pseudonymized => EraseAction::Pseudonymized,
            DoneKind::Redacted => EraseAction::Redacted,
        };
        report.add(d.store, action, d.count);
    }
}

/// The subject's identifiers as redaction needles: the redactor and the `ILIKE` patterns that
/// select candidate rows.
struct Needles {
    redactor: Redactor,
    patterns: Vec<String>,
}

impl Needles {
    fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let redactor = Redactor::new(&s.normalized())?;
        let patterns = redactor.like_patterns();
        Ok(Self { redactor, patterns })
    }

    fn text(&self, s: &str) -> Option<String> {
        self.redactor.redact(s)
    }

    fn json(&self, v: &mut serde_json::Value) -> bool {
        self.redactor.redact_json(v)
    }
}
