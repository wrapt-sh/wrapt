//! The CSV import of historical experiments (plan D23, PRD-08 section 13).
//!
//! Columns: `title, task_key?, hypothesis, metric, variants, units_A, conv_A, units_B, conv_B,
//! start, end, decision, rationale`. A dry run (the default) checks every row and writes
//! nothing; a commit refuses the whole file while any row has a problem. Each row becomes a
//! `decided` (or, with no decision, `stopped`) experiment in manual-results mode with one
//! `manual` snapshot. Rows without a task get a placeholder task through C1.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_ab_api::{
    AbError, CreateExperiment, DecisionOutcome, ExperimentStatus, ExperimentUpdatedV1, FieldChange,
    ImportReport, ImportRow, ManualArm, ManualMetric, ManualResults, MetricRole, NewMetric,
    NewVariant, ResultRefreshedV1, SnapshotKind, Surface,
};
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_tasks_api::{CreateTask, Mode, TasksError};

use super::read::parse_key;
use super::results::{Analysed, ArmSpec, NewSnapshot, analyse};
use super::{Service, is_agent, unavailable};

const MAX_BYTES: usize = 1_048_576;
const MAX_ROWS: usize = 500;
const REQUIRED: [&str; 6] = ["title", "metric", "units_A", "conv_A", "units_B", "conv_B"];

fn bad(pointer: impl Into<String>, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

/// Splits RFC 4180 CSV into records; blank lines are skipped.
fn parse_csv(text: &str) -> Result<Vec<Vec<String>>, &'static str> {
    let mut records = Vec::new();
    let mut record: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    let push_record = |record: &mut Vec<String>, records: &mut Vec<Vec<String>>| {
        if record.iter().any(|f| !f.trim().is_empty()) {
            records.push(std::mem::take(record));
        } else {
            record.clear();
        }
    };
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            ',' => record.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                record.push(std::mem::take(&mut field));
                push_record(&mut record, &mut records);
            }
            _ => field.push(c),
        }
    }
    if quoted {
        return Err("A quoted field is not closed.");
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        push_record(&mut record, &mut records);
    }
    Ok(records)
}

/// One row, checked.
struct Parsed {
    title: String,
    task_key: Option<String>,
    hypothesis: String,
    metric: String,
    names: [String; 2],
    units: [u64; 2],
    conversions: [u64; 2],
    start: Option<Timestamp>,
    end: Option<Timestamp>,
    decision: Option<(DecisionOutcome, Option<String>)>,
    rationale: String,
}

impl Parsed {
    fn results(&self) -> ManualResults {
        let arm = |i: usize, key: &str| ManualArm {
            variant_key: key.to_owned(),
            units: self.units[i],
            conversions: Some(self.conversions[i]),
            sum: None,
            sum_sq: None,
        };
        ManualResults {
            metrics: vec![ManualMetric {
                metric: self.metric.clone(),
                role: MetricRole::Primary,
                arms: vec![arm(0, "A"), arm(1, "B")],
            }],
        }
    }

    fn placeholder_key(&self) -> String {
        let seed = format!(
            "{}|{}|{}|{:?}",
            self.title, self.metric, self.units[0], self.start
        );
        let digest = Sha256::digest(seed.as_bytes());
        format!("ab:import:{digest:x}")[..42].to_owned()
    }
}

fn arms() -> [ArmSpec; 2] {
    [
        ArmSpec {
            key: "A".into(),
            weight: 0.5,
            is_control: true,
        },
        ArmSpec {
            key: "B".into(),
            weight: 0.5,
            is_control: false,
        },
    ]
}

/// `YYYY-MM-DD` as midnight UTC.
fn day(value: &str) -> Option<Timestamp> {
    value
        .parse::<wrapt_core::Date>()
        .ok()
        .and_then(|_| format!("{value}T00:00:00Z").parse().ok())
}

impl Service {
    /// Checks one record; the pointers are `/rows/<n>/<column>`.
    async fn check_row(
        &self,
        cx: &Ctx,
        row: u32,
        get: &(dyn Fn(&str) -> String + Sync),
        seen: &mut BTreeSet<(String, String)>,
        errors: &mut Vec<FieldError>,
    ) -> Result<Option<Parsed>, AbError> {
        let at = |column: &str| format!("/rows/{row}/{column}");
        let before = errors.len();
        let title = get("title");
        if title.is_empty() || title.chars().count() > 200 {
            errors.push(bad(at("title"), "The title is 1 to 200 characters."));
        }
        let task_key = Some(get("task_key")).filter(|k| !k.is_empty());
        if let Some(key) = task_key.as_deref() {
            match self.tasks()?.validate_origin(cx, key).await {
                Ok(_) => {}
                Err(TasksError::NotFound | TasksError::Forbidden) => {
                    errors.push(bad(at("task_key"), "The task was not found."));
                }
                Err(TasksError::Invalid(_)) => errors.push(bad(
                    at("task_key"),
                    "The task is closed or still a suggestion.",
                )),
                Err(e) => return Err(unavailable(format!("tasks: {e}"))),
            }
        }
        let metric = get("metric");
        if metric.is_empty() || metric.chars().count() > 200 {
            errors.push(bad(at("metric"), "The metric is 1 to 200 characters."));
        }
        let variants = get("variants");
        let names: Vec<String> = if variants.is_empty() {
            vec!["Control".into(), "Variant".into()]
        } else {
            variants.split('|').map(|n| n.trim().to_owned()).collect()
        };
        if names.len() != 2
            || names
                .iter()
                .any(|n| n.is_empty() || n.chars().count() > 100)
        {
            errors.push(bad(
                at("variants"),
                "Give the two arm names as `Control|Variant`; the import has columns for two arms.",
            ));
        }
        let mut number = |column: &str| -> u64 {
            get(column)
                .replace(['_', ' '], "")
                .parse()
                .unwrap_or_else(|_| {
                    errors.push(bad(at(column), "Give a whole number."));
                    0
                })
        };
        let (units_a, conv_a) = (number("units_A"), number("conv_A"));
        let (units_b, conv_b) = (number("units_B"), number("conv_B"));
        let mut counts = |units: u64, conv: u64, u: &str, c: &str| {
            if units == 0 && !errors.iter().any(|e| e.pointer == at(u)) {
                errors.push(bad(at(u), "An arm has at least 1 unit."));
            }
            if conv > units && !errors.iter().any(|e| e.pointer == at(c)) {
                errors.push(bad(at(c), "Conversions cannot exceed the units."));
            }
        };
        counts(units_a, conv_a, "units_A", "conv_A");
        counts(units_b, conv_b, "units_B", "conv_B");
        let mut date = |column: &str| -> Option<Timestamp> {
            let v = get(column);
            if v.is_empty() {
                return None;
            }
            let parsed = day(&v);
            if parsed.is_none() {
                errors.push(bad(at(column), "Use a date such as 2026-09-21."));
            }
            parsed
        };
        let (start, end) = (date("start"), date("end"));
        if let (Some(s), Some(e)) = (start, end)
            && e < s
        {
            errors.push(bad(at("end"), "The end is before the start."));
        }
        let decision_text = get("decision");
        let rationale = get("rationale");
        let mut decision = None;
        if !decision_text.is_empty() {
            let mut words = decision_text.split_whitespace();
            let outcome = words
                .next()
                .and_then(|w| DecisionOutcome::parse(&w.to_lowercase()));
            let variant = words.next().map(str::to_uppercase);
            match (outcome, variant.as_deref()) {
                (Some(o), None) => {
                    decision = Some((o, (o == DecisionOutcome::Ship).then(|| "B".to_owned())));
                }
                (Some(o), Some(v @ ("B" | "C" | "D"))) if words.next().is_none() => {
                    decision = Some((o, (o == DecisionOutcome::Ship).then(|| v.to_owned())));
                }
                _ => errors.push(bad(
                    at("decision"),
                    "Use `ship`, `ship B`, `rollback` or `iterate`, or leave it empty.",
                )),
            }
            if decision.is_some() && rationale.is_empty() {
                errors.push(bad(at("rationale"), "A decision needs its rationale."));
            }
            if let Some((_, Some(v))) = &decision
                && v != "B"
            {
                errors.push(bad(at("decision"), "The import has two arms: ship B."));
            }
        }
        // The same file twice must not duplicate experiments.
        let marker = (title.clone(), get("start"));
        let started: Option<Timestamp> = start;
        let mut tx = self.begin(cx).await?;
        let exists: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM experiments.experiment
             WHERE title = $1 AND results_mode = 'manual' AND deleted_at IS NULL
               AND started_at IS NOT DISTINCT FROM $2 LIMIT 1",
        )
        .bind(&title)
        .bind(started)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if exists.is_some() || !seen.insert(marker) {
            errors.push(bad(
                at("title"),
                "An experiment with this title and start was already imported.",
            ));
        }
        if errors.len() > before {
            return Ok(None);
        }
        Ok(Some(Parsed {
            title,
            task_key,
            hypothesis: get("hypothesis"),
            metric,
            names: [names[0].clone(), names[1].clone()],
            units: [units_a, units_b],
            conversions: [conv_a, conv_b],
            start,
            end,
            decision,
            rationale,
        }))
    }

    /// Writes one checked row: the placeholder task, the experiment, its snapshot and decision.
    async fn commit_row(
        &self,
        cx: &Ctx,
        p: &Parsed,
        analysed: &Analysed,
    ) -> Result<(String, String), AbError> {
        let task = match &p.task_key {
            Some(k) => k.clone(),
            None => {
                let created = self
                    .tasks()?
                    .create(
                        cx,
                        CreateTask {
                            mode: Some(Mode::Create),
                            title: format!("Imported A/B test: {}", p.title)
                                .chars()
                                .take(255)
                                .collect(),
                            type_key: "ab".to_owned(),
                            status: None,
                            cancel_reason: None,
                            priority: None,
                            assignee_id: None,
                            labels: vec!["import".to_owned()],
                            due_date: None,
                            parent: None,
                            description_md: Some(
                                "Placeholder for an experiment imported from the experiment spreadsheet."
                                    .to_owned(),
                            ),
                            project: None,
                            custom: [
                                ("hypothesis".to_owned(), json!(p.hypothesis)),
                                ("primary_metric".to_owned(), json!(p.metric)),
                            ]
                            .into_iter()
                            .collect(),
                            visibility: None,
                            principals: Vec::new(),
                            source: None,
                            assignee_hint: None,
                            confidence: None,
                            ai_provenance: None,
                            idempotency_key: Some(p.placeholder_key()),
                        },
                    )
                    .await
                    .map_err(|e| match e {
                        TasksError::Forbidden => AbError::Forbidden,
                        other => unavailable(format!("tasks: {other}")),
                    })?;
                created.key
            }
        };
        let draft = self
            .create_experiment(
                cx,
                CreateExperiment {
                    title: p.title.clone(),
                    hypothesis: p.hypothesis.clone(),
                    origin_task: Some(task.clone()),
                    surface: Some(Surface::Web),
                    variants: Some(
                        p.names
                            .iter()
                            .zip(["A", "B"])
                            .map(|(name, key)| NewVariant {
                                key: key.to_owned(),
                                name: name.clone(),
                                description: String::new(),
                                weight: 0.5,
                            })
                            .collect(),
                    ),
                    metrics: vec![NewMetric {
                        key: None,
                        version: None,
                        name: Some(p.metric.clone()),
                        role: MetricRole::Primary,
                        direction: None,
                        ni_margin: None,
                        capping: None,
                    }],
                    results_mode: Some(wrapt_ab_api::ResultsMode::Manual),
                    ..Default::default()
                },
                None,
            )
            .await?;
        let which = parse_key(&draft.key).ok_or(AbError::NotFound)?;
        let (mut tx, mut row) = self.lock(cx, &which, None).await?;
        let ended = p.end.unwrap_or_else(|| cx.now());
        let status = if p.decision.is_some() {
            ExperimentStatus::Decided
        } else {
            ExperimentStatus::Stopped
        };
        sqlx::query(
            "UPDATE experiments.experiment SET status = $2, started_at = $3, stopped_at = $4,
                planned_end_at = $4, stop_reason = 'end_date',
                stopped_reason_text = 'Imported from the experiment spreadsheet.'
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(status.as_str())
        .bind(p.start)
        .bind(ended)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        row.status = status;
        let inputs = serde_json::to_value(p.results()).map_err(unavailable)?;
        let snapshot = self
            .insert_snapshot(
                &mut tx,
                NewSnapshot {
                    row: &row,
                    kind: SnapshotKind::Manual,
                    decision_grade: true,
                    computed_at: ended,
                    analysed,
                    inputs: &inputs,
                    data_through: None,
                    metric_versions: None,
                    query_hash: None,
                },
            )
            .await?;
        if let Some((outcome, variant)) = &p.decision {
            sqlx::query(
                "INSERT INTO experiments.decision (id, experiment_id, outcome, variant_key,
                    rationale, decided_by, decided_at, decision_grade_snapshot_id, latest_snapshot_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)",
            )
            .bind(uuid::Uuid::now_v7())
            .bind(row.id)
            .bind(outcome.as_str())
            .bind(variant)
            .bind(&p.rationale)
            .bind(cx.actor().user_id().as_uuid())
            .bind(ended)
            .bind(snapshot.id.as_uuid())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        let version = self.touch(&mut tx, cx, &row).await?;
        self.chip(&mut tx, row.id, status).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "imported".to_owned(),
            FieldChange {
                from: Value::Null,
                to: json!(true),
            },
        );
        // Historical rows are recorded, not announced: no stopped or decided event.
        self.emit(
            &mut tx,
            "ab.experiment.updated",
            &row,
            version,
            &ExperimentUpdatedV1 { changes },
        )
        .await?;
        self.emit(
            &mut tx,
            "ab.result.refreshed",
            &row,
            version,
            &ResultRefreshedV1 {
                kind: SnapshotKind::Manual,
                phase: snapshot.phase,
                decision_grade: true,
            },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok((draft.key, task))
    }

    pub(crate) async fn import_csv(
        &self,
        cx: &Ctx,
        csv: &str,
        commit: bool,
    ) -> Result<ImportReport, AbError> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        // Every imported row has an origin task (a placeholder is created for a row without
        // one): refused before anything is read or written while Tasks is not enabled.
        self.tasks()?;
        if csv.len() > MAX_BYTES {
            return Err(AbError::Invalid(vec![bad(
                "/body",
                "The file is at most 1 MiB.",
            )]));
        }
        let records = parse_csv(csv).map_err(|m| AbError::Invalid(vec![bad("/body", m)]))?;
        let Some((header, data)) = records.split_first() else {
            return Err(AbError::Invalid(vec![bad("/body", "The file is empty.")]));
        };
        let columns: BTreeMap<String, usize> = header
            .iter()
            .enumerate()
            .map(|(i, h)| (h.trim().to_owned(), i))
            .collect();
        let missing: Vec<FieldError> = REQUIRED
            .iter()
            .filter(|c| !columns.contains_key(**c))
            .map(|c| bad(format!("/columns/{c}"), "The file needs this column."))
            .collect();
        if !missing.is_empty() {
            return Err(AbError::Invalid(missing));
        }
        if data.len() > MAX_ROWS {
            return Err(AbError::Invalid(vec![bad(
                "/rows",
                "Import at most 500 rows at a time.",
            )]));
        }
        let mut seen = BTreeSet::new();
        let mut rows = Vec::new();
        let mut parsed = Vec::new();
        let mut all_errors = Vec::new();
        for (i, record) in data.iter().enumerate() {
            let number = u32::try_from(i + 2).map_err(unavailable)?;
            let get = |column: &str| {
                columns
                    .get(column)
                    .and_then(|ix| record.get(*ix))
                    .map(|v| v.trim().to_owned())
                    .unwrap_or_default()
            };
            let mut errors = Vec::new();
            let row = self
                .check_row(cx, number, &get, &mut seen, &mut errors)
                .await?;
            let mut lift = None;
            if let Some(p) = row {
                match analyse(&p.results(), &arms(), 0.05, &|_| {
                    wrapt_ab_api::MetricDirection::Increase
                }) {
                    Ok(a) => {
                        lift = a.stats.primary.as_ref().map(|s| s.lift);
                        parsed.push((rows.len(), p, a));
                    }
                    Err(problems) => {
                        errors.extend(problems.into_iter().map(|e| {
                            bad(
                                format!("/rows/{number}/conv_A"),
                                &format!("The counts do not fit: {}", e.message),
                            )
                        }));
                    }
                }
            }
            all_errors.extend(errors.iter().cloned());
            rows.push(ImportRow {
                row: number,
                title: get("title"),
                errors,
                experiment: None,
                task: None,
                lift,
            });
        }
        let invalid = rows.iter().filter(|r| !r.errors.is_empty()).count();
        let valid = rows.len() - invalid;
        if commit {
            if !all_errors.is_empty() {
                return Err(AbError::Invalid(all_errors));
            }
            for (index, p, analysed) in &parsed {
                let (experiment, task) = self.commit_row(cx, p, analysed).await?;
                rows[*index].experiment = Some(experiment);
                rows[*index].task = Some(task);
            }
        }
        Ok(ImportReport {
            committed: commit,
            rows,
            valid: u32::try_from(valid).map_err(unavailable)?,
            invalid: u32::try_from(invalid).map_err(unavailable)?,
        })
    }
}
