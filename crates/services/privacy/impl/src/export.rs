//! The access-export download (plan D12): the assembled document is filtered by the
//! downloading admin's own rights before it leaves the service. A row whose ACL the admin cannot
//! read under `wrapt_authz::decide(Read)`, or whose data class they lack, is withheld and
//! counted per module, store and requirement; never named.

use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, decide, holds_classes};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_core::time::Timestamp;
use wrapt_events::AuditCategory;
use wrapt_graph::{EntityAcl, EntityState};
use wrapt_privacy_api::{
    ExportBundle, ExportDownload, ExportRow, ExportSection, RequestStatus, RowAcl, RowVisibility,
    SubjectKind, Withheld,
};

use crate::audit;
use crate::error::{AdminResult, PrivacyAdminError};
use crate::service::Privacy;
use crate::store::StoreBucket;

/// The stored `export.json`.
#[derive(Debug, Deserialize)]
struct Assembled {
    request_id: Uuid,
    generated_at: Timestamp,
    subject_kind: SubjectKind,
    modules: Vec<ExportBundle>,
}

/// The first requirement of `visibility`, `principals` and `classes` that `principal` does not
/// meet for `module`: `acl` (the entity is not readable) or `dc:<class>`.
fn check(
    principal: &Principal,
    module: &str,
    visibility: Visibility,
    principals: &[Uuid],
    classes: &[DataClass],
) -> Option<String> {
    let base = Resource {
        id: Uuid::nil(),
        module,
        visibility,
        acl_principals: principals,
        data_class: None,
    };
    if decide(principal, Action::Read, &base) != Decision::Allow {
        return Some("acl".to_owned());
    }
    // Every class must be held; the first one that is not is the requirement reported.
    let set: DataClassSet = classes.iter().copied().collect();
    if !holds_classes(principal, set) {
        return classes
            .iter()
            .find(|c| !holds_classes(principal, DataClassSet::from_iter([**c])))
            .map(|c| format!("dc:{}", c.as_str()));
    }
    None
}

/// The first requirement of `acl` that `principal` does not meet for `module`, under the ACL
/// saved at assembly and, for a row with an entity, the entity's current ACL and classes
/// (ADR-0009): an entity that is gone or no longer live is withheld (`acl`); the classes needed
/// are the union of the saved and the current ones.
fn unmet(
    principal: &Principal,
    module: &str,
    acl: &RowAcl,
    current: &HashMap<Uuid, EntityAcl>,
) -> Option<String> {
    let visibility = match acl.visibility {
        RowVisibility::Org => Visibility::Org,
        RowVisibility::Restricted => Visibility::Restricted,
    };
    if let Some(req) = check(
        principal,
        module,
        visibility,
        &acl.principals,
        &acl.data_classes,
    ) {
        return Some(req);
    }
    let id = acl.entity_id?;
    let Some(entity) = current.get(&id) else {
        return Some("acl".to_owned());
    };
    if !matches!(entity.state, EntityState::Active | EntityState::Archived) {
        return Some("acl".to_owned());
    }
    let mut classes = acl.data_classes.clone();
    for class in entity.classes.iter() {
        if !classes.contains(&class) {
            classes.push(class);
        }
    }
    check(
        principal,
        module,
        entity.acl.visibility,
        &entity.acl.principals,
        &classes,
    )
}

/// Filters `modules` for `principal`; returns what remains and what was withheld.
pub(crate) fn filter_bundles(
    principal: &Principal,
    modules: Vec<ExportBundle>,
    current: &HashMap<Uuid, EntityAcl>,
) -> (Vec<ExportBundle>, Vec<Withheld>) {
    let mut counts: BTreeMap<(String, String, String), u64> = BTreeMap::new();
    let mut out = Vec::with_capacity(modules.len());
    for bundle in modules {
        let mut sections = Vec::with_capacity(bundle.sections.len());
        for section in bundle.sections {
            let mut rows: Vec<ExportRow> = Vec::with_capacity(section.rows.len());
            for row in section.rows {
                let requirement = row
                    .acl
                    .as_ref()
                    .and_then(|acl| unmet(principal, &bundle.module, acl, current));
                match requirement {
                    None => rows.push(row),
                    Some(req) => {
                        *counts
                            .entry((bundle.module.clone(), section.store.clone(), req))
                            .or_insert(0) += 1;
                    }
                }
            }
            sections.push(ExportSection {
                store: section.store,
                rows,
            });
        }
        out.push(ExportBundle {
            module: bundle.module,
            sections,
        });
    }
    let withheld = counts
        .into_iter()
        .map(|((module, store, requirement), count)| Withheld {
            module,
            store,
            requirement,
            count,
        })
        .collect();
    (out, withheld)
}

impl Privacy {
    /// Downloads an access export as the calling admin may read it.
    ///
    /// # Errors
    /// [`PrivacyAdminError::StepUpRequired`]; [`PrivacyAdminError::NotFound`];
    /// [`PrivacyAdminError::ExportNotReady`] before the export is assembled;
    /// [`PrivacyAdminError::ExportExpired`] after its 7 days.
    pub async fn export(&self, cx: &Ctx, id: Uuid) -> AdminResult<ExportDownload> {
        self.admin_step_up(cx)?;
        let row = self.load_request(id).await?;
        let Some(key) = row.export_key.clone() else {
            return Err(PrivacyAdminError::ExportNotReady);
        };
        let now = cx.now();
        let expires = row
            .export_expires_at
            .ok_or(PrivacyAdminError::ExportNotReady)?;
        if expires <= now {
            return Err(PrivacyAdminError::ExportExpired);
        }
        if row.status()? != RequestStatus::Completed && row.status()? != RequestStatus::Closed {
            return Err(PrivacyAdminError::ExportNotReady);
        }
        let bytes = self
            .0
            .store
            .get(StoreBucket::Exports, &key)
            .await?
            .ok_or(PrivacyAdminError::ExportExpired)?;
        let assembled: Assembled = serde_json::from_slice(&bytes)?;
        // The rows' entities as they are now, not as they were at assembly (ADR-0009).
        let entity_ids: Vec<Uuid> = assembled
            .modules
            .iter()
            .flat_map(|m| &m.sections)
            .flat_map(|s| &s.rows)
            .filter_map(|r| r.acl.as_ref().and_then(|a| a.entity_id))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut tx = self.begin(cx).await?;
        let current = self.0.graph.entity_acl_any(&mut tx, &entity_ids).await?;
        tx.rollback().await?;
        let (modules, withheld) = filter_bundles(cx.principal(), assembled.modules, &current);
        let rows_returned: usize = modules.iter().map(ExportBundle::row_count).sum();
        let withheld_total: u64 = withheld.iter().map(|w| w.count).sum();
        let mut tx = self.begin(cx).await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::SensitiveRead,
            "privacy.export.download",
            Some(id),
            json!({
                "request_id": id.to_string(),
                "rows": rows_returned,
                "withheld": withheld_total,
            }),
        )
        .await?;
        tx.commit().await?;
        Ok(ExportDownload {
            request_id: assembled.request_id,
            generated_at: assembled.generated_at,
            subject_kind: assembled.subject_kind,
            modules,
            withheld,
        })
    }
}
