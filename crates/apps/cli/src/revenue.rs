//! Revenue commands over MCP (DT7c J1, D18): the headline figures, one customer or a company's
//! customers, and MRR movements. All three tools are reads and need the `dc:revenue` class.

use clap::{Args, Subcommand};
use serde_json::{Map, Value};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::optional;
use crate::output::Shape;

const GRANULARITIES: [&str; 5] = ["day", "week", "month", "quarter", "year"];
const KINDS: [&str; 5] = ["new", "expansion", "contraction", "churn", "reactivation"];
const ORDERS: [&str; 2] = ["recent", "largest"];

/// Revenue: MRR and the other headline figures, customers and MRR movements.
#[derive(Debug, Subcommand)]
pub enum Revenue {
    /// MRR, ARR, churn, retention and the cash windows for a period (tool `revenue.get_summary`).
    Summary(SummaryArgs),
    /// One customer by source and id, or every customer of a CRM company (tool `revenue.get_customer`).
    Customer(CustomerArgs),
    /// MRR movements in a period (tool `revenue.list_movements`).
    Movements(MovementsArgs),
}

/// Options of `revenue summary`.
#[derive(Debug, Args)]
pub struct SummaryArgs {
    /// A source key; default: the only source.
    #[arg(long, value_name = "KEY")]
    pub source: Option<String>,
    /// Start date, YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub from: Option<String>,
    /// End date, YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub to: Option<String>,
    /// The series bucket; default month.
    #[arg(long, value_parser = GRANULARITIES)]
    pub granularity: Option<String>,
}

/// Options of `revenue customer`.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("who").args(["id", "company"]).required(true)))]
pub struct CustomerArgs {
    /// The source key, with --id.
    #[arg(long, value_name = "KEY", requires = "id")]
    pub source: Option<String>,
    /// The Stripe customer id.
    #[arg(long, value_name = "ID", requires = "source")]
    pub id: Option<String>,
    /// A CRM company key such as C-12: every customer linked to it.
    #[arg(long, value_name = "KEY", conflicts_with_all = ["id"])]
    pub company: Option<String>,
}

/// Options of `revenue movements`.
#[derive(Debug, Args)]
pub struct MovementsArgs {
    /// A source key; default: the only source.
    #[arg(long, value_name = "KEY")]
    pub source: Option<String>,
    /// Start date, YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub from: Option<String>,
    /// End date, YYYY-MM-DD.
    #[arg(long, value_name = "DATE")]
    pub to: Option<String>,
    /// Only this kind of movement.
    #[arg(long, value_parser = KINDS)]
    pub kind: Option<String>,
    /// Only this Stripe customer id.
    #[arg(long, value_name = "ID")]
    pub customer: Option<String>,
    /// Newest first (recent, the default) or the largest first.
    #[arg(long, value_parser = ORDERS)]
    pub order: Option<String>,
    /// How many movements (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
}

pub(crate) async fn run(command: &Revenue, client: &Client) -> Result<(Shape, Value), CliError> {
    let mut args = Map::new();
    let tool = match command {
        Revenue::Summary(a) => {
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "granularity", a.granularity.as_deref());
            "revenue.get_summary"
        }
        Revenue::Customer(a) => {
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "customer_id", a.id.as_deref());
            optional(&mut args, "company", a.company.as_deref());
            "revenue.get_customer"
        }
        Revenue::Movements(a) => {
            optional(&mut args, "source", a.source.as_deref());
            optional(&mut args, "from", a.from.as_deref());
            optional(&mut args, "to", a.to.as_deref());
            optional(&mut args, "kind", a.kind.as_deref());
            optional(&mut args, "customer", a.customer.as_deref());
            optional(&mut args, "order", a.order.as_deref());
            optional(&mut args, "limit", a.limit);
            "revenue.list_movements"
        }
    };
    Ok((Shape::Plain, client.tool(tool, Value::Object(args)).await?))
}
