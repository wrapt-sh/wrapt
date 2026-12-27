//! Product analytics commands over MCP (DT4b B6, ADR-0065): ad hoc queries, funnels, retention,
//! the catalog and a metric's series. All five tools are reads.

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, optional};
use crate::output::Shape;

const SOURCES: [&str; 3] = ["product", "web", "revenue"];
const STATUSES: [&str; 3] = ["draft", "certified", "deprecated"];

/// Product analytics: query events and metrics, funnels, retention and the metric catalog.
#[derive(Debug, Subcommand)]
pub enum Product {
    /// An ad hoc trend or breakdown from a JSON file or `-` (tool `product.query`).
    Query(QueryArgs),
    /// A funnel from a JSON file or `-` (tool `product.funnel`).
    Funnel(QueryArgs),
    /// A retention table from a JSON file or `-` (tool `product.retention`).
    Retention(QueryArgs),
    /// Events seen, metrics, one metric or the usable fields (tool `product.describe`).
    Describe(DescribeArgs),
    /// The metric catalog and a metric's series.
    #[command(subcommand)]
    Metric(Metric),
}

/// `product metric` subcommands.
#[derive(Debug, Subcommand)]
pub enum Metric {
    /// List the metric catalog (tool `product.describe`, kind metrics).
    List(MetricListArgs),
    /// Read one metric: definition, certification and what uses it (tool `product.describe`, kind metric).
    Get(MetricGetArgs),
    /// A metric's series over a range (tool `product.query_metric`).
    Query(MetricQueryArgs),
}

/// The arguments of a query, funnel or retention.
#[derive(Debug, Args)]
pub struct QueryArgs {
    /// A JSON file with the query arguments, or `-` for standard input.
    #[arg(value_name = "FILE")]
    pub file: String,
}

/// What `describe` shows.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum DescribeKind {
    /// Event names seen in the last 7 days.
    Events,
    /// The metric catalog.
    Metrics,
    /// One metric.
    Metric,
    /// The fields usable in filters and breakdowns.
    Schema,
}

impl DescribeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Metrics => "metrics",
            Self::Metric => "metric",
            Self::Schema => "schema",
        }
    }
}

/// Options of `product describe`.
#[derive(Debug, Args)]
pub struct DescribeArgs {
    /// What to describe.
    #[arg(long, value_enum)]
    pub kind: DescribeKind,
    /// The metric, for kind metric (for example MET-7).
    #[arg(long, value_name = "KEY")]
    pub key: Option<String>,
    /// The namespace.
    #[arg(long, value_name = "NS")]
    pub namespace: Option<String>,
    /// The property slug.
    #[arg(long, value_name = "SLUG")]
    pub property: Option<String>,
    /// Words to find.
    #[arg(long, value_name = "TEXT")]
    pub q: Option<String>,
    /// The metric source.
    #[arg(long, value_parser = SOURCES)]
    pub source: Option<String>,
    /// The metric status.
    #[arg(long, value_parser = STATUSES)]
    pub status: Option<String>,
    /// A tag.
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same filters.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `product metric list`.
#[derive(Debug, Args)]
pub struct MetricListArgs {
    /// Words to find in names and slugs.
    #[arg(long, value_name = "TEXT")]
    pub q: Option<String>,
    /// The namespace.
    #[arg(long, value_name = "NS")]
    pub namespace: Option<String>,
    /// The metric source.
    #[arg(long, value_parser = SOURCES)]
    pub source: Option<String>,
    /// The metric status.
    #[arg(long, value_parser = STATUSES)]
    pub status: Option<String>,
    /// A tag.
    #[arg(long, value_name = "TAG")]
    pub tag: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same filters.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `product metric get`.
#[derive(Debug, Args)]
pub struct MetricGetArgs {
    /// The metric, for example MET-7.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// The bucket of a metric series.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum By {
    /// Day.
    Day,
    /// Week.
    Week,
    /// Month.
    Month,
}

/// A comparison series.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Compare {
    /// The range just before.
    PreviousPeriod,
    /// The same range a year earlier.
    PreviousYear,
}

/// Options of `product metric query`.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("when").args(["range", "from"]).required(true)))]
pub struct MetricQueryArgs {
    /// The metric, for example MET-7.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The last stretch up to now: a number and m, h, d or w, such as 90d.
    #[arg(long, value_name = "DUR", value_parser = duration, conflicts_with_all = ["from", "to"])]
    pub range: Option<String>,
    /// Start of an explicit range (RFC 3339, inclusive), with --to.
    #[arg(long, value_name = "TIME", requires = "to")]
    pub from: Option<String>,
    /// End of an explicit range (RFC 3339, exclusive), with --from.
    #[arg(long, value_name = "TIME", requires = "from")]
    pub to: Option<String>,
    /// Overrides the metric's bucket.
    #[arg(long, value_enum)]
    pub by: Option<By>,
    /// A field to split by; repeat for a second one.
    #[arg(long, value_name = "FIELD")]
    pub segment: Vec<String>,
    /// A pinned version (default: the certified one).
    #[arg(long, value_name = "N")]
    pub version: Option<u32>,
    /// Adds a comparison series.
    #[arg(long, value_enum)]
    pub compare: Option<Compare>,
    /// IANA zone of the buckets.
    #[arg(long, value_name = "ZONE")]
    pub timezone: Option<String>,
    /// Return the SQL too.
    #[arg(long)]
    pub explain: bool,
}

fn duration(text: &str) -> Result<String, String> {
    let digits = ["m", "h", "d", "w"]
        .iter()
        .find_map(|unit| text.strip_suffix(unit));
    if digits.is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())) {
        Ok(text.to_owned())
    } else {
        Err("use a number and m, h, d or w, such as 90d".to_owned())
    }
}

const METRICS: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("NAME", "name"),
    ("NAMESPACE", "namespace"),
    ("SOURCE", "source"),
    ("STATUS", "status"),
    ("OWNER", "owner.handle"),
]);
const METRIC: Shape = Shape::Fields(&[
    ("key", "key"),
    ("name", "name"),
    ("namespace", "namespace"),
    ("source", "source"),
    ("status", "status"),
    ("owner", "owner.handle"),
    ("certified version", "certified_version"),
]);

pub(crate) async fn run(
    command: &Product,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Product::Query(a) => ("product.query", file_args(a, input)?, Shape::Plain),
        Product::Funnel(a) => ("product.funnel", file_args(a, input)?, Shape::Plain),
        Product::Retention(a) => ("product.retention", file_args(a, input)?, Shape::Plain),
        Product::Describe(a) => {
            let mut args = Map::new();
            args.insert("kind".to_owned(), json!(a.kind.as_str()));
            optional(&mut args, "key", a.key.as_deref());
            optional(&mut args, "namespace", a.namespace.as_deref());
            optional(&mut args, "property", a.property.as_deref());
            optional(&mut args, "q", a.q.as_deref());
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "status", a.status.as_deref());
            optional(&mut args, "tag", a.tag.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            let shape = match a.kind {
                DescribeKind::Metrics => METRICS,
                DescribeKind::Metric => METRIC,
                _ => Shape::Plain,
            };
            ("product.describe", Value::Object(args), shape)
        }
        Product::Metric(Metric::List(a)) => {
            let mut args = Map::new();
            args.insert("kind".to_owned(), json!("metrics"));
            optional(&mut args, "q", a.q.as_deref());
            optional(&mut args, "namespace", a.namespace.as_deref());
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "status", a.status.as_deref());
            optional(&mut args, "tag", a.tag.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("product.describe", Value::Object(args), METRICS)
        }
        Product::Metric(Metric::Get(a)) => (
            "product.describe",
            json!({"kind": "metric", "key": a.key}),
            METRIC,
        ),
        Product::Metric(Metric::Query(a)) => {
            ("product.query_metric", metric_query_args(a), Shape::Plain)
        }
    };
    Ok((shape, client.tool(tool, args).await?))
}

fn file_args(a: &QueryArgs, input: &mut (dyn std::io::Read + Send)) -> Result<Value, CliError> {
    Ok(Value::Object(mcp::argument_object(Some(&a.file), input)?))
}

fn metric_query_args(a: &MetricQueryArgs) -> Value {
    let mut args = Map::new();
    args.insert("key".to_owned(), json!(a.key));
    let range = match (&a.range, &a.from, &a.to) {
        (Some(last), _, _) => json!({"last": last}),
        (None, from, to) => json!({"from": from, "to": to}),
    };
    args.insert("range".to_owned(), range);
    if let Some(by) = a.by {
        let grain = match by {
            By::Day => "day",
            By::Week => "week",
            By::Month => "month",
        };
        args.insert("grain".to_owned(), json!(grain));
    }
    if !a.segment.is_empty() {
        args.insert("segments".to_owned(), json!(a.segment));
    }
    optional(&mut args, "version", a.version);
    if let Some(compare) = a.compare {
        let compare = match compare {
            Compare::PreviousPeriod => "previous_period",
            Compare::PreviousYear => "previous_year",
        };
        args.insert("compare".to_owned(), json!(compare));
    }
    optional(&mut args, "timezone", a.timezone.as_deref());
    if a.explain {
        args.insert("explain".to_owned(), Value::Bool(true));
    }
    Value::Object(args)
}
