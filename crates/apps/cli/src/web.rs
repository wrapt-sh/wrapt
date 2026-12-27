//! Web analytics commands over MCP (DT5b B9, PRD-06 §9): the Overview numbers, the events and
//! goals of a property, and the companies that visited (tool `web.company_visits`).

use clap::{Args, Subcommand};
use serde_json::{Map, Value};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::optional;
use crate::output::Shape;

const RANGES: [&str; 3] = ["7d", "30d", "90d"];
const COMPARE: [&str; 2] = ["previous", "none"];

/// Web analytics: visitors, sessions and signups of a property, its events, and companies.
#[derive(Debug, Subcommand)]
pub enum Web {
    /// The Overview of a property: tiles, channels, pages, countries (tool `web.query`).
    Query(QueryArgs),
    /// The events seen in the last 7 days and the goals that count them (tool `web.describe`).
    Events(PropertyArgs),
    /// Companies that visited, most people first (tool `web.company_visits`).
    Companies(CompaniesArgs),
}

/// A property.
#[derive(Debug, Args)]
pub struct PropertyArgs {
    /// The property slug.
    #[arg(value_name = "PROPERTY")]
    pub property: String,
}

/// Options of `web companies`.
#[derive(Debug, Args)]
pub struct CompaniesArgs {
    /// The property slug; optional while there is one web property.
    #[arg(value_name = "PROPERTY")]
    pub property: Option<String>,
    /// The last 7, 30 (default) or 90 days.
    #[arg(long, value_name = "RANGE", value_parser = RANGES)]
    pub range: Option<String>,
    /// Only people found this way: `identified` (email domain) or `account`.
    #[arg(long, value_name = "HOW", value_parser = ["identified", "account"])]
    pub identified_by: Option<String>,
    /// `in` lists companies in the CRM, `out` unknown business domains.
    #[arg(long, value_name = "WHERE", value_parser = ["in", "out"])]
    pub crm: Option<String>,
    /// Rows (1 to 500).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=500))]
    pub limit: Option<u32>,
}

/// Options of `web query`.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("when").args(["range", "from"])))]
pub struct QueryArgs {
    /// The property slug.
    #[arg(value_name = "PROPERTY")]
    pub property: String,
    /// The last 7, 30 (default) or 90 days.
    #[arg(long, value_name = "RANGE", value_parser = RANGES, conflicts_with_all = ["from", "to"])]
    pub range: Option<String>,
    /// First day of a custom range (YYYY-MM-DD), with --to.
    #[arg(long, value_name = "DAY", requires = "to")]
    pub from: Option<String>,
    /// Last day of a custom range (YYYY-MM-DD), with --from.
    #[arg(long, value_name = "DAY", requires = "from")]
    pub to: Option<String>,
    /// Compare with the previous period (default) or not.
    #[arg(long, value_name = "MODE", value_parser = COMPARE)]
    pub compare: Option<String>,
    /// A filter `field:op:value`, such as `country:eq:DE`; repeat for more.
    #[arg(long, value_name = "FILTER")]
    pub filter: Vec<String>,
    /// Also break sessions down by this dimension (channel, page, country, ...).
    #[arg(long, value_name = "DIMENSION")]
    pub sessions_by: Option<String>,
    /// Rows of the breakdown (1 to 1000).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub limit: Option<u32>,
}

const EVENTS: Shape = Shape::Columns(&[
    ("NAME", "name"),
    ("KIND", "kind"),
    ("LAST", "last_seen"),
    ("7D", "count_7d"),
]);
const COMPANIES: Shape = Shape::Columns(&[
    ("COMPANY", "name"),
    ("CRM", "crm_ref"),
    ("PEOPLE", "people"),
    ("PAGEVIEWS", "pageviews"),
    ("LAST", "last_seen"),
]);

pub(crate) async fn run(command: &Web, client: &Client) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Web::Query(a) => {
            let mut args = Map::new();
            args.insert("property".to_owned(), a.property.clone().into());
            optional(&mut args, "range", a.range.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "compare", a.compare.as_deref());
            if !a.filter.is_empty() {
                args.insert("filters".to_owned(), a.filter.clone().into());
            }
            optional(&mut args, "sessions_by", a.sessions_by.as_deref());
            optional(&mut args, "limit", a.limit);
            ("web.query", Value::Object(args), Shape::Plain)
        }
        Web::Events(a) => (
            "web.describe",
            serde_json::json!({"kind": "events", "property": a.property}),
            EVENTS,
        ),
        Web::Companies(a) => {
            let mut args = Map::new();
            optional(&mut args, "property", a.property.as_deref());
            optional(&mut args, "range", a.range.as_deref());
            optional(&mut args, "identified_by", a.identified_by.as_deref());
            optional(&mut args, "crm", a.crm.as_deref());
            optional(&mut args, "limit", a.limit);
            ("web.company_visits", Value::Object(args), COMPANIES)
        }
    };
    Ok((shape, client.tool(tool, args).await?))
}
