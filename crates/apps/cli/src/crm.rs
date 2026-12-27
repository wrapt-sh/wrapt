//! Named CRM commands over MCP (CC4 D18), and the CSV export over REST.

use clap::{Args, Subcommand, ValueEnum, builder::TypedValueParser as _};
use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::config::Format;
use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// The CRM: the board, companies, deals, next actions and export.
#[derive(Debug, Subcommand)]
pub enum Crm {
    /// The pipeline board with its stages and cards (tool `crm.search`, view board).
    Board(BoardArgs),
    /// The history hint of each open stage: what closed deals suggest as its win probability
    /// (tool `crm.search`, view stage_hints). Applying it is an administrator's edit.
    #[command(name = "stage-hints")]
    StageHints,
    /// Companies.
    #[command(subcommand)]
    Company(Company),
    /// Deals.
    #[command(subcommand)]
    Deal(Deal),
    /// Next actions of deals.
    #[command(name = "next-action", subcommand)]
    NextAction(NextAction),
    /// Export the readable rows as CSV to stdout (GET /api/v1/crm/export).
    Export(ExportArgs),
}

/// Company commands.
#[derive(Debug, Subcommand)]
pub enum Company {
    /// Read a company by key or domain (tool `crm.get_company`).
    Show(ShowArgs),
    /// Search companies with the CRM query DSL (tool `crm.search`).
    Search(SearchArgs),
    /// Create a company (tool `crm.upsert_company`).
    Create(CreateArgs),
}

/// Deal commands.
#[derive(Debug, Subcommand)]
pub enum Deal {
    /// Move a deal to a stage (tool `crm.update_stage`).
    Move(MoveArgs),
}

/// Next-action commands.
#[derive(Debug, Subcommand)]
pub enum NextAction {
    /// Set a deal's next action (tool `crm.set_next_action`).
    Set(SetArgs),
}

/// Options of `crm board`.
#[derive(Debug, Args)]
pub struct BoardArgs {
    /// The deal query DSL, for example 'owner:@me'.
    #[arg(long, value_name = "QUERY_DSL")]
    pub q: Option<String>,
    /// Cards per stage (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
}

/// Options of `crm company show`.
#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The company, for example C-12, or one of its domains.
    #[arg(value_name = "KEY-OR-DOMAIN")]
    pub company: String,
}

/// Options of `crm company search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// The company query DSL, for example 'stage:demo owner:@me'.
    #[arg(value_name = "QUERY_DSL")]
    pub query: Option<String>,
    /// Free text to match in names.
    #[arg(long, value_name = "T")]
    pub text: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `crm company create`.
#[derive(Debug, Args)]
pub struct CreateArgs {
    /// The company name.
    #[arg(value_name = "NAME")]
    pub name: String,
    /// The website or domain.
    #[arg(long, value_name = "URL")]
    pub website: Option<String>,
    /// The account owner's user UUID.
    #[arg(long, value_name = "USER-ID")]
    pub owner: Option<String>,
    /// Where the company came from.
    #[arg(long, value_name = "T")]
    pub source: Option<String>,
    /// Also open an Inbound deal.
    #[arg(long)]
    pub create_deal: bool,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `crm deal move`.
#[derive(Debug, Args)]
pub struct MoveArgs {
    /// The deal, for example D-40.
    #[arg(value_name = "DEAL")]
    pub deal: String,
    /// The stage key, for example demo; won and lost close the deal.
    #[arg(long, value_name = "STAGE")]
    pub stage: String,
    /// Why the deal was lost (with --stage lost).
    #[arg(long, value_name = "T")]
    pub lost_reason: Option<String>,
    /// The version read; the deal is read first when omitted.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub expected_version: Option<i64>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// The kinds of next action.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Kind {
    /// A follow-up.
    #[value(name = "follow_up")]
    FollowUp,
    /// A meeting.
    Meeting,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Self::FollowUp => "follow_up",
            Self::Meeting => "meeting",
        }
    }
}

fn date(raw: &str) -> Result<String, String> {
    raw.parse::<jiff::civil::Date>()
        .map(|d| d.to_string())
        .map_err(|_| "expected a date as YYYY-MM-DD".to_owned())
}

/// Options of `crm next-action set`.
#[derive(Debug, Args)]
pub struct SetArgs {
    /// The deal, for example D-40.
    #[arg(value_name = "DEAL")]
    pub deal: String,
    /// follow_up or meeting.
    #[arg(long, value_enum)]
    pub kind: Kind,
    /// The due date as YYYY-MM-DD.
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = date)]
    pub due: String,
    /// A task title; defaults to "Follow-up: <company>" or "Meeting: <company>".
    #[arg(long, value_name = "T")]
    pub title: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// The lists `crm export` can write.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Entity {
    /// Companies.
    Companies,
    /// Contacts.
    Contacts,
    /// Deals.
    Deals,
}

impl Entity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Companies => "companies",
            Self::Contacts => "contacts",
            Self::Deals => "deals",
        }
    }
}

/// Options of `crm export`; the endpoint writes CSV only.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The list to export.
    #[arg(long, value_enum)]
    pub entity: Entity,
    /// Export as CSV (the endpoint's only format).
    // Shadows the global option with the same id and value type, as `notes export` does:
    // export writes bytes directly and does not use the rendering format.
    #[arg(long, value_name = "csv", value_parser = clap::builder::PossibleValuesParser::new(["csv"]).map(|_| Format::Table))]
    pub format: Option<Format>,
}

const BOARD: Shape = Shape::Plain;
const SHOW: Shape = Shape::Fields(&[
    ("key", "key"),
    ("name", "name"),
    ("status", "status"),
    ("owner", "owner.name"),
    ("relationship", "relationship"),
    ("website", "website"),
    ("version", "version"),
]);
const SEARCH: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("NAME", "name"),
    ("STAGE", "stage"),
    ("OWNER", "owner.name"),
    ("RELATIONSHIP", "relationship"),
    ("DOMAIN", "primary_domain"),
]);

pub(crate) async fn run(command: &Crm, client: &Client) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Crm::Board(a) => {
            let mut args = Map::new();
            args.insert("view".to_owned(), json!("board"));
            optional(&mut args, "q", a.q.as_deref());
            optional(&mut args, "limit", a.limit);
            ("crm.search", Value::Object(args), BOARD)
        }
        Crm::StageHints => ("crm.search", json!({"view": "stage_hints"}), BOARD),
        Crm::Company(Company::Show(a)) => ("crm.get_company", json!({"company": a.company}), SHOW),
        Crm::Company(Company::Search(a)) => {
            let mut args = Map::new();
            optional(&mut args, "q", a.query.as_deref());
            optional(&mut args, "text", a.text.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            ("crm.search", Value::Object(args), SEARCH)
        }
        Crm::Company(Company::Create(a)) => {
            let mut args = Map::new();
            args.insert("name".to_owned(), json!(a.name));
            optional(&mut args, "website", a.website.as_deref());
            optional(&mut args, "owner", a.owner.as_deref());
            optional(&mut args, "source", a.source.as_deref());
            if a.create_deal {
                args.insert("create_deal".to_owned(), json!(true));
            }
            a.write.apply(&mut args);
            ("crm.upsert_company", Value::Object(args), mcp::WRITE)
        }
        Crm::Deal(Deal::Move(a)) => {
            let mut args = Map::new();
            args.insert("deal".to_owned(), json!(a.deal));
            args.insert("stage".to_owned(), json!(a.stage));
            optional(&mut args, "lost_reason", a.lost_reason.as_deref());
            optional(&mut args, "expected_version", a.expected_version);
            a.write.apply(&mut args);
            if !args.contains_key("expected_version") {
                args.insert(
                    "expected_version".to_owned(),
                    json!(deal_version(client, &a.deal).await?),
                );
            }
            ("crm.update_stage", Value::Object(args), mcp::WRITE)
        }
        Crm::NextAction(NextAction::Set(a)) => {
            let mut args = Map::new();
            args.insert("deal".to_owned(), json!(a.deal));
            args.insert("kind".to_owned(), json!(a.kind.as_str()));
            args.insert("due".to_owned(), json!(a.due));
            optional(&mut args, "title", a.title.as_deref());
            a.write.apply(&mut args);
            ("crm.set_next_action", Value::Object(args), mcp::WRITE)
        }
        Crm::Export(_) => return Err(CliError::failure("crm export writes a raw REST response")),
    };
    Ok((shape, client.tool(tool, args).await?))
}

/// The deal's current version, from a fresh read.
async fn deal_version(client: &Client, deal: &str) -> Result<i64, CliError> {
    let key: String = url::form_urlencoded::byte_serialize(deal.as_bytes()).collect();
    let current = client
        .api(&Method::GET, &format!("/api/v1/deals/{key}"), &[], None)
        .await?;
    current
        .get("version")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .ok_or_else(|| CliError::failure("the deal read returned no valid version"))
}

pub(crate) async fn export(args: &ExportArgs, client: &Client) -> Result<Vec<u8>, CliError> {
    client
        .get_bytes(&format!(
            "/api/v1/crm/export?entity={}",
            args.entity.as_str()
        ))
        .await
}
