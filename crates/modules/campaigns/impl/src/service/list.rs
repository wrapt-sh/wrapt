//! Collection reads through the platform query runner. Visibility and lifecycle come from the
//! registry; the service adds no list `WHERE` of its own.

use std::sync::OnceLock;

use wrapt_authz::Action;
use wrapt_campaigns_api::{Campaign, CampaignsError, ListCampaigns};
use wrapt_core::{
    Ctx,
    page::{Group, GroupedPage, Page},
    query::{QueryRequest, SortDir},
};
use wrapt_http::{
    ApiError,
    query::{
        self, Field, FieldRegistry, FieldRegistryBuilder, FieldType, Lifecycle, QueryResult,
        RunInputs, RunOptions,
    },
};

use super::Service;
use super::project::Scope;
use crate::repo::{self, CampaignRow};

const STATUSES: &[&str] = &[
    "draft",
    "planned",
    "live",
    "paused",
    "stopped",
    "completed",
    "measuring",
    "closed",
];
const TYPES: &[&str] = &[
    "thought_leadership",
    "paid_ads",
    "webinar",
    "event",
    "outreach",
    "content",
    "partnership",
    "pr",
    "launch",
    "referral",
    "other",
];
const VISIBILITIES: &[&str] = &["org", "restricted"];

fn registry() -> FieldRegistry {
    let fields = [
        Field::new("name", FieldType::Text, "c.name").sortable(),
        Field::new("slug", FieldType::Text, "c.slug").sortable(),
        Field::new("type", FieldType::Enum(TYPES), "c.type").groupable(),
        Field::new("status", FieldType::Enum(STATUSES), "c.status").groupable(),
        Field::new("owner", FieldType::User, "c.owner_id").groupable(),
        Field::new(
            "team",
            FieldType::TextArray,
            "ARRAY(SELECT m.user_id::text FROM campaigns.campaign_member m WHERE m.campaign_id = c.id)",
        ),
        Field::new(
            "mine",
            FieldType::Bool,
            "(c.owner_id = {me} OR EXISTS(SELECT 1 FROM campaigns.campaign_member m \
             WHERE m.campaign_id = c.id AND m.user_id = {me}))",
        ),
        Field::new("start", FieldType::Date, "c.start_date")
            .nullable()
            .sortable(),
        Field::new("end", FieldType::Date, "c.end_date")
            .nullable()
            .sortable(),
        Field::new("channels", FieldType::TextArray, "c.channels"),
        Field::new("visibility", FieldType::Enum(VISIBILITIES), "c.visibility").groupable(),
        Field::new("launched_at", FieldType::Instant, "c.launched_at")
            .nullable()
            .sortable(),
        Field::new("created_at", FieldType::Instant, "c.created_at").sortable(),
        Field::new("updated_at", FieldType::Instant, "c.updated_at").sortable(),
        // The project (ADR-0112).
        Field::new("project", FieldType::Id, "c.project_id"),
    ];
    fields
        .into_iter()
        .fold(
            FieldRegistry::builder("campaigns", "campaigns.campaign", "c")
                .id_column("c.id")
                .number_column("c.number")
                .lifecycle(Lifecycle {
                    archived_at: Some("c.archived_at"),
                    deleted_at: Some("c.deleted_at"),
                }),
            FieldRegistryBuilder::field,
        )
        .default_sort("updated_at", SortDir::Desc)
        .text_search(&["c.name", "c.slug", "c.audience"])
        .build()
        .unwrap_or_else(|e| panic!("the campaigns registry is invalid: {e}"))
}

/// The campaign registry, initialised once.
pub(crate) fn campaigns() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(registry)
}

impl Service {
    /// Campaigns the viewer can read, as a page or as groups (`group_by=status`).
    pub(crate) async fn list_in(
        &self,
        cx: &Ctx,
        request: QueryRequest,
    ) -> Result<QueryResult<Campaign>, ApiError> {
        self.module_access(cx, Action::Read)
            .map_err(ApiError::from)?;
        let scope = self.collection(cx).await.map_err(ApiError::from)?;
        let base = project_filter(&scope);
        let mut tx = self
            .begin_read(cx)
            .await
            .map_err(|e| ApiError::from(CampaignsError::from(e)))?;
        let inputs = RunInputs {
            principal: cx.principal(),
            me: cx.principal().user_id,
            now: cx.now(),
        };
        let rows = query::run_with(
            &mut tx,
            &self.deps.graph,
            campaigns(),
            &request,
            &inputs,
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            repo::COLUMNS,
            repo::campaign_of,
        )
        .await?;
        let to_api = |e| ApiError::from(CampaignsError::from(e));
        Ok(match rows {
            QueryResult::Page(p) => QueryResult::Page(Page {
                items: self
                    .campaign_views(&mut tx, cx, &p.items)
                    .await
                    .map_err(to_api)?,
                next_cursor: p.next_cursor,
                total: p.total,
                total_capped: p.total_capped,
            }),
            QueryResult::Grouped(g) => {
                // Every group's rows are built in one batch, then split back by group.
                let all: Vec<CampaignRow> = g
                    .groups
                    .iter()
                    .flat_map(|grp| grp.items.iter().cloned())
                    .collect();
                let mut views = self
                    .campaign_views(&mut tx, cx, &all)
                    .await
                    .map_err(to_api)?
                    .into_iter();
                let groups = g
                    .groups
                    .into_iter()
                    .map(|grp| Group {
                        key: grp.key,
                        count: grp.count,
                        items: views.by_ref().take(grp.items.len()).collect(),
                        next_cursor: grp.next_cursor,
                    })
                    .collect();
                QueryResult::Grouped(GroupedPage { groups })
            }
        })
    }
}

/// The base condition that keeps a collection to its project. It depends on the
/// resolved scope alone, not on authorization, so a caller who is a member of two projects and
/// names one sees only that one's rows. `None` when the scope is every project.
fn project_filter(scope: &Scope) -> Option<wrapt_core::query::Filter> {
    use wrapt_core::query::{Condition, Filter, Op, Scalar, Value};
    let cond = |op, value| {
        Some(Filter::Condition(Condition {
            field: "project".to_owned(),
            op,
            value,
        }))
    };
    match scope {
        Scope::Any => None,
        Scope::One(id) => cond(Op::Eq, Value::String(id.to_string())),
        // A caller of no project reads nothing: an empty `in` is not a valid filter.
        Scope::Many(ids) if ids.is_empty() => {
            cond(Op::Eq, Value::String(uuid::Uuid::nil().to_string()))
        }
        Scope::Many(ids) => cond(
            Op::In,
            Value::List(
                ids.iter()
                    .map(|id| Scalar::String(id.to_string()))
                    .collect(),
            ),
        ),
    }
}

/// The error of the query runner as the service's own: only what a caller can act on is kept.
fn query_failure(error: &ApiError) -> CampaignsError {
    use wrapt_core::ErrorCode as C;
    match error.problem().code {
        C::NotFound => CampaignsError::NotFound,
        code @ (C::ProjectRequired | C::ProjectModuleDisabled | C::ProjectArchived) => {
            CampaignsError::Project(code)
        }
        C::Forbidden => CampaignsError::Forbidden,
        C::InvalidQuery | C::ValidationFailed => {
            CampaignsError::Invalid(error.problem().errors.clone())
        }
        C::ServiceUnavailable => CampaignsError::Disabled,
        _ => CampaignsError::Unavailable,
    }
}

impl Service {
    /// The read-only page of readable campaigns for agents: status, `mine` and text filters over
    /// the same registry, query runner and visibility as the REST list.
    pub(crate) async fn list_page_in(
        &self,
        cx: &Ctx,
        input: ListCampaigns,
    ) -> Result<Page<Campaign>, CampaignsError> {
        use wrapt_core::page::{Cursor, Limit};
        use wrapt_core::query::{Condition, Filter, Op, Scalar, Value};
        let project = input.project.clone();
        let mut conditions = Vec::new();
        if !input.status.is_empty() {
            conditions.push(Filter::Condition(Condition {
                field: "status".to_owned(),
                op: Op::In,
                value: Value::List(
                    input
                        .status
                        .iter()
                        .map(|s| Scalar::String(s.as_str().to_owned()))
                        .collect(),
                ),
            }));
        }
        if input.mine {
            conditions.push(Filter::Condition(Condition {
                field: "mine".to_owned(),
                op: Op::Eq,
                value: Value::Bool(true),
            }));
        }
        let mut request = QueryRequest {
            filter: (!conditions.is_empty()).then_some(Filter::And { and: conditions }),
            text: input.text.filter(|t| !t.trim().is_empty()),
            cursor: input.cursor.map(Cursor::new),
            ..QueryRequest::default()
        };
        if let Some(limit) = input.limit {
            request.limit = Limit::new(limit)
                .map_err(|_| super::invalid("/limit", "limit must be 1 to 200"))?;
        }
        match self
            .in_project(project)
            .list_in(cx, request)
            .await
            .map_err(|e| query_failure(&e))?
        {
            QueryResult::Page(page) => Ok(page),
            QueryResult::Grouped(_) => Err(CampaignsError::Unavailable),
        }
    }
}
