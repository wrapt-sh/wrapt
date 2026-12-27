//! Dashboards (plan DT6 D9): create, list, read, patch (cards included) and archive, with the
//! graph entity `dashboard:<slug>` kept in step with the name and the archive state.

use std::collections::HashMap;

use sqlx::Row;
use sqlx::postgres::PgConnection;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};
use wrapt_product_api::{
    CreateDashboard, Dashboard, DashboardCard, DashboardList, MAX_CARDS, ProductError,
    UpdateDashboard,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::graph;
use crate::project::Term;
use crate::service::{Service, check_version, invalid, invalid_at, unavailable, write_error};
use crate::validate::{self, Errors};

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT id, slug, name, description, notes_md, namespace, owner_id, version, \
             created_at, created_by, updated_at, updated_by, archived_at, project_id \
             FROM product.dashboard ",
            $tail
        )
    };
}

fn dashboard_from_row(
    row: &sqlx::postgres::PgRow,
    cards: Vec<DashboardCard>,
) -> Result<Dashboard, ProductError> {
    Ok(Dashboard {
        slug: row.try_get("slug").map_err(unavailable)?,
        name: row.try_get("name").map_err(unavailable)?,
        description: row.try_get("description").map_err(unavailable)?,
        notes_md: row.try_get("notes_md").map_err(unavailable)?,
        namespace: row.try_get("namespace").map_err(unavailable)?,
        project: None,
        project_id: row.try_get("project_id").map_err(unavailable)?,
        owner_id: row.try_get("owner_id").map_err(unavailable)?,
        cards,
        version: row.try_get("version").map_err(unavailable)?,
        created_at: row.try_get("created_at").map_err(unavailable)?,
        created_by: row.try_get("created_by").map_err(unavailable)?,
        updated_at: row.try_get("updated_at").map_err(unavailable)?,
        updated_by: row.try_get("updated_by").map_err(unavailable)?,
        archived_at: row.try_get("archived_at").map_err(unavailable)?,
    })
}

fn card_from_row(r: &sqlx::postgres::PgRow) -> Result<DashboardCard, ProductError> {
    let kind: String = r.try_get("kind").map_err(unavailable)?;
    match kind.as_str() {
        "metric" => Ok(DashboardCard::Metric {
            metric_key: r.try_get("metric_key").map_err(unavailable)?,
        }),
        "insight" => Ok(DashboardCard::Insight {
            insight_id: r.try_get("insight_id").map_err(unavailable)?,
        }),
        _ => Err(ProductError::Internal),
    }
}

async fn load_cards(conn: &mut PgConnection, id: Uuid) -> Result<Vec<DashboardCard>, ProductError> {
    let rows = sqlx::query(
        "SELECT kind, metric_key, insight_id FROM product.dashboard_card \
         WHERE dashboard_id = $1 ORDER BY position",
    )
    .bind(id)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?;
    rows.iter().map(card_from_row).collect()
}

/// The cards of several dashboards in one statement, each dashboard's cards in position order;
/// a dashboard with no cards maps to an empty list.
async fn load_cards_many(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<DashboardCard>>, ProductError> {
    let rows = sqlx::query(
        "SELECT dashboard_id, kind, metric_key, insight_id FROM product.dashboard_card \
         WHERE dashboard_id = ANY($1) ORDER BY dashboard_id, position",
    )
    .bind(ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?;
    let mut cards: HashMap<Uuid, Vec<DashboardCard>> =
        ids.iter().map(|id| (*id, Vec::new())).collect();
    for r in &rows {
        let id: Uuid = r.try_get("dashboard_id").map_err(unavailable)?;
        cards.entry(id).or_default().push(card_from_row(r)?);
    }
    Ok(cards)
}

/// The dashboards of `rows` with their cards.
async fn dashboards_with_cards(
    conn: &mut PgConnection,
    rows: &[sqlx::postgres::PgRow],
) -> Result<Vec<Dashboard>, ProductError> {
    let ids = rows
        .iter()
        .map(|row| row.try_get("id").map_err(unavailable))
        .collect::<Result<Vec<Uuid>, _>>()?;
    let mut cards = load_cards_many(conn, &ids).await?;
    rows.iter()
        .zip(&ids)
        .map(|(row, id)| dashboard_from_row(row, cards.remove(id).unwrap_or_default()))
        .collect()
}

/// Loads a dashboard and its cards by slug.
/// The SQL of the dashboard list for `term`: for [`Term::Legacy`] exactly the text of the list
/// before projects (golden test).
pub(crate) fn list_sql(term: &Term) -> String {
    match term.clause("project_id", 2) {
        None => select!("WHERE (archived_at IS NOT NULL) = $1 ORDER BY name, slug").to_owned(),
        Some(clause) => format!(
            "{}WHERE (archived_at IS NOT NULL) = $1 AND {clause} ORDER BY name, slug",
            select!("")
        ),
    }
}

pub(crate) async fn load(
    conn: &mut PgConnection,
    slug: &str,
) -> Result<(Uuid, Dashboard), ProductError> {
    let row = sqlx::query(select!("WHERE slug = $1"))
        .bind(slug)
        .fetch_optional(&mut *conn)
        .await
        .map_err(unavailable)?
        .ok_or(ProductError::NotFound)?;
    let id: Uuid = row.try_get("id").map_err(unavailable)?;
    let cards = load_cards(conn, id).await?;
    Ok((id, dashboard_from_row(&row, cards)?))
}

async fn replace_cards(
    conn: &mut PgConnection,
    id: Uuid,
    cards: &[DashboardCard],
) -> Result<(), ProductError> {
    sqlx::query("DELETE FROM product.dashboard_card WHERE dashboard_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    for (i, card) in cards.iter().enumerate() {
        let (kind, metric_key, insight_id) = match card {
            DashboardCard::Metric { metric_key } => ("metric", Some(metric_key.as_str()), None),
            DashboardCard::Insight { insight_id } => ("insight", None, Some(*insight_id)),
        };
        sqlx::query(
            "INSERT INTO product.dashboard_card (dashboard_id, position, kind, metric_key, \
             insight_id) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(i32::try_from(i).map_err(unavailable)?)
        .bind(kind)
        .bind(metric_key)
        .bind(insight_id)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

impl Service {
    /// Checks the cards: at most 24, every metric key in the caller's catalog view, every insight
    /// existing and not archived. The insight rows are read `FOR SHARE`, so a concurrent archive
    /// of one waits for this transaction.
    async fn check_cards(
        &self,
        cx: &Ctx,
        conn: &mut PgConnection,
        cards: &[DashboardCard],
        project: Option<Uuid>,
    ) -> Result<(), ProductError> {
        if cards.len() > MAX_CARDS {
            return Err(invalid_at(
                "/cards",
                "too_many",
                "a dashboard has at most 24 cards",
            ));
        }
        let mut errors: Vec<FieldError> = Vec::new();
        for (i, card) in cards.iter().enumerate() {
            match card {
                DashboardCard::Metric { metric_key } => {
                    let at = format!("/cards/{i}/metric_key");
                    if !validate::is_metric_key(metric_key) {
                        errors.push(FieldError::new(
                            &at,
                            "invalid_metric_key",
                            "a metric key looks like MET-12",
                        ));
                        continue;
                    }
                    match self.deps.catalog.get(cx, metric_key).await {
                        Ok(_) => {}
                        Err(AnalyticsError::NotFound | AnalyticsError::Forbidden) => {
                            errors.push(FieldError::new(
                                &at,
                                "not_found",
                                "no such metric in the catalog",
                            ));
                        }
                        Err(AnalyticsError::Disabled) => {
                            return Err(ProductError::AnalyticsUnavailable);
                        }
                        Err(other) => return Err(unavailable(other)),
                    }
                }
                DashboardCard::Insight { insight_id } => {
                    let at = format!("/cards/{i}/insight_id");
                    let row: Option<(Option<Timestamp>, Option<Uuid>)> = sqlx::query_as(
                        "SELECT archived_at, project_id FROM product.saved_insight \
                         WHERE id = $1 FOR SHARE",
                    )
                    .bind(insight_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(unavailable)?;
                    // A card is an insight of the dashboard's own project; one of another
                    // project is not confirmed.
                    let row = row.filter(|(_, p)| {
                        !Self::scoped(cx)
                            || p.unwrap_or(DEFAULT_PROJECT_ID)
                                == project.unwrap_or(DEFAULT_PROJECT_ID)
                    });
                    match row {
                        None => errors.push(FieldError::new(&at, "not_found", "no such insight")),
                        Some((Some(_), _)) => {
                            errors.push(FieldError::new(
                                &at,
                                "archived",
                                "the insight is archived",
                            ));
                        }
                        Some((None, _)) => {}
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(invalid(errors))
        }
    }

    pub(crate) async fn list_dashboards_impl(
        &self,
        cx: &Ctx,
        archived: bool,
        project: Option<&str>,
    ) -> Result<DashboardList, ProductError> {
        self.gate(cx, Action::Read)?;
        let term = self.resolve_read(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let rows = match term.clause("project_id", 2) {
            None => {
                sqlx::query(select!(
                    "WHERE (archived_at IS NOT NULL) = $1 ORDER BY name, slug"
                ))
                .bind(archived)
                .fetch_all(&mut *tx)
                .await
            }
            Some(_) => {
                sqlx::query(sqlx::AssertSqlSafe(list_sql(&term)))
                    .bind(archived)
                    .bind(term.ids())
                    .fetch_all(&mut *tx)
                    .await
            }
        }
        .map_err(unavailable)?;
        let mut items = dashboards_with_cards(&mut tx, &rows).await?;
        drop(tx);
        self.attach(cx, &mut items, |d| d.project_id, |d, p| d.project = p)
            .await?;
        Ok(DashboardList {
            items,
            default_slug: self.deps.settings.get(&crate::settings::DEFAULT_DASHBOARD),
        })
    }

    pub(crate) async fn get_dashboard_impl(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<Dashboard, ProductError> {
        self.gate(cx, Action::Read)?;
        let mut tx = self.begin(cx).await?;
        let (_, mut dashboard) = load(&mut tx, slug).await?;
        drop(tx);
        Self::check_visible(cx, dashboard.project_id)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dashboard),
            |d| d.project_id,
            |d, p| d.project = p,
        )
        .await?;
        Ok(dashboard)
    }

    pub(crate) async fn create_dashboard_impl(
        &self,
        cx: &Ctx,
        body: CreateDashboard,
        project: Option<&str>,
    ) -> Result<Dashboard, ProductError> {
        self.gate(cx, Action::Write)?;
        let slug = body
            .slug
            .clone()
            .unwrap_or_else(|| validate::slugify(&body.name));
        let mut e = Errors::default();
        validate::name(&mut e, &body.name);
        validate::slug(&mut e, &slug);
        validate::description(&mut e, &body.description);
        validate::notes(&mut e, &body.notes_md);
        validate::namespace(&mut e, &body.namespace);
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
        let now = cx.now();
        let user = cx.actor().user_id().as_uuid();
        let mut tx = self.begin_write(cx).await?;
        self.check_cards(cx, &mut tx, &body.cards, project_id)
            .await?;
        sqlx::query(
            "INSERT INTO product.dashboard (id, slug, name, description, notes_md, namespace, \
             owner_id, version, created_at, updated_at, created_by, updated_by, project_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8, $8, $7, $7, $9)",
        )
        .bind(id)
        .bind(&slug)
        .bind(&body.name)
        .bind(&body.description)
        .bind(&body.notes_md)
        .bind(&body.namespace)
        .bind(user)
        .bind(now)
        .bind(project_id.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID))
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        replace_cards(&mut tx, id, &body.cards).await?;
        graph::register(&self.deps.graph, &mut tx, id, &slug, &body.name, project_id).await?;
        let (_, mut dashboard) = load(&mut tx, &slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dashboard),
            |d| d.project_id,
            |d, p| d.project = p,
        )
        .await?;
        Ok(dashboard)
    }

    pub(crate) async fn update_dashboard_impl(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: UpdateDashboard,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError> {
        self.gate(cx, Action::Write)?;
        let mut e = Errors::default();
        if patch.slug.is_some() {
            e.add("/slug", "immutable", "the slug never changes");
        }
        if let Some(v) = &patch.name {
            validate::name(&mut e, v);
        }
        if let Some(v) = &patch.description {
            validate::description(&mut e, v);
        }
        if let Some(v) = &patch.notes_md {
            validate::notes(&mut e, v);
        }
        if let Some(v) = &patch.namespace {
            validate::namespace(&mut e, v);
        }
        e.finish().map_err(invalid)?;
        let mut tx = self.begin_write(cx).await?;
        let locked: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM product.dashboard WHERE slug = $1 FOR UPDATE")
                .bind(slug)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        locked.ok_or(ProductError::NotFound)?;
        let (id, current) = load(&mut tx, slug).await?;
        self.authorize_in_project(cx, Action::Write, current.project_id)
            .await?;
        self.owner_or_admin(cx, current.owner_id)?;
        check_version(expected, current.version)?;
        if current.archived_at.is_some() {
            return Err(ProductError::Conflict("archived".to_owned()));
        }
        if let Some(namespace) = &patch.namespace {
            self.check_namespace(cx, "/namespace", namespace, current.project_id)
                .await?;
        }
        if let Some(cards) = &patch.cards {
            self.check_cards(cx, &mut tx, cards, current.project_id)
                .await?;
            replace_cards(&mut tx, id, cards).await?;
        }
        let name = patch.name.unwrap_or(current.name.clone());
        sqlx::query(
            "UPDATE product.dashboard SET name = $2, description = $3, notes_md = $4, \
             namespace = $5, version = $6, updated_at = $7, updated_by = $8 WHERE id = $1",
        )
        .bind(id)
        .bind(&name)
        .bind(patch.description.unwrap_or(current.description))
        .bind(patch.notes_md.unwrap_or(current.notes_md))
        .bind(patch.namespace.unwrap_or(current.namespace))
        .bind(current.version.next().ok_or(ProductError::Internal)?)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        if name != current.name {
            graph::rename(&self.deps.graph, &mut tx, id, &name).await?;
        }
        let (_, mut dashboard) = load(&mut tx, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dashboard),
            |d| d.project_id,
            |d, p| d.project = p,
        )
        .await?;
        Ok(dashboard)
    }

    pub(crate) async fn archive_dashboard_impl(
        &self,
        cx: &Ctx,
        slug: &str,
        expected: Option<Version>,
    ) -> Result<Dashboard, ProductError> {
        self.gate(cx, Action::Write)?;
        let mut tx = self.begin_write(cx).await?;
        let locked: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM product.dashboard WHERE slug = $1 FOR UPDATE")
                .bind(slug)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        locked.ok_or(ProductError::NotFound)?;
        let (id, current) = load(&mut tx, slug).await?;
        self.authorize_in_project(cx, Action::Write, current.project_id)
            .await?;
        self.owner_or_admin(cx, current.owner_id)?;
        if current.archived_at.is_some() {
            return Ok(current);
        }
        check_version(expected, current.version)?;
        let now = cx.now();
        sqlx::query(
            "UPDATE product.dashboard SET archived_at = $2, version = $3, updated_at = $2, \
             updated_by = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(current.version.next().ok_or(ProductError::Internal)?)
        .bind(cx.actor().user_id().as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        graph::archive(&self.deps.graph, &mut tx, id).await?;
        let (_, mut dashboard) = load(&mut tx, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dashboard),
            |d| d.project_id,
            |d, p| d.project = p,
        )
        .await?;
        Ok(dashboard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_testkit::TestDb;
    use wrapt_testkit::statements::capture;

    const USER: &str = "00000000-0000-7000-8000-000000000001";
    const PROJECT: &str = "01930000-0000-7000-8000-00000000de01";

    fn uid(kind: u32, n: u32) -> Uuid {
        Uuid::parse_str(&format!("01a16ac7-{kind:04}-7000-8000-{n:012}")).unwrap()
    }

    /// `n` dashboards: the first and every 7th archived, the second and every 5th with no cards, the rest with 1 to 5 cards
    /// alternating metric and insight.
    async fn seed(pool: &sqlx::PgPool, n: u32) {
        sqlx::query(
            "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, \
             created_at, updated_at, created_by, updated_by, project_id) \
             VALUES ($1, 'Funnel', 'funnel', '{}', 'toucan', $2::uuid, now(), now(), $2::uuid, \
             $2::uuid, $3::uuid)",
        )
        .bind(uid(1, 1))
        .bind(USER)
        .bind(PROJECT)
        .execute(pool)
        .await
        .unwrap();
        for d in 1..=n {
            sqlx::query(
                "INSERT INTO product.dashboard (id, slug, name, namespace, owner_id, created_at, \
                 updated_at, created_by, updated_by, project_id, archived_at) \
                 VALUES ($1, $2, $3, 'toucan', $4::uuid, now(), now(), $4::uuid, $4::uuid, \
                 $5::uuid, CASE WHEN $6 THEN now() END)",
            )
            .bind(uid(2, d))
            .bind(format!("board-{d}"))
            .bind(format!("Board {:02}", n - d))
            .bind(USER)
            .bind(PROJECT)
            .bind(d == 1 || d % 7 == 0)
            .execute(pool)
            .await
            .unwrap();
            let cards = if d == 2 || d % 5 == 0 { 0 } else { 1 + d % 5 };
            for pos in 0..cards {
                let metric = pos % 2 == 0;
                sqlx::query(
                    "INSERT INTO product.dashboard_card (dashboard_id, position, kind, \
                     metric_key, insight_id) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(uid(2, d))
                .bind(i32::try_from(pos).unwrap())
                .bind(if metric { "metric" } else { "insight" })
                .bind(metric.then(|| format!("MET-{}", d * 10 + pos)))
                .bind((!metric).then(|| uid(1, 1)))
                .execute(pool)
                .await
                .unwrap();
            }
        }
    }

    /// The list before the cards were loaded in one statement: one cards select per dashboard.
    async fn previous(conn: &mut PgConnection, rows: &[sqlx::postgres::PgRow]) -> Vec<Dashboard> {
        let mut items = Vec::new();
        for row in rows {
            let id: Uuid = row.try_get("id").unwrap();
            let cards = sqlx::query(
                "SELECT kind, metric_key, insight_id FROM product.dashboard_card \
                 WHERE dashboard_id = $1 ORDER BY position",
            )
            .bind(id)
            .fetch_all(&mut *conn)
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let kind: String = r.try_get("kind").unwrap();
                if kind == "metric" {
                    DashboardCard::Metric {
                        metric_key: r.try_get("metric_key").unwrap(),
                    }
                } else {
                    DashboardCard::Insight {
                        insight_id: r.try_get("insight_id").unwrap(),
                    }
                }
            })
            .collect();
            items.push(dashboard_from_row(row, cards).unwrap());
        }
        items
    }

    #[tokio::test]
    async fn the_list_loads_every_dashboards_cards_in_a_constant_number_of_statements() {
        let mut counts = Vec::new();
        for n in [2_u32, 10, 40] {
            let t = TestDb::new().await.unwrap();
            seed(t.admin(), n).await;
            let mut conn = t.admin().acquire().await.unwrap();
            let rows = sqlx::query(select!("ORDER BY name, slug"))
                .fetch_all(&mut *conn)
                .await
                .unwrap();
            let log = capture();
            let got = dashboards_with_cards(&mut conn, &rows).await.unwrap();
            let statements = log.finish();
            let want = previous(&mut conn, &rows).await;
            assert_eq!(got, want, "{n} dashboards");
            assert_eq!(got.len(), n as usize);
            assert!(got.iter().any(|d| d.cards.is_empty()));
            assert!(got.iter().any(|d| d.archived_at.is_some()));
            counts.push(statements.len());
        }
        assert!(
            counts.iter().all(|c| *c == counts[0]),
            "statement counts per size (2, 10, 40): {counts:?}"
        );
    }

    /// The legacy list is the text of the list before projects, from `FROM` on; the column list
    /// only gained `project_id`.
    #[test]
    fn the_legacy_list_sql_is_unchanged() {
        assert!(list_sql(&Term::Legacy).ends_with(
            "FROM product.dashboard WHERE (archived_at IS NOT NULL) = $1 ORDER BY name, slug"
        ));
    }

    #[test]
    fn a_scoped_list_adds_the_project_term_before_the_order() {
        let sql = list_sql(&Term::In(vec![Uuid::nil()]));
        assert!(sql.ends_with(
            "WHERE (archived_at IS NOT NULL) = $1 AND project_id = ANY($2) ORDER BY name, slug"
        ));
        let admin = list_sql(&Term::NotIn(vec![]));
        assert!(admin.contains("(project_id IS NOT NULL AND project_id <> ALL($2))"));
    }
}
