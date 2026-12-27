//! The query contract of `GET /api/v1/notes` and `POST /api/v1/notes:query` (plan D16): the
//! field registry the platform compiler validates against, and the page list service method.

use std::sync::OnceLock;

use sqlx::Row;
use sqlx::postgres::PgRow;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::query::{QueryRequest, SortDir};
use wrapt_db::Tx;
use wrapt_http::ApiError;
use wrapt_http::query::{
    Field, FieldRegistry, FieldType, Lifecycle, QueryResult, RunInputs, RunOptions, RunProject,
    run_in_project,
};
use wrapt_notes_api::{NoteId, NoteSummary, PREFIX, SpaceId};

use crate::SCHEMA;
use crate::service::Service;

/// The columns a list query selects, with the registry's alias.
pub(crate) const SUMMARY_COLUMNS: &str = "n.id, n.number, n.version, n.title, n.icon, \
    n.space_id, n.owner_id, n.created_at, n.updated_at, n.project_id, \
    (n.created_via->>'type' = 'agent') AS created_by_agent, \
    (SELECT p.number FROM notes.note p WHERE p.id = n.parent_id) AS parent_number";

/// The body of a page, searched as an `EXISTS` probe besides its title so both sides can use their
/// trigram index (`note_title_trgm`, `projection_plain_text_trgm`; performance plan PF-11).
const BODY_MATCH: &str =
    "EXISTS (SELECT 1 FROM notes.projection pr WHERE pr.note_id = n.id AND pr.plain_text {ilike})";

fn build() -> FieldRegistry {
    FieldRegistry::builder("notes", "notes.note", "n")
        .id_column("n.id")
        .number_column("n.number")
        .lifecycle(Lifecycle {
            archived_at: Some("n.archived_at"),
            deleted_at: Some("n.deleted_at"),
        })
        // The page itself, so a client can ask for the pages it holds refs of (its Recents). A ref
        // the caller cannot read matches nothing, like an unknown one.
        .field(Field::new(
            "ref",
            FieldType::Ref { prefixes: &["N"] },
            "n.id",
        ))
        .field(Field::new("title", FieldType::Text, "n.title").sortable())
        .field(Field::new("space", FieldType::Text, "n.space_id::text"))
        .field(Field::new("parent", FieldType::Ref { prefixes: &["N"] }, "n.parent_id").nullable())
        .field(Field::new("owner", FieldType::User, "n.owner_id"))
        .field(Field::new("creator", FieldType::User, "n.created_by"))
        .field(Field::new("created_at", FieldType::Instant, "n.created_at").sortable())
        .field(Field::new("updated_at", FieldType::Instant, "n.updated_at").sortable())
        .field(Field::new(
            "created_by_agent",
            FieldType::Bool,
            "(n.created_via->>'type' = 'agent')",
        ))
        .default_sort("updated_at", SortDir::Desc)
        .text_search(&["n.title", BODY_MATCH])
        .linked()
        .build()
        .unwrap_or_else(|e| panic!("the Notes field registry is invalid: {e}"))
}

/// Notes' static query contract, built once.
pub(crate) fn fields() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(build)
}

fn summary(row: &PgRow) -> Result<NoteSummary, sqlx::Error> {
    let number: i64 = row.try_get("number")?;
    let parent: Option<i64> = row.try_get("parent_number")?;
    let key = format!("{PREFIX}-{number}");
    Ok(NoteSummary {
        id: NoteId::from_uuid(row.try_get("id")?),
        reference: key.clone(),
        key,
        version: row.try_get("version")?,
        title: row.try_get("title")?,
        icon: row.try_get("icon")?,
        space_id: SpaceId::from_uuid(row.try_get("space_id")?),
        project: row
            .try_get::<Option<uuid::Uuid>, _>("project_id")?
            .map(|id| wrapt_notes_api::ProjectRef {
                id,
                slug: String::new(),
                name: String::new(),
            }),
        parent: parent.map(|n| format!("{PREFIX}-{n}")),
        owner_id: UserId::from_uuid(row.try_get("owner_id")?),
        created_by_agent: row.try_get("created_by_agent")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

/// The number in a summary's parent key.
fn parent_number(item: &NoteSummary) -> Option<i64> {
    item.parent
        .as_deref()
        .and_then(|key| key.rsplit('-').next()?.parse().ok())
}

impl Service {
    /// Runs a collection query over the live pages the caller can read.
    pub(crate) async fn list_notes(
        &self,
        cx: &Ctx,
        request: QueryRequest,
        project: Option<&str>,
    ) -> Result<QueryResult<NoteSummary>, ApiError> {
        self.enabled(cx).map_err(crate::http::problem)?;
        // `project`: one named project (a member's own, or any for an admin), `all` or absent for
        // every project the predicate lets the caller see. While rows may have no project, the
        // first project also matches them.
        let only = self
            .list_project(cx, project)
            .await
            .map_err(crate::http::problem)?
            .map(|id| (id, id == wrapt_projects_api::DEFAULT_PROJECT_ID));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let mut result = run_in_project(
            &mut tx,
            &self.deps.graph,
            fields(),
            &request,
            &RunInputs {
                principal: cx.principal(),
                me: cx.principal().user_id,
                now: cx.now(),
            },
            RunOptions::default(),
            RunProject {
                term: crate::page_sql::PROJECT_TERM,
                only,
            },
            SUMMARY_COLUMNS,
            summary,
        )
        .await?;
        // A parent the caller cannot read is not named: the parent column
        // is filtered by the caller's Content predicate, in the same transaction.
        let wanted: Vec<i64> = match &result {
            QueryResult::Page(page) => page.items.iter().filter_map(parent_number).collect(),
            QueryResult::Grouped(grouped) => grouped
                .groups
                .iter()
                .flat_map(|g| g.items.iter())
                .filter_map(parent_number)
                .collect(),
        };
        if !wanted.is_empty() {
            let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
                "SELECT p.number FROM notes.note p WHERE p.number = ANY(",
            );
            q.push_bind(wanted).push(") AND ");
            crate::page_sql::visible(&mut q, cx.principal(), "p").map_err(crate::http::problem)?;
            let readable: std::collections::HashSet<i64> = q
                .build_query_scalar()
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| crate::http::problem(crate::service::unavailable(e)))?
                .into_iter()
                .collect();
            let keep = |item: &mut NoteSummary| {
                if parent_number(item).is_some_and(|n| !readable.contains(&n)) {
                    item.parent = None;
                }
            };
            match &mut result {
                QueryResult::Page(page) => page.items.iter_mut().for_each(keep),
                QueryResult::Grouped(grouped) => grouped
                    .groups
                    .iter_mut()
                    .flat_map(|g| g.items.iter_mut())
                    .for_each(keep),
            }
        }
        tx.rollback().await?;
        let items: Vec<&mut NoteSummary> = match &mut result {
            QueryResult::Page(p) => p.items.iter_mut().collect(),
            QueryResult::Grouped(p) => p
                .groups
                .iter_mut()
                .flat_map(|g| g.items.iter_mut())
                .collect(),
        };
        let ids: Vec<uuid::Uuid> = items
            .iter()
            .filter_map(|i| i.project.as_ref().map(|r| r.id))
            .collect();
        let names = self
            .project_names(&ids)
            .await
            .map_err(crate::http::problem)?;
        for item in items {
            if let Some(id) = item.project.as_ref().map(|r| r.id) {
                item.project = names.get(&id).cloned();
            }
        }
        Ok(result)
    }
}
