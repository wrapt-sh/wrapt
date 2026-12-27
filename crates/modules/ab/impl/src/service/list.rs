//! The registry list (ABT-FR-38) and the per-task summaries (C2 follow-up, plan D16).

use std::collections::BTreeMap;

use serde_json::Value as Json;
use sqlx::{Row as _, postgres::PgRow};
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, DecisionOutcome, ExperimentId, ExperimentStatus, ExperimentSummary, ListExperiments,
    ListView, PersonRef, PrimarySummary, ResultGrade, Surface, TaskChip,
};
use wrapt_authz::Action;
use wrapt_core::page::{Limit, Page};
use wrapt_core::principal::Role;
use wrapt_core::query::{Condition, Filter, Op, QueryRequest, Scalar, SortDir, SortKey, Value};
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::{Ctx, ErrorCode, Timestamp, Version};
use wrapt_http::ApiError;
use wrapt_http::query::{QueryResult, RunInputs, RunOptions, run_with};

use super::{Service, unavailable};
use crate::fields::{SUMMARY_SELECT, experiments};

/// A row before the names are added.
struct Raw {
    id: Uuid,
    number: i64,
    version: Version,
    title: String,
    status: ExperimentStatus,
    surface: Surface,
    owner_id: Uuid,
    origin_task_key: String,
    updated_at: Timestamp,
    project_id: Option<Uuid>,
    end_date: Option<Timestamp>,
    stats: Option<Json>,
    decision_grade: Option<bool>,
    decision: Option<DecisionOutcome>,
    has_alert: bool,
}

fn decode(what: &str) -> sqlx::Error {
    sqlx::Error::Decode(format!("bad {what}").into())
}

fn raw(r: &PgRow) -> Result<Raw, sqlx::Error> {
    let status: String = r.try_get("status")?;
    let surface: String = r.try_get("surface")?;
    let decision: Option<String> = r.try_get("decision")?;
    Ok(Raw {
        id: r.try_get("id")?,
        number: r.try_get("number")?,
        version: r.try_get("version")?,
        title: r.try_get("title")?,
        status: ExperimentStatus::parse(&status).ok_or_else(|| decode("status"))?,
        surface: Surface::parse(&surface).ok_or_else(|| decode("surface"))?,
        owner_id: r.try_get("owner_id")?,
        origin_task_key: r.try_get("origin_task_key")?,
        updated_at: r.try_get("updated_at")?,
        project_id: r.try_get("project_id")?,
        end_date: r.try_get("end_date")?,
        stats: r.try_get("stats")?,
        decision_grade: r.try_get("grade")?,
        decision: decision
            .map(|d| DecisionOutcome::parse(&d).ok_or_else(|| decode("decision")))
            .transpose()?,
        has_alert: r.try_get("has_alert")?,
    })
}

/// The primary metric's lift and interval from a snapshot's `stats.primary`.
fn primary(stats: Option<&Json>, decision_grade: Option<bool>) -> Option<PrimarySummary> {
    let p = stats?.get("primary")?;
    Some(PrimarySummary {
        lift: p.get("lift")?.as_f64()?,
        ci_low: p.get("ci_low")?.as_f64()?,
        ci_high: p.get("ci_high")?.as_f64()?,
        grade: if decision_grade.unwrap_or(false) {
            ResultGrade::DecisionGrade
        } else {
            ResultGrade::Interim
        },
    })
}

fn condition(field: &str, op: Op, value: Value) -> Filter {
    Filter::Condition(Condition {
        field: field.to_owned(),
        op,
        value,
    })
}

/// The base filter of a view.
fn view_filter(view: ListView) -> Option<Filter> {
    let statuses: &[&str] = match view {
        ListView::Running => &["running"],
        ListView::Drafts => &["draft", "review"],
        ListView::Past => &["stopped", "decided", "archived"],
        ListView::All => return None,
    };
    Some(condition(
        "status",
        Op::In,
        Value::List(
            statuses
                .iter()
                .map(|s| Scalar::String((*s).to_owned()))
                .collect(),
        ),
    ))
}

fn query_error(e: &ApiError) -> AbError {
    let problem = e.problem();
    match problem.code {
        ErrorCode::CursorMismatch => AbError::CursorMismatch,
        _ if problem.status == 400 => {
            AbError::InvalidQuery(problem.detail.clone().unwrap_or_default())
        }
        _ => unavailable(format!("query failed with status {}", problem.status)),
    }
}

impl Service {
    pub(crate) async fn list_experiments(
        &self,
        cx: &Ctx,
        request: ListExperiments,
    ) -> Result<Page<ExperimentSummary>, AbError> {
        self.enabled(cx)?;
        // A guest reads what is shared with them; the visibility predicate decides.
        if cx.principal().role != Role::Guest {
            self.module_access(cx, Action::Read)?;
        }
        self.run_list(cx, &request.query, view_filter(request.view))
            .await
    }

    pub(crate) async fn summaries_for_task(
        &self,
        cx: &Ctx,
        task_key: &str,
    ) -> Result<Vec<ExperimentSummary>, AbError> {
        self.enabled(cx)?;
        let key: HumanKey = task_key.parse().map_err(|_| AbError::NotFound)?;
        if key.to_string() != task_key || key.prefix().as_str() != "T" {
            return Err(AbError::NotFound);
        }
        if cx.principal().role != Role::Guest {
            self.module_access(cx, Action::Read)?;
        }
        let query = QueryRequest {
            filter: Some(condition(
                "origin_task",
                Op::Eq,
                Value::String(task_key.to_owned()),
            )),
            sort: vec![SortKey {
                field: "updated_at".into(),
                dir: SortDir::Desc,
            }],
            limit: Limit::new(200).map_err(unavailable)?,
            ..Default::default()
        };
        Ok(self.run_list(cx, &query, None).await?.items)
    }

    async fn run_list(
        &self,
        cx: &Ctx,
        query: &QueryRequest,
        base: Option<Filter>,
    ) -> Result<Page<ExperimentSummary>, AbError> {
        if query.group_by.is_some() {
            return Err(AbError::InvalidQuery(
                "grouping is not supported on the experiment list".into(),
            ));
        }
        let mut tx = self.begin(cx).await?;
        let result = run_with(
            &mut tx,
            &self.deps.graph,
            experiments(),
            query,
            &RunInputs {
                principal: cx.principal(),
                me: cx.principal().user_id,
                now: cx.now(),
            },
            RunOptions {
                zone: None,
                base_filter: base.as_ref(),
            },
            SUMMARY_SELECT,
            raw,
        )
        .await
        .map_err(|e| query_error(&e))?;
        let QueryResult::Page(page) = result else {
            return Err(AbError::InvalidQuery("grouping is not supported".into()));
        };
        // Task chips for every row in one resolve.
        let mut keys: Vec<&str> = page
            .items
            .iter()
            .map(|r| r.origin_task_key.as_str())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let refs: Vec<Ref> = keys
            .iter()
            .map(|k| k.parse::<Ref>().map_err(unavailable))
            .collect::<Result<_, _>>()?;
        let found = self
            .deps
            .graph
            .resolve(&mut tx, cx.principal(), &refs)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let chips: BTreeMap<String, (String, Option<String>)> = keys
            .iter()
            .zip(found)
            .map(|(k, r)| {
                (
                    (*k).to_owned(),
                    (r.title.unwrap_or_else(|| (*k).to_owned()), r.chip_state),
                )
            })
            .collect();
        let owner_ids: Vec<Uuid> = page.items.iter().map(|r| r.owner_id).collect();
        let owners = self.people(&owner_ids).await?;
        let mut page = page.map(|r| {
            let key = format!("AB-{}", r.number);
            let (title, status) = chips
                .get(&r.origin_task_key)
                .cloned()
                .unwrap_or_else(|| (r.origin_task_key.clone(), None));
            ExperimentSummary {
                id: ExperimentId::from_uuid(r.id),
                url: format!("/ab/{key}"),
                key,
                version: r.version,
                title: r.title,
                status: r.status,
                surface: r.surface,
                owner: owners
                    .get(&r.owner_id)
                    .cloned()
                    .unwrap_or_else(|| PersonRef {
                        id: wrapt_core::id::UserId::from_uuid(r.owner_id),
                        name: "Unknown user".into(),
                    }),
                origin_task: TaskChip {
                    key: r.origin_task_key,
                    title,
                    status,
                },
                primary_result: primary(r.stats.as_ref(), r.decision_grade),
                end_date: r.end_date,
                decision: r.decision,
                has_alert: r.has_alert,
                updated_at: r.updated_at,
                project: None,
                project_id: r.project_id,
            }
        });
        self.attach(cx, &mut page.items, |e| e.project_id, |e, p| e.project = p)
            .await?;
        Ok(page)
    }
}
