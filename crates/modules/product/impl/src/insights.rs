//! Saved insights (plan DT6 D9): a named C3 ad hoc query. The query must parse as an `AdHocQuery`
//! of the insight's kind; the kind never changes.

use sqlx::Row;
use sqlx::postgres::PgConnection;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_product_api::{
    CreateInsight, InsightKind, InsightList, ListInsights, ProductError, SavedInsight,
    UpdateInsight,
};

use crate::project::Term;
use crate::service::{Service, check_version, invalid, unavailable};
use crate::validate::{self, Errors};

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, kind, query, namespace, owner_id, version, created_at, created_by, \
             updated_at, updated_by, archived_at, project_id FROM product.saved_insight ",
            $tail
        )
    };
}

fn insight_from_row(row: &sqlx::postgres::PgRow) -> Result<SavedInsight, ProductError> {
    let kind: String = row.try_get("kind").map_err(unavailable)?;
    Ok(SavedInsight {
        id: row.try_get("id").map_err(unavailable)?,
        name: row.try_get("name").map_err(unavailable)?,
        kind: InsightKind::parse(&kind).ok_or(ProductError::Internal)?,
        query: row.try_get("query").map_err(unavailable)?,
        namespace: row.try_get("namespace").map_err(unavailable)?,
        project: None,
        project_id: row.try_get("project_id").map_err(unavailable)?,
        owner_id: row.try_get("owner_id").map_err(unavailable)?,
        version: row.try_get("version").map_err(unavailable)?,
        created_at: row.try_get("created_at").map_err(unavailable)?,
        created_by: row.try_get("created_by").map_err(unavailable)?,
        updated_at: row.try_get("updated_at").map_err(unavailable)?,
        updated_by: row.try_get("updated_by").map_err(unavailable)?,
        archived_at: row.try_get("archived_at").map_err(unavailable)?,
    })
}

async fn load(conn: &mut PgConnection, id: Uuid, lock: bool) -> Result<SavedInsight, ProductError> {
    let sql = if lock {
        select!("WHERE id = $1 FOR UPDATE")
    } else {
        select!("WHERE id = $1")
    };
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(unavailable)?
        .ok_or(ProductError::NotFound)?;
    insight_from_row(&row)
}

/// The SQL of the insight list for `term`: for [`Term::Legacy`] exactly the text of the list
/// before projects (golden test).
pub(crate) fn list_sql(term: &Term) -> String {
    match term.clause("project_id", 3) {
        None => select!(
            "WHERE (archived_at IS NOT NULL) = $1 AND ($2::text IS NULL OR kind = $2) \
             ORDER BY name, id"
        )
        .to_owned(),
        Some(clause) => format!(
            "{}WHERE (archived_at IS NOT NULL) = $1 AND ($2::text IS NULL OR kind = $2) \
             AND {clause} ORDER BY name, id",
            select!("")
        ),
    }
}

impl Service {
    pub(crate) async fn list_insights_impl(
        &self,
        cx: &Ctx,
        filter: ListInsights,
        project: Option<&str>,
    ) -> Result<InsightList, ProductError> {
        self.gate(cx, Action::Read)?;
        let term = self.resolve_read(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let rows = match term.clause("project_id", 3) {
            None => {
                sqlx::query(select!(
                    "WHERE (archived_at IS NOT NULL) = $1 AND ($2::text IS NULL OR kind = $2) \
                     ORDER BY name, id"
                ))
                .bind(filter.archived)
                .bind(filter.kind.map(InsightKind::as_str))
                .fetch_all(&mut *tx)
                .await
            }
            Some(_) => {
                sqlx::query(sqlx::AssertSqlSafe(list_sql(&term)))
                    .bind(filter.archived)
                    .bind(filter.kind.map(InsightKind::as_str))
                    .bind(term.ids())
                    .fetch_all(&mut *tx)
                    .await
            }
        }
        .map_err(unavailable)?;
        drop(tx);
        let mut items = rows
            .iter()
            .map(insight_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        self.attach(cx, &mut items, |i| i.project_id, |i, p| i.project = p)
            .await?;
        Ok(InsightList { items })
    }

    pub(crate) async fn get_insight_impl(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<SavedInsight, ProductError> {
        self.gate(cx, Action::Read)?;
        let mut tx = self.begin(cx).await?;
        let mut insight = load(&mut tx, id, false).await?;
        drop(tx);
        Self::check_visible(cx, insight.project_id)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut insight),
            |i| i.project_id,
            |i, p| i.project = p,
        )
        .await?;
        Ok(insight)
    }

    pub(crate) async fn create_insight_impl(
        &self,
        cx: &Ctx,
        body: CreateInsight,
        project: Option<&str>,
    ) -> Result<SavedInsight, ProductError> {
        self.gate(cx, Action::Write)?;
        let mut e = Errors::default();
        validate::name(&mut e, &body.name);
        validate::namespace(&mut e, &body.namespace);
        validate::query(&mut e, body.kind, &body.query);
        e.finish().map_err(invalid)?;
        let project_id = self
            .resolve_write(cx, project)
            .await?
            .map(|r| r.project.id.as_uuid());
        self.authorize_in_project(cx, Action::Write, project_id)
            .await?;
        self.check_namespace(cx, "/namespace", &body.namespace, project_id)
            .await?;
        let id = Uuid::now_v7();
        let user = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, \
             version, created_at, updated_at, created_by, updated_by, project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, 1, $7, $7, $6, $6, $8)",
        )
        .bind(id)
        .bind(&body.name)
        .bind(body.kind.as_str())
        .bind(&body.query)
        .bind(&body.namespace)
        .bind(user)
        .bind(now)
        .bind(project_id.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut made = load(&mut tx, id, false).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut made),
            |i| i.project_id,
            |i, p| i.project = p,
        )
        .await?;
        Ok(made)
    }

    pub(crate) async fn update_insight_impl(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: UpdateInsight,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError> {
        self.gate(cx, Action::Write)?;
        let mut tx = self.begin_write(cx).await?;
        let current = load(&mut tx, id, true).await?;
        self.authorize_in_project(cx, Action::Write, current.project_id)
            .await?;
        self.owner_or_admin(cx, current.owner_id)?;
        let mut e = Errors::default();
        if patch.kind.is_some_and(|k| k != current.kind) {
            e.add("/kind", "immutable", "the kind of an insight never changes");
        }
        if let Some(v) = &patch.name {
            validate::name(&mut e, v);
        }
        if let Some(v) = &patch.namespace {
            validate::namespace(&mut e, v);
        }
        if let Some(q) = &patch.query {
            validate::query(&mut e, current.kind, q);
        }
        e.finish().map_err(invalid)?;
        check_version(expected, current.version)?;
        if current.archived_at.is_some() {
            return Err(ProductError::Conflict("archived".to_owned()));
        }
        if let Some(namespace) = &patch.namespace {
            self.check_namespace(cx, "/namespace", namespace, current.project_id)
                .await?;
        }
        sqlx::query(
            "UPDATE product.saved_insight SET name = $2, query = $3, namespace = $4, \
             version = $5, updated_at = $6, updated_by = $7 WHERE id = $1",
        )
        .bind(id)
        .bind(patch.name.unwrap_or(current.name))
        .bind(patch.query.unwrap_or(current.query))
        .bind(patch.namespace.unwrap_or(current.namespace))
        .bind(current.version.next().ok_or(ProductError::Internal)?)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut made = load(&mut tx, id, false).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut made),
            |i| i.project_id,
            |i, p| i.project = p,
        )
        .await?;
        Ok(made)
    }

    pub(crate) async fn archive_insight_impl(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<SavedInsight, ProductError> {
        self.gate(cx, Action::Write)?;
        let mut tx = self.begin_write(cx).await?;
        let current = load(&mut tx, id, true).await?;
        self.authorize_in_project(cx, Action::Write, current.project_id)
            .await?;
        self.owner_or_admin(cx, current.owner_id)?;
        if current.archived_at.is_some() {
            return Ok(current);
        }
        check_version(expected, current.version)?;
        let now: Timestamp = cx.now();
        sqlx::query(
            "UPDATE product.saved_insight SET archived_at = $2, version = $3, updated_at = $2, \
             updated_by = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(current.version.next().ok_or(ProductError::Internal)?)
        .bind(cx.actor().user_id().as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let mut made = load(&mut tx, id, false).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut made),
            |i| i.project_id,
            |i, p| i.project = p,
        )
        .await?;
        Ok(made)
    }
}
