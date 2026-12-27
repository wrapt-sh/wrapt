//! Named A/B Tests commands over MCP (DT10a A19; PRD-08 section 9).

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use crate::cli::Command;
use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// Experiments, results, the sample planner, flags, and agent-style proposals.
#[derive(Debug, Subcommand)]
pub enum Ab {
    /// Search experiments (tool `ab.search_experiments`).
    Search(SearchArgs),
    /// Read an experiment: hypothesis, variants, metrics, plan and links (tool `ab.get_experiment`).
    Get(KeyArgs),
    /// The latest results, guardrails, SRM and health of an experiment (tool `ab.get_results`).
    Results(KeyArgs),
    /// Plan the sample size, the detectable lift and the duration (tool `ab.plan_sample`).
    Plan(PlanArgs),
    /// Read one flag or list flags, with rules per environment (tool `ab.get_flags`).
    Flags(FlagsArgs),
    /// Create or update an inert draft experiment (tool `ab.propose_experiment`).
    Propose(ProposeArgs),
    /// Send a draft to review (tool `ab.submit_review`).
    Submit(SubmitArgs),
    /// Propose an extension, re-plan, stop, decision or flag change (tool `ab.propose_change`).
    Change(ChangeArgs),
}

/// Print the result as JSON whatever the format.
#[derive(Debug, Args)]
pub struct JsonOut {
    /// Print JSON.
    #[arg(long)]
    pub json: bool,
}

/// Experiment statuses.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Status {
    /// Being written.
    Draft,
    /// Waiting for approval.
    Review,
    /// Collecting data.
    Running,
    /// Stopped.
    Stopped,
    /// Decided.
    Decided,
    /// Archived.
    Archived,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Review => "review",
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Decided => "decided",
            Self::Archived => "archived",
        }
    }
}

/// Search views.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum View {
    /// Running tests.
    Running,
    /// Draft and review.
    Drafts,
    /// Stopped, decided and archived.
    Past,
    /// Everything.
    All,
}

/// The surface of a test.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Surface {
    /// Website.
    Web,
    /// Product.
    Product,
}

/// Decisions.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Outcome {
    /// Ship a variant.
    Ship,
    /// Roll back.
    Rollback,
    /// Iterate.
    Iterate,
}

fn name<T: ValueEnum>(value: &T) -> String {
    value
        .to_possible_value()
        .map(|v| v.get_name().to_owned())
        .unwrap_or_default()
}

/// Options of `ab search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Only these statuses: one, a comma list, or repeated.
    #[arg(long, value_enum, value_delimiter = ',', value_name = "STATUS")]
    pub status: Vec<Status>,
    /// Free text matched against titles and hypotheses.
    #[arg(long, value_name = "T")]
    pub text: Option<String>,
    /// running, drafts, past or all.
    #[arg(long, value_enum)]
    pub view: Option<View>,
    /// A user id, or @me.
    #[arg(long, value_name = "USER")]
    pub owner: Option<String>,
    /// web or product.
    #[arg(long, value_enum)]
    pub surface: Option<Surface>,
    /// An analytics property slug.
    #[arg(long, value_name = "SLUG")]
    pub property: Option<String>,
    /// A metric key or name the test uses.
    #[arg(long, value_name = "M")]
    pub metric: Option<String>,
    /// The decision taken.
    #[arg(long, value_enum)]
    pub decision: Option<Outcome>,
    /// Only tests with an open alert.
    #[arg(long)]
    pub has_alert: bool,
    /// Only stopped tests waiting for a decision.
    #[arg(long)]
    pub needs_decision: bool,
    /// The task that proposed the test, such as T-120.
    #[arg(long, value_name = "TASK")]
    pub origin_task: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// An experiment.
#[derive(Debug, Args)]
pub struct KeyArgs {
    /// The experiment, for example AB-14.
    #[arg(value_name = "KEY")]
    pub experiment: String,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// Options of `ab plan`.
#[derive(Debug, Args)]
pub struct PlanArgs {
    /// conversion or mean; conversion when only a baseline is given, mean with a variance.
    #[arg(long, value_parser = ["conversion", "mean"], value_name = "TYPE")]
    pub metric_type: Option<String>,
    /// The control conversion rate (0 to 1), or the control mean.
    #[arg(long, value_name = "X")]
    pub baseline: Option<f64>,
    /// Per-unit variance, for mean metrics.
    #[arg(long, value_name = "X")]
    pub variance: Option<f64>,
    /// The smallest relative lift to detect, such as 0.13.
    #[arg(long, value_name = "X")]
    pub mde: Option<f64>,
    /// A units-per-arm budget; the plan answers with the detectable lift.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
    pub units_per_arm: Option<u64>,
    /// Significance level.
    #[arg(long, value_name = "X")]
    pub alpha: Option<f64>,
    /// Power.
    #[arg(long, value_name = "X")]
    pub power: Option<f64>,
    /// Allocation weights, control first, comma separated.
    #[arg(long, value_delimiter = ',', value_name = "W,W")]
    pub weights: Vec<f64>,
    /// Number of arms (2 to 4).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u8).range(2..=4))]
    pub arms: Option<u8>,
    /// Eligible units arriving per day; without it the plan has no duration.
    #[arg(long, value_name = "X")]
    pub eligible_units_per_day: Option<f64>,
    /// Correlation of the pre-period covariate for CUPED.
    #[arg(long, value_name = "X")]
    pub cuped_correlation: Option<f64>,
    /// A saved audience (with a catalog metric).
    #[arg(long, value_name = "NAME")]
    pub audience: Option<String>,
    /// A catalog metric key; takes baseline, variance and traffic from the catalog.
    #[arg(long, value_name = "KEY", requires = "metric_version")]
    pub metric_key: Option<String>,
    /// The catalog metric version.
    #[arg(long, value_name = "N", requires = "metric_key")]
    pub metric_version: Option<u32>,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// Options of `ab flags`.
#[derive(Debug, Args)]
pub struct FlagsArgs {
    /// A flag key (FF-3) or slug; omit to list flags.
    #[arg(value_name = "FLAG")]
    pub flag: Option<String>,
    /// An environment: prod, staging (stage), dev, or any configured name.
    #[arg(long, visible_alias = "environment", value_name = "ENV")]
    pub env: Option<String>,
    /// Listing only: active or archived.
    #[arg(long, value_parser = ["active", "archived"])]
    pub state: Option<String>,
    /// Listing only: a substring of the slug or description.
    #[arg(long, value_name = "T")]
    pub text: Option<String>,
    /// Listing only: page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

fn confidence(raw: &str) -> Result<f64, String> {
    let v: f64 = raw.parse().map_err(|_| "expected a number".to_owned())?;
    if (0.0..=1.0).contains(&v) {
        Ok(v)
    } else {
        Err("confidence is between 0 and 1".to_owned())
    }
}

/// Options of `ab propose`.
#[derive(Debug, Args)]
pub struct ProposeArgs {
    /// A JSON object of tool arguments (variants, metrics, ...); `-` reads stdin. Flags win.
    #[arg(long, value_name = "FILE")]
    pub file: Option<String>,
    /// Update this draft instead of creating one.
    #[arg(long, value_name = "KEY")]
    pub experiment: Option<String>,
    /// The version read (with --experiment).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub expected_version: Option<i64>,
    /// The title.
    #[arg(long, value_name = "T")]
    pub title: Option<String>,
    /// If ... then ... because ...
    #[arg(long, value_name = "T")]
    pub hypothesis: Option<String>,
    /// The accepted task that proposes the test (T-n); required to create.
    #[arg(long, value_name = "TASK")]
    pub origin_task: Option<String>,
    /// Your confidence, 0 to 1.
    #[arg(long, value_name = "X", value_parser = confidence)]
    pub confidence: Option<f64>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// Options of `ab submit`.
#[derive(Debug, Args)]
pub struct SubmitArgs {
    /// The draft, for example AB-14.
    #[arg(value_name = "KEY")]
    pub experiment: String,
    /// The version read; the experiment is read first when omitted.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub expected_version: Option<i64>,
    /// Your confidence, 0 to 1.
    #[arg(long, value_name = "X", value_parser = confidence)]
    pub confidence: Option<f64>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// The kinds of change.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Op {
    /// Move the planned end.
    Extend,
    /// A new planned units per arm.
    Replan,
    /// Stop a running test.
    Stop,
    /// Record the decision.
    Decide,
    /// Replace a flag's hand-written rules in one environment.
    #[value(name = "flag-rules")]
    FlagRules,
    /// Kill or restore a flag in one environment.
    #[value(name = "flag-state")]
    FlagState,
}

impl Op {
    fn wire(self) -> &'static str {
        match self {
            Self::Extend => "extend",
            Self::Replan => "replan",
            Self::Stop => "stop",
            Self::Decide => "decide",
            Self::FlagRules => "flag_rules",
            Self::FlagState => "flag_state",
        }
    }
}

/// Options of `ab change`.
#[derive(Debug, Args)]
pub struct ChangeArgs {
    /// extend, replan, stop, decide, flag-rules or flag-state.
    #[arg(value_enum)]
    pub op: Op,
    /// The experiment (AB-n), or for flag-rules and flag-state the flag (FF-n or slug).
    #[arg(value_name = "TARGET")]
    pub target: String,
    /// The version of the experiment or flag you read.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub expected_version: i64,
    /// extend: the new planned end (RFC 3339).
    #[arg(long, value_name = "TIME")]
    pub end_at: Option<String>,
    /// replan: the new planned units per arm.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub units_per_arm: Option<i64>,
    /// stop: reached_plan, end_date, guardrail, srm, invalid or business.
    #[arg(long, value_parser = ["reached_plan", "end_date", "guardrail", "srm", "invalid", "business"])]
    pub stop_reason: Option<String>,
    /// stop: free text.
    #[arg(long, value_name = "T")]
    pub text: Option<String>,
    /// decide: ship, rollback or iterate.
    #[arg(long, value_enum)]
    pub outcome: Option<Outcome>,
    /// decide with ship: the variant to ship.
    #[arg(long, value_parser = ["B", "C", "D"], value_name = "VARIANT")]
    pub variant: Option<String>,
    /// decide: required while no decision-grade result exists.
    #[arg(long, value_name = "T")]
    pub early_decision_reason: Option<String>,
    /// decide: the meeting the decision came from.
    #[arg(long, value_name = "M")]
    pub meeting: Option<String>,
    /// decide: the note that records it.
    #[arg(long, value_name = "N")]
    pub note: Option<String>,
    /// flag-rules and flag-state: the environment (prod, staging, dev or a configured name).
    #[arg(long, visible_alias = "environment", value_name = "ENV")]
    pub env: Option<String>,
    /// flag-rules: a JSON array of rules; `-` reads stdin.
    #[arg(long, value_name = "FILE")]
    pub rules: Option<String>,
    /// flag-state: kill or restore.
    #[arg(long, value_parser = ["kill", "restore"])]
    pub action: Option<String>,
    /// flag-state kill: the safe value, as JSON (default: the flag's default).
    #[arg(long, value_name = "JSON")]
    pub value: Option<String>,
    /// Your confidence, 0 to 1.
    #[arg(long, value_name = "X", value_parser = confidence)]
    pub confidence: Option<f64>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
    /// Output.
    #[command(flatten)]
    pub out: JsonOut,
}

/// Whether `--json` was given.
#[must_use]
pub fn wants_json(command: &Command) -> bool {
    let Command::Ab(command) = command else {
        return false;
    };
    match command {
        Ab::Search(a) => a.out.json,
        Ab::Get(a) | Ab::Results(a) => a.out.json,
        Ab::Plan(a) => a.out.json,
        Ab::Flags(a) => a.out.json,
        Ab::Propose(a) => a.out.json,
        Ab::Submit(a) => a.out.json,
        Ab::Change(a) => a.out.json,
    }
}

/// The environment names of `ab.environments`: the short names people type map to the
/// configured ones; anything else passes through.
fn environment(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "prod" | "production" => "production".to_owned(),
        "stage" | "staging" => "staging".to_owned(),
        "dev" | "development" => "development".to_owned(),
        _ => raw.trim().to_owned(),
    }
}

const SEARCH: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("TITLE", "title"),
    ("STATUS", "status"),
    ("SURFACE", "surface"),
    ("OWNER", "owner.name"),
]);

pub(crate) async fn run(
    command: &Ab,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Ab::Search(a) => {
            let mut args = Map::new();
            if !a.status.is_empty() {
                let list: Vec<&str> = a.status.iter().map(|s| s.as_str()).collect();
                args.insert("status".to_owned(), json!(list));
            }
            optional(&mut args, "text", a.text.as_deref());
            optional(&mut args, "view", a.view.as_ref().map(name));
            optional(&mut args, "owner", a.owner.as_deref());
            optional(&mut args, "surface", a.surface.as_ref().map(name));
            optional(&mut args, "property", a.property.as_deref());
            optional(&mut args, "metric", a.metric.as_deref());
            optional(&mut args, "decision", a.decision.as_ref().map(name));
            if a.has_alert {
                args.insert("has_alert".to_owned(), json!(true));
            }
            if a.needs_decision {
                args.insert("needs_decision".to_owned(), json!(true));
            }
            optional(&mut args, "origin_task", a.origin_task.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("ab.search_experiments", Value::Object(args), SEARCH)
        }
        Ab::Get(a) => (
            "ab.get_experiment",
            json!({"experiment": a.experiment}),
            Shape::Plain,
        ),
        Ab::Results(a) => (
            "ab.get_results",
            json!({"experiment": a.experiment}),
            Shape::Plain,
        ),
        Ab::Plan(a) => ("ab.plan_sample", plan_args(a), Shape::Plain),
        Ab::Flags(a) => {
            let mut args = Map::new();
            optional(&mut args, "flag", a.flag.as_deref());
            optional(&mut args, "environment", a.env.as_deref().map(environment));
            optional(&mut args, "state", a.state.as_deref());
            optional(&mut args, "text", a.text.as_deref());
            optional(&mut args, "limit", a.limit);
            ("ab.get_flags", Value::Object(args), Shape::Plain)
        }
        Ab::Propose(a) => {
            let mut args = mcp::argument_object(a.file.as_deref(), input)?;
            optional(&mut args, "experiment", a.experiment.as_deref());
            optional(&mut args, "expected_version", a.expected_version);
            optional(&mut args, "title", a.title.as_deref());
            optional(&mut args, "hypothesis", a.hypothesis.as_deref());
            optional(&mut args, "origin_task", a.origin_task.as_deref());
            optional(&mut args, "confidence", a.confidence);
            a.write.apply(&mut args);
            ("ab.propose_experiment", Value::Object(args), mcp::WRITE)
        }
        Ab::Submit(a) => {
            let mut args = Map::new();
            args.insert("experiment".to_owned(), json!(a.experiment));
            optional(&mut args, "expected_version", a.expected_version);
            optional(&mut args, "confidence", a.confidence);
            a.write.apply(&mut args);
            if !args.contains_key("expected_version") {
                let current = client
                    .tool("ab.get_experiment", json!({"experiment": a.experiment}))
                    .await?;
                let version = current
                    .get("version")
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
                    .ok_or_else(|| {
                        CliError::failure("ab.get_experiment returned no valid version")
                    })?;
                args.insert("expected_version".to_owned(), json!(version));
            }
            ("ab.submit_review", Value::Object(args), mcp::WRITE)
        }
        Ab::Change(a) => ("ab.propose_change", change_args(a, input)?, mcp::WRITE),
    };
    Ok((shape, client.tool(tool, args).await?))
}

fn plan_args(a: &PlanArgs) -> Value {
    let mut args = Map::new();
    let kind = a.metric_type.clone().or_else(|| {
        a.baseline.map(|_| {
            if a.variance.is_some() {
                "mean"
            } else {
                "conversion"
            }
            .to_owned()
        })
    });
    optional(&mut args, "metric_type", kind);
    optional(&mut args, "baseline", a.baseline);
    optional(&mut args, "variance", a.variance);
    optional(&mut args, "mde_rel", a.mde);
    optional(&mut args, "units_per_arm", a.units_per_arm);
    optional(&mut args, "alpha", a.alpha);
    optional(&mut args, "power", a.power);
    if !a.weights.is_empty() {
        args.insert("weights".to_owned(), json!(a.weights));
    }
    optional(&mut args, "arms", a.arms);
    optional(
        &mut args,
        "eligible_units_per_day",
        a.eligible_units_per_day,
    );
    optional(&mut args, "cuped_correlation", a.cuped_correlation);
    optional(&mut args, "audience", a.audience.as_deref());
    if let (Some(key), Some(version)) = (&a.metric_key, a.metric_version) {
        args.insert("metric".to_owned(), json!({"key": key, "version": version}));
    }
    Value::Object(args)
}

fn need<T>(value: Option<T>, flag: &str, op: Op) -> Result<T, CliError> {
    value.ok_or_else(|| CliError::usage(format!("`ab change {}` needs {flag}", op.wire())))
}

fn change_args(a: &ChangeArgs, input: &mut (dyn std::io::Read + Send)) -> Result<Value, CliError> {
    let mut args = Map::new();
    args.insert("op".to_owned(), json!(a.op.wire()));
    let target = match a.op {
        Op::FlagRules | Op::FlagState => "flag",
        _ => "experiment",
    };
    args.insert(target.to_owned(), json!(a.target));
    args.insert("expected_version".to_owned(), json!(a.expected_version));
    match a.op {
        Op::Extend => optional(
            &mut args,
            "end_at",
            Some(need(a.end_at.as_deref(), "--end-at", a.op)?),
        ),
        Op::Replan => optional(
            &mut args,
            "planned_units_per_arm",
            Some(need(a.units_per_arm, "--units-per-arm", a.op)?),
        ),
        Op::Stop => {
            optional(
                &mut args,
                "stop_reason",
                Some(need(a.stop_reason.as_deref(), "--stop-reason", a.op)?),
            );
            optional(&mut args, "text", a.text.as_deref());
        }
        Op::Decide => {
            optional(
                &mut args,
                "outcome",
                Some(name(&need(a.outcome, "--outcome", a.op)?)),
            );
            optional(&mut args, "variant_key", a.variant.as_deref());
            optional(
                &mut args,
                "early_decision_reason",
                a.early_decision_reason.as_deref(),
            );
            optional(&mut args, "meeting_ref", a.meeting.as_deref());
            optional(&mut args, "note_ref", a.note.as_deref());
        }
        Op::FlagRules => {
            optional(
                &mut args,
                "environment",
                Some(environment(need(a.env.as_deref(), "--env", a.op)?)),
            );
            let path = need(a.rules.as_deref(), "--rules", a.op)?;
            let rules = mcp::json_source(path, input)?;
            if !rules.is_array() {
                return Err(CliError::usage("the rules must be a JSON array"));
            }
            args.insert("rules".to_owned(), rules);
        }
        Op::FlagState => {
            optional(
                &mut args,
                "environment",
                Some(environment(need(a.env.as_deref(), "--env", a.op)?)),
            );
            optional(
                &mut args,
                "action",
                Some(need(a.action.as_deref(), "--action", a.op)?),
            );
            if let Some(raw) = &a.value {
                let value: Value = serde_json::from_str(raw)
                    .map_err(|e| CliError::usage(format!("--value is not valid JSON: {e}")))?;
                args.insert("value".to_owned(), value);
            }
        }
    }
    optional(&mut args, "confidence", a.confidence);
    a.write.apply(&mut args);
    Ok(Value::Object(args))
}
