//! Notes MCP commands and lossless Markdown export over REST (MCP2 D12).

use clap::builder::TypedValueParser as _;
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::config::Format;
use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// Notes search, content windows and operation-based writes.
#[derive(Debug, Subcommand)]
pub enum Notes {
    /// Search readable pages and sections (tool `notes.search`).
    Search(SearchArgs),
    /// Read a page's Markdown window (tool `notes.get`).
    Get(GetArgs),
    /// Create a page in a space or under a parent (tool `notes.create`).
    Create(CreateArgs),
    /// Edit Markdown with operations or an append (tool `notes.edit`).
    Edit(EditArgs),
    /// Export Markdown unchanged (GET /api/v1/notes/{key}/export).
    Export(ExportArgs),
}

/// Options of `notes search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Words to find in pages and sections.
    #[arg(value_name = "QUERY")]
    pub query: String,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `notes get`.
#[derive(Debug, Args)]
pub struct GetArgs {
    /// The page, for example N-7.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// A heading text or block id.
    #[arg(long, value_name = "S")]
    pub section: Option<String>,
    /// The preceding next_cursor for this document version.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
    /// Minimum document version for read-your-writes.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(0..))]
    pub min_version: Option<i64>,
    /// Include comments, backlinks, or both separated by a comma.
    #[arg(long, value_delimiter = ',', value_parser = ["comments", "backlinks"])]
    pub include: Vec<String>,
}

/// Options of `notes create`; flags override a full JSON argument object.
#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Page title.
    #[arg(long, value_name = "T", required_unless_present = "json")]
    pub title: Option<String>,
    /// Destination space UUID; use exactly one destination.
    #[arg(long, value_name = "SPACE-ID", conflicts_with = "parent", required_unless_present_any = ["parent", "json"])]
    pub space: Option<String>,
    /// Parent page key; use exactly one destination.
    #[arg(long, value_name = "N-KEY", conflicts_with = "space", required_unless_present_any = ["space", "json"])]
    pub parent: Option<String>,
    /// Page icon.
    #[arg(long, value_name = "I")]
    pub icon: Option<String>,
    /// Markdown file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub markdown: Option<String>,
    /// A reference to attach; repeat for multiple references.
    #[arg(long, value_name = "REF")]
    pub attach_to: Vec<String>,
    /// Full tool argument object from a JSON file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub json: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `notes edit`.
#[derive(Debug, Args)]
pub struct EditArgs {
    /// The page, for example N-7.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// JSON array of EditOp objects from a file, or - for stdin.
    #[arg(
        long,
        value_name = "FILE|-",
        conflicts_with = "append",
        required_unless_present = "append"
    )]
    pub ops: Option<String>,
    /// Append a Markdown file, or - for stdin.
    #[arg(
        long,
        value_name = "FILE|-",
        conflicts_with = "ops",
        required_unless_present = "ops"
    )]
    pub append: Option<String>,
    /// Always propose the edit for review.
    #[arg(long)]
    pub propose: bool,
    /// The document version read, needed for replace_all's three-way merge.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(0..))]
    pub base_version: Option<i64>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `notes export`; the endpoint currently supports Markdown only.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The page, for example N-7.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Export as Markdown (the endpoint's only supported format).
    // Shadow the global option with the same id and value type: clap propagates global
    // matches to the parent, which still decodes its format as `Format`. Export writes bytes
    // directly and does not use the rendering format.
    #[arg(long, value_name = "md", value_parser = clap::builder::PossibleValuesParser::new(["md"]).map(|_| Format::Table))]
    pub format: Option<Format>,
}

pub(crate) async fn run(
    command: &Notes,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Notes::Search(a) => {
            let mut args = Map::new();
            args.insert("query".to_owned(), json!(a.query));
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            (
                "notes.search",
                Value::Object(args),
                Shape::Columns(&[
                    ("KEY", "key"),
                    ("TITLE", "title"),
                    ("ANCHOR", "anchor"),
                    ("SNIPPET", "snippet.text"),
                ]),
            )
        }
        Notes::Get(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            optional(&mut args, "section", a.section.as_deref());
            optional(&mut args, "cursor", a.cursor.as_deref());
            optional(&mut args, "min_version", a.min_version);
            if !a.include.is_empty() {
                args.insert("include".to_owned(), json!(a.include));
            }
            ("notes.get", Value::Object(args), Shape::Text("body.text"))
        }
        Notes::Create(a) => {
            if a.json.as_deref() == Some("-") && a.markdown.as_deref() == Some("-") {
                return Err(CliError::usage(
                    "only one of --json and --markdown can read stdin",
                ));
            }
            let mut args = mcp::argument_object(a.json.as_deref(), input)?;
            optional(&mut args, "title", a.title.as_deref());
            if a.space.is_some() {
                args.remove("parent");
            }
            if a.parent.is_some() {
                args.remove("space_id");
            }
            optional(&mut args, "space_id", a.space.as_deref());
            optional(&mut args, "parent", a.parent.as_deref());
            if !args.get("title").is_some_and(Value::is_string) {
                return Err(CliError::usage("a title is required in --title or --json"));
            }
            if args.contains_key("space_id") == args.contains_key("parent") {
                return Err(CliError::usage(
                    "provide exactly one destination: space_id or parent",
                ));
            }
            optional(&mut args, "icon", a.icon.as_deref());
            if let Some(path) = &a.markdown {
                args.insert("markdown".to_owned(), json!(mcp::source(path, input)?));
            }
            if !a.attach_to.is_empty() {
                args.insert("attach_to".to_owned(), json!(a.attach_to));
            }
            a.write.apply(&mut args);
            ("notes.create", Value::Object(args), mcp::WRITE)
        }
        Notes::Edit(a) => {
            let ops = match (&a.ops, &a.append) {
                (Some(path), _) => {
                    let ops = mcp::json_source(path, input)?;
                    if !ops.is_array() {
                        return Err(CliError::usage(
                            "--ops must contain a JSON array of edit operations",
                        ));
                    }
                    ops
                }
                (_, Some(path)) => json!([{"op":"append","markdown":mcp::source(path, input)?}]),
                _ => return Err(CliError::usage("provide --ops or --append")),
            };
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            args.insert("ops".to_owned(), ops);
            if a.propose {
                args.insert("mode".to_owned(), json!("propose"));
            }
            optional(&mut args, "base_version", a.base_version);
            a.write.apply(&mut args);
            ("notes.edit", Value::Object(args), mcp::WRITE)
        }
        Notes::Export(_) => {
            return Err(CliError::failure("notes export writes a raw REST response"));
        }
    };
    Ok((shape, client.tool(tool, args).await?))
}

pub(crate) async fn export(args: &ExportArgs, client: &Client) -> Result<Vec<u8>, CliError> {
    let key: String = url::form_urlencoded::byte_serialize(args.key.as_bytes()).collect();
    client
        .get_bytes(&format!("/api/v1/notes/{key}/export"))
        .await
}
