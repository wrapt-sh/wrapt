//! Applies a seed pack (OS7c, ADR-0121 D3): the company's starter metrics, saved insights and
//! dashboards from data files, through the Analytics and Product services.
use std::collections::BTreeMap;

use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::require_admin;
use wrapt_core::principal::ProjectSet;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_db::Tx;
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ProjectDirectory, resolve_project};

use crate::Platform;
use crate::seedpack::{self, SectionReport, pack::Refusal};

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new().routes(routes!(admin_seed_packs_apply));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

/// What to apply: a built-in pack by name, or the files of a pack.
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct ApplyBody {
    /// A built-in pack: `demo`. Exactly one of `builtin` and `files`.
    #[garde(skip)]
    builtin: Option<String>,
    /// The pack's files: `pack.yaml`, `analytics/metrics.yaml`, `product/insights.yaml`,
    /// `product/dashboards.yaml`, `crm/pipelines.yaml` and `crm/fields.yaml` (all but the first
    /// optional), path to text. At most 64 files of
    /// 256 KiB each.
    #[garde(skip)]
    files: Option<BTreeMap<String, String>>,
    /// The project that receives the insights and dashboards (slug or id); the first project
    /// when omitted. Ignored while project isolation is off.
    #[garde(skip)]
    project: Option<String>,
}

/// One section of the report.
#[derive(Serialize, ToSchema)]
struct Section {
    /// `metrics`, `pipelines`, `fields`, `insights` or `dashboards`.
    section: String,
    /// What this apply created (`namespace/slug`, `namespace/name`, the dashboard or pipeline slug, or
    /// `entity/key` of a field).
    created: Vec<String>,
    /// What was already there and was left alone.
    existing: Vec<String>,
    /// Why the section was not applied: its module is not enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<String>,
}

impl From<&SectionReport> for Section {
    fn from(r: &SectionReport) -> Self {
        Self {
            section: r.section.to_owned(),
            created: r.created.clone(),
            existing: r.existing.clone(),
            skipped: r.skipped.clone(),
        }
    }
}

/// The report of an apply.
#[derive(Serialize, ToSchema)]
struct ApplyReport {
    /// The pack's name.
    pack: String,
    /// One entry per file the pack holds, in the order they were applied.
    sections: Vec<Section>,
}

fn refused(refusal: Refusal, errors: Vec<FieldError>) -> ApiError {
    let code = match refusal {
        Refusal::Invalid => ErrorCode::ValidationFailed,
        Refusal::TooLarge => ErrorCode::PayloadTooLarge,
    };
    ApiError::from_code(code).with_errors(errors)
}

fn bad_request(pointer: &str, message: &str) -> ApiError {
    refused(
        Refusal::Invalid,
        vec![FieldError::new(pointer, "invalid_request", message)],
    )
}

/// Applies a seed pack. Admin only.
///
/// Every file is parsed and every reference between the pack's own files (a dashboard card naming
/// a metric or an insight) is checked before the first write, so a malformed pack creates
/// nothing. Checks that only the owning service can make (the registry, owners, a namespace that
/// belongs to another project) cannot run without writing: the apply stops at the first such
/// error (`422`, with the sections done so far in `sections`), and applying again after the fix
/// is safe because nothing existing is changed. There is no all-or-nothing guarantee.
///
/// The apply is idempotent. A metric exists by namespace and slug; a saved insight by project,
/// namespace, kind and name (not archived); a dashboard by project and slug. What exists is left
/// alone and reported, and a dashboard is never edited. A section whose module is not enabled is
/// reported as `skipped`. Metrics are shared by the workspace; insights and dashboards are created
/// in `project`. Request bodies are bounded by the server's body limit as well as by the limits
/// above. Each apply is audited as `seed_pack.applied`.
#[utoipa::path(post, path = "/admin/seed-packs:apply", operation_id = "admin_seed_packs_apply",
    tag = "admin", request_body = ApplyBody,
    responses((status = 200, description = "The pack was applied; the report", body = ApplyReport),
    (status = 400, description = "Invalid request body", body = Problem, content_type = "application/problem+json"),
    (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
    (status = 403, description = "Admin access required", body = Problem, content_type = "application/problem+json"),
    (status = 404, description = "The project does not exist or is not reachable", body = Problem, content_type = "application/problem+json"),
    (status = 413, description = "Too many files or a file over the size limit", body = Problem, content_type = "application/problem+json"),
    (status = 422, description = "A malformed pack, or the first item an owning service refused (`sections` holds what was created before it)", body = Problem, content_type = "application/problem+json")))]
async fn admin_seed_packs_apply(
    State(platform): State<Platform>,
    cx: Ctx,
    Json(body): Json<ApplyBody>,
) -> Result<Json<ApplyReport>, ApiError> {
    require_admin(cx.principal())?;
    let files = match (body.builtin, body.files) {
        (Some(_), Some(_)) => {
            return Err(bad_request(
                "/files",
                "name either `builtin` or `files`, not both",
            ));
        }
        (None, None) => {
            return Err(bad_request(
                "/builtin",
                "name a built-in pack in `builtin` or give the pack's `files`",
            ));
        }
        (Some(name), None) => seedpack::builtin_files(&name).ok_or_else(|| {
            refused(
                Refusal::Invalid,
                vec![FieldError::new(
                    "/builtin",
                    "unknown_pack",
                    format!("the built-in packs are: {}", seedpack::BUILTIN.join(", ")),
                )],
            )
        })?,
        (None, Some(files)) => files,
    };
    let pack = seedpack::parse(&files).map_err(|e| refused(e.refusal, e.errors))?;

    // The target project, as the development seed does: while isolation is off the principal
    // stays unscoped; once it is on, the apply runs narrowed to one project (the named one, or
    // the first project for someone who reaches several).
    let mut project_label = None;
    let workspace_cx: wrapt_core::Ctx = (*cx).clone();
    let apply_cx = if platform.projects.isolation_on() {
        let principal = cx.principal();
        let param = body.project.clone().or_else(|| match &principal.projects {
            ProjectSet::List(ids) if ids.len() == 1 => None,
            ProjectSet::Unscoped => None,
            _ => Some(DEFAULT_PROJECT_ID.to_string()),
        });
        let directory: &dyn ProjectDirectory = &platform.projects;
        // The project is resolved against the module the pack's project-scoped sections need:
        // a CRM-only pack must not be refused because Product Analytics is off there. Each
        // section is still gated on its own module below.
        let module = if pack.insights.is_some() || pack.dashboards.is_some() {
            wrapt_product_api::MODULE
        } else if pack.crm.has_pipelines || pack.crm.has_fields {
            wrapt_crm_api::MODULE
        } else {
            wrapt_product_api::MODULE
        };
        let resolved =
            resolve_project(directory, principal, param.as_deref(), module, true).await?;
        let id = resolved.project.id.as_uuid();
        project_label = Some(resolved.project.slug.clone());
        let narrowed = principal.clone().with_projects(ProjectSet::list([id]));
        wrapt_core::Ctx::builder(cx.actor().clone(), narrowed, platform.clock.clone())
            .request_id(cx.request_id())
            .correlation_id(cx.correlation_id())
            .build()
            .map_err(|_| ApiError::from_code(ErrorCode::Internal))?
    } else {
        // Reads the first project without a lookup: everything lands there while isolation is off.
        (*cx).clone()
    };

    let catalog = crate::modules::analytics::gated(&platform);
    let product = wrapt_product::service(crate::modules::product::deps(&platform));
    let enabled = seedpack::Enabled {
        analytics: platform
            .plugin_gate
            .module_enabled(wrapt_analytics_api::MODULE),
        product: platform
            .plugin_gate
            .module_enabled(wrapt_product_api::MODULE),
        crm: platform.plugin_gate.module_enabled(wrapt_crm_api::MODULE),
    };
    let crm = crate::modules::crm::service(&platform);
    // Applies into one project are serialized across server instances: a transaction-scoped
    // advisory lock on the target, held on its own connection until the apply ends (it is
    // released on rollback or when the connection drops).
    // `statement_timeout` is the API request's (5 s): it bounds the lock-acquisition statement,
    // not how long the held lock lives.
    let mut lock = wrapt_db::begin_bounded(platform.db.pool(), platform.db.statement_timeout())
        .await
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "seedpack.apply:{}",
            project_label.as_deref().unwrap_or("-")
        ))
        .execute(&mut *lock)
        .await
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    let result = seedpack::apply(
        &pack,
        &catalog,
        &product,
        crm.as_ref(),
        enabled,
        &apply_cx,
        &workspace_cx,
    )
    .await;
    drop(lock.rollback().await);
    let (sections, failure) = match result {
        Ok(sections) => (sections, None),
        Err(failure) => (failure.sections.clone(), Some(failure)),
    };

    let counts: serde_json::Map<String, serde_json::Value> = sections
        .iter()
        .map(|s| {
            (
                s.section.to_owned(),
                json!({"created": s.created.len(), "existing": s.existing.len(),
                    "skipped": s.skipped.is_some()}),
            )
        })
        .collect();
    let mut tx = Tx::begin(&platform.db, wrapt_jobs::SCHEMA, &cx).await?;
    super::audit_change(
        &mut tx,
        &cx,
        "seed_pack.applied",
        json!({"pack": pack.name, "project": project_label, "sections": counts,
            "failed": failure.is_some()}),
    )
    .await?;
    tx.commit().await?;

    let report: Vec<Section> = sections.iter().map(Section::from).collect();
    match failure {
        None => Ok(Json(ApplyReport {
            pack: pack.name,
            sections: report,
        })),
        Some(failure) => {
            let mut error = ApiError::from_code(failure.code)
                .with_errors(failure.errors)
                .with_extension("sections", json!(report));
            if !failure.detail.is_empty() {
                error = error.with_detail(failure.detail);
            }
            Err(error)
        }
    }
}
