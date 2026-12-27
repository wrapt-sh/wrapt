//! The pipeline board (CC4 D6, C2): one column per stage with counts and values over the whole
//! filtered column, the first page of cards, and a continuation for one column.
//! Cards are read per viewer: next action, task and meeting counts skip what the viewer cannot
//! read.

use std::collections::HashMap;

use sqlx::Row;
use wrapt_authz::Action;
use wrapt_core::{
    Ctx, ErrorCode, FieldError,
    page::{Cursor, Group, Limit},
    query::{Filter, GroupBy, GroupKey, Op, QueryRequest, Scalar, SortDir, SortKey, Value},
};
use wrapt_crm_api::{
    Board, BoardColumn, CrmError, Pipeline, PipelineSummary, Stage, StageKind, StageSummary,
};
use wrapt_db::Tx;
use wrapt_http::{
    ApiError, ListQuery,
    query::{self, QueryResult, RunInputs, RunOptions},
};

use super::{
    Failure, next,
    query::{BoardRow, all, board_row, enrich_board, field_cond, invalid_query},
    view,
};
use crate::{
    SCHEMA,
    fields::{self, BOARD_GROUPED_SELECT},
    http::{failure, problem},
};

/// Maps a query failure to the service error of the trait methods.
pub(crate) fn from_api(e: &ApiError) -> CrmError {
    let p = e.problem();
    match p.code {
        ErrorCode::InvalidQuery | ErrorCode::CursorMismatch | ErrorCode::ValidationFailed => {
            CrmError::Invalid(vec![FieldError::new(
                "/q",
                p.code.as_str(),
                p.detail
                    .clone()
                    .unwrap_or_else(|| "The query is invalid.".into()),
            )])
        }
        ErrorCode::NotFound => CrmError::NotFound,
        _ => super::unavailable(p.code),
    }
}

/// The numbers of one column over its whole filtered set.
#[derive(Debug, Clone, Copy, Default)]
struct Totals {
    count: i64,
    value: i64,
    one_time: i64,
    weighted: i64,
    without_value: i64,
}

impl super::Service {
    async fn pipeline_by_slug(
        &self,
        tx: &mut Tx,
        project: uuid::Uuid,
        slug: &str,
    ) -> Result<Pipeline, ApiError> {
        let id = super::pipelines::pipeline_id(tx, project, slug, false)
            .await
            .map_err(failure)?;
        view::pipeline(tx, id).await.map_err(failure)
    }

    /// The statement base of one kind of stages: open stages sort by rank, closed ones by the
    /// time they were closed (newest first).
    /// `closed` is `None` for the stages of every kind (the summary).
    fn board_base(slug: &str, closed: Option<bool>) -> Option<Filter> {
        all([
            Some(field_cond("company_readable", Op::Eq, Value::Bool(true))),
            Some(field_cond(
                "company_status",
                Op::Eq,
                Value::String("active".into()),
            )),
            Some(field_cond(
                "pipeline",
                Op::Eq,
                Value::String(slug.to_owned()),
            )),
            closed.map(|closed| {
                field_cond(
                    "stage_kind",
                    if closed { Op::Neq } else { Op::Eq },
                    Value::String("open".into()),
                )
            }),
        ]
        .into_iter()
        .flatten())
    }

    /// One grouped statement for every stage of one kind (or, with `only`, for one stage past a
    /// cursor): the cards of each stage with the stage's totals. The totals come from the window
    /// aggregates of the first row of each stage.
    #[allow(clippy::too_many_arguments)]
    async fn stage_groups(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        slug: &str,
        closed: Option<bool>,
        filter: &QueryRequest,
        only: Option<(&str, Option<&str>)>,
        limit: Limit,
    ) -> Result<(Vec<Group<BoardRow>>, HashMap<String, Totals>), ApiError> {
        let base = Self::board_base(slug, closed);
        let sort = if closed == Some(true) {
            SortKey {
                field: "closed_at".into(),
                dir: SortDir::Desc,
            }
        } else {
            SortKey {
                field: "rank".into(),
                dir: SortDir::Asc,
            }
        };
        let request = QueryRequest {
            filter: filter.filter.clone(),
            text: filter.text.clone(),
            sort: vec![sort],
            group_by: Some(GroupBy {
                field: "stage".into(),
                per_group_limit: limit,
                group_key: only
                    .map(|(stage, _)| GroupKey::Scalar(Scalar::String(stage.to_owned()))),
            }),
            cursor: only.and_then(|(_, c)| c).map(|c| Cursor::new(c.to_owned())),
            ..QueryRequest::default()
        };
        let inputs = RunInputs {
            principal: cx.principal(),
            me: cx.principal().user_id,
            now: cx.now(),
        };
        let mut totals: HashMap<String, Totals> = HashMap::new();
        let result = query::run_with(
            tx,
            &self.deps.graph,
            fields::deals(),
            &request,
            &inputs,
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            BOARD_GROUPED_SELECT,
            |row| {
                let stage: String = row.try_get("stage_key")?;
                if let std::collections::hash_map::Entry::Vacant(e) = totals.entry(stage) {
                    e.insert(Totals {
                        count: row.try_get("col_count")?,
                        value: row.try_get("col_value")?,
                        one_time: row.try_get("col_one_time")?,
                        weighted: row.try_get("col_weighted")?,
                        without_value: row.try_get("col_without_value")?,
                    });
                }
                board_row(row)
            },
        )
        .await?;
        let QueryResult::Grouped(page) = result else {
            return Err(invalid_query("the board groups by stage"));
        };
        Ok((page.groups, totals))
    }

    fn column_of(
        stage: &Stage,
        group: Option<Group<BoardRow>>,
        totals: Totals,
    ) -> (BoardColumn, Vec<BoardRow>) {
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        let (rows, next_cursor) = group.map_or((Vec::new(), None), |g| {
            (g.items, g.next_cursor.map(|c| c.as_str().to_owned()))
        });
        let column = BoardColumn {
            key: stage.key.clone(),
            name: stage.name.clone(),
            kind: stage.kind,
            count: count(totals.count),
            // Lost deals carry no value on the board.
            value_cents: if stage.kind == StageKind::Lost {
                0
            } else {
                totals.value
            },
            total_cents: if stage.kind == StageKind::Lost {
                0
            } else {
                totals.value
            },
            weighted_cents: if stage.kind == StageKind::Lost {
                0
            } else {
                totals.weighted
            },
            one_time_cents: if stage.kind == StageKind::Lost {
                0
            } else {
                totals.one_time
            },
            without_value: count(totals.without_value),
            cards: Vec::new(),
            next_cursor,
        };
        (column, rows)
    }

    /// Fills the cards of the columns (company parts and per-viewer parts) in one pass over all
    /// of them.
    async fn fill_cards(
        tx: &mut Tx,
        currencies: &super::project::Currencies,
        cx: &Ctx,
        columns: Vec<(BoardColumn, Vec<BoardRow>)>,
    ) -> Result<Vec<BoardColumn>, ApiError> {
        let mut columns = columns;
        enrich_board(
            tx,
            currencies,
            cx,
            columns
                .iter_mut()
                .flat_map(|(_, rows)| rows.iter_mut())
                .collect(),
        )
        .await
        .map_err(failure)?;
        Ok(columns
            .into_iter()
            .map(|(mut column, rows)| {
                column.cards = rows.into_iter().map(|r| r.card).collect();
                column
            })
            .collect())
    }

    fn board_filter(q: Option<&str>) -> Result<QueryRequest, ApiError> {
        ListQuery {
            q: q.filter(|q| !q.trim().is_empty()).map(str::to_owned),
            request: QueryRequest::default(),
        }
        .into_request(fields::deals())
    }

    fn per_stage(limit: Option<u32>) -> Result<Limit, ApiError> {
        match limit {
            Some(n) => Limit::new(n).map_err(|e| invalid_query(e.message().to_owned())),
            None => Ok(Limit::DEFAULT),
        }
    }

    /// The board with the first page of each column; `q` is the deal query DSL.
    pub(crate) async fn board_in(
        &self,
        cx: &Ctx,
        slug: &str,
        q: Option<&str>,
        limit_per_stage: Option<u32>,
    ) -> Result<Board, ApiError> {
        self.module_access(cx, Action::Read).map_err(problem)?;
        let filter = Self::board_filter(q)?;
        let limit = Self::per_stage(limit_per_stage)?;
        let project = self.project(cx, false).await.map_err(problem)?;
        let hint = self.project_hint(Some(project)).await;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let pipeline = self.pipeline_by_slug(&mut tx, project, slug).await?;
        next::scope_to_viewer(&mut tx, cx.principal())
            .await
            .map_err(failure)?;
        // One grouped statement for the open stages and one for the closed ones (they sort
        // differently), whatever the number of stages.
        let mut groups: HashMap<String, Group<BoardRow>> = HashMap::new();
        let mut totals: HashMap<String, Totals> = HashMap::new();
        for closed in [false, true] {
            if !pipeline
                .stages
                .iter()
                .any(|s| (s.kind != StageKind::Open) == closed)
            {
                continue;
            }
            let (found, t) = self
                .stage_groups(
                    &mut tx,
                    cx,
                    &pipeline.slug,
                    Some(closed),
                    &filter,
                    None,
                    limit,
                )
                .await?;
            totals.extend(t);
            for g in found {
                if let Some(key) = g.key.as_str() {
                    groups.insert(key.to_owned(), g);
                }
            }
        }
        let columns: Vec<(BoardColumn, Vec<BoardRow>)> = pipeline
            .stages
            .iter()
            .map(|stage| {
                Self::column_of(
                    stage,
                    groups.remove(&stage.key),
                    totals.remove(&stage.key).unwrap_or_default(),
                )
            })
            .collect();
        let stages = super::project::hinted(
            hint,
            Self::fill_cards(&mut tx, &self.currencies(), cx, columns),
        )
        .await?;
        Ok(Board { pipeline, stages })
    }

    /// The continuation of one column; the cursor is bound to the stage and the filter.
    pub(crate) async fn board_column_in(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        q: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<BoardColumn, ApiError> {
        self.module_access(cx, Action::Read).map_err(problem)?;
        let filter = Self::board_filter(q)?;
        let limit = Self::per_stage(limit)?;
        let project = self.project(cx, false).await.map_err(problem)?;
        let hint = self.project_hint(Some(project)).await;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let pipeline = self.pipeline_by_slug(&mut tx, project, slug).await?;
        let stage = pipeline
            .stages
            .iter()
            .find(|s| s.key == stage)
            .ok_or_else(|| problem(CrmError::NotFound))?;
        next::scope_to_viewer(&mut tx, cx.principal())
            .await
            .map_err(failure)?;
        let closed = stage.kind != StageKind::Open;
        let only = Some((stage.key.as_str(), cursor));
        let (mut found, mut totals) = self
            .stage_groups(
                &mut tx,
                cx,
                &pipeline.slug,
                Some(closed),
                &filter,
                only,
                limit,
            )
            .await?;
        if cursor.is_some() && totals.is_empty() {
            // The cursor is past the last card: the totals still cover the whole column, so
            // they come from a cursor-less read.
            let first = Limit::new(1).map_err(|e| invalid_query(e.message().to_owned()))?;
            let only = Some((stage.key.as_str(), None));
            totals = self
                .stage_groups(
                    &mut tx,
                    cx,
                    &pipeline.slug,
                    Some(closed),
                    &filter,
                    only,
                    first,
                )
                .await?
                .1;
        }
        let group = found.pop();
        let total = totals.remove(&stage.key).unwrap_or_default();
        let column = Self::column_of(stage, group, total);
        let mut columns = super::project::hinted(
            hint,
            Self::fill_cards(&mut tx, &self.currencies(), cx, vec![column]),
        )
        .await?;
        columns.pop().ok_or_else(|| problem(CrmError::NotFound))
    }

    /// The per-stage counts and summed values of a pipeline, for the CRM header and the Home
    /// panel: no cards, no filter. The same visibility and the same rules as the board's
    /// columns, in one grouped statement whatever the number of stages (the window aggregates
    /// of the board columns, read from one row per stage), plus the stage list.
    pub(crate) async fn pipeline_summary_in(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<PipelineSummary, ApiError> {
        self.module_access(cx, Action::Read).map_err(problem)?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let stages: Vec<(String, String)> = sqlx::query_as(
            "SELECT s.key, s.kind FROM crm.stage s JOIN crm.pipeline p ON p.id = s.pipeline_id \
             WHERE p.slug = $1 AND p.archived_at IS NULL ORDER BY s.position",
        )
        .bind(slug)
        .fetch_all(&mut *tx)
        .await
        .map_err(wrapt_db::DbError::from)?;
        if stages.is_empty() {
            return Err(problem(CrmError::NotFound));
        }
        let one = Limit::new(1).map_err(|e| invalid_query(e.message().to_owned()))?;
        let (_, mut totals) = self
            .stage_groups(
                &mut tx,
                cx,
                slug,
                None,
                &Self::board_filter(None)?,
                None,
                one,
            )
            .await?;
        let count = |n: i64| u64::try_from(n).unwrap_or(0);
        let stages = stages
            .into_iter()
            .map(|(key, kind)| {
                let kind =
                    StageKind::parse(&kind).ok_or_else(|| super::unavailable("stage kind"))?;
                let t = totals.remove(&key).unwrap_or_default();
                Ok(StageSummary {
                    key,
                    kind,
                    count: count(t.count),
                    // Lost deals carry no value, as on the board.
                    value_cents: if kind == StageKind::Lost { 0 } else { t.value },
                    total_cents: if kind == StageKind::Lost { 0 } else { t.value },
                    weighted_cents: if kind == StageKind::Lost {
                        0
                    } else {
                        t.weighted
                    },
                    one_time_cents: if kind == StageKind::Lost {
                        0
                    } else {
                        t.one_time
                    },
                    without_value: count(t.without_value),
                })
            })
            .collect::<Result<Vec<_>, Failure>>()
            .map_err(failure)?;
        // The header line: the open stages only.
        let open = stages.iter().filter(|s| s.kind == StageKind::Open);
        let (mut open_count, mut total, mut weighted, mut one_time, mut without) =
            (0_u64, 0_i64, 0_i64, 0_i64, 0_u64);
        for s in open {
            open_count += s.count;
            total += s.total_cents;
            weighted += s.weighted_cents;
            one_time += s.one_time_cents;
            without += s.without_value;
        }
        Ok(PipelineSummary {
            pipeline: slug.to_owned(),
            open_count,
            total_cents: total,
            weighted_cents: weighted,
            one_time_cents: one_time,
            without_value: without,
            stages,
        })
    }
}
