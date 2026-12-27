//! Boards MCP commands and portable export (BD6).

use clap::builder::TypedValueParser as _;
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::config::Format;
use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// Board listing, item reads, batched writes and export.
#[derive(Debug, Subcommand)]
pub enum Boards {
    /// List the boards you can read (tool `boards.list`).
    List(ListArgs),
    /// Read a board's outline: frames, counts and sharing (tool `boards.get`).
    Get(GetArgs),
    /// Read items of a board, as JSON or a Markdown outline (tool `boards.read_items`).
    Items(ItemsArgs),
    /// Search boards and the items inside them (tool `boards.find`).
    Find(FindArgs),
    /// Create a board, optionally from a template or with items (tool `boards.create_board`).
    Create(CreateArgs),
    /// Add a batch of items (tool `boards.add_items`).
    Add(AddArgs),
    /// Patch items; every patch carries the `expect` hash it was read with (tool `boards.update_items`).
    Update(UpdateArgs),
    /// Lay items out in a grid, column or row, in the order given (tool `boards.arrange_items`).
    Arrange(ArrangeArgs),
    /// Put an item next to another one (tool `boards.place_item`).
    Place(PlaceArgs),
    /// Fit a frame around its children (tool `boards.fit_frame`).
    FitFrame(FitFrameArgs),
    /// Revert one of your agent edits by its revert token (tool `boards.revert_edit`).
    Revert(RevertArgs),
    /// Export every item as portable board JSON or a Markdown outline (tool `boards.read_items`).
    Export(ExportArgs),
}

/// Write metadata shared by the named write commands.
#[derive(Debug, Args)]
pub struct BoardWrite {
    /// Retry key and reason.
    #[command(flatten)]
    pub base: WriteOptions,
    /// How sure the agent is, from 0 to 1.
    #[arg(long, value_name = "N", value_parser = confidence)]
    pub confidence: Option<f64>,
}

fn confidence(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("`{text}` is not a number"))?;
    if (0.0..=1.0).contains(&value) {
        Ok(value)
    } else {
        Err("the confidence is 0 to 1".to_owned())
    }
}

impl BoardWrite {
    fn apply(&self, args: &mut Map<String, Value>) {
        self.base.apply(args);
        optional(args, "confidence", self.confidence);
    }
}

/// Options of `boards list`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Words to find in titles.
    #[arg(long, value_name = "TEXT")]
    pub q: Option<String>,
    /// Which boards.
    #[arg(long, value_parser = ["all", "mine", "starred", "templates", "archived"])]
    pub filter: Option<String>,
    /// Sort order.
    #[arg(long, value_parser = ["opened", "edited", "created", "title"])]
    pub sort: Option<String>,
    /// Page size (1 to 200).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=200))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same options.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `boards get`.
#[derive(Debug, Args)]
pub struct GetArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// Options of `boards items`.
#[derive(Debug, Args)]
pub struct ItemsArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// An item id; repeat for several.
    #[arg(long = "id", value_name = "ID")]
    pub ids: Vec<String>,
    /// Only items inside this frame id.
    #[arg(long, value_name = "ID")]
    pub frame: Option<String>,
    /// Only items inside the rectangle `x,y,w,h`.
    #[arg(long, value_name = "X,Y,W,H", value_parser = region)]
    pub region: Option<Value>,
    /// Item types, separated by commas.
    #[arg(long = "type", value_delimiter = ',', value_parser = ["sticky", "text", "shape", "card", "ref_card", "frame", "connector", "image", "file", "stroke", "embed", "table"])]
    pub types: Vec<String>,
    /// Only items with one of these tags, separated by commas.
    #[arg(long = "tag", value_delimiter = ',', value_name = "TAG")]
    pub tags: Vec<String>,
    /// Words to find in item text.
    #[arg(long, value_name = "TEXT")]
    pub q: Option<String>,
    /// Read a Markdown outline instead of item JSON.
    #[arg(long)]
    pub outline: bool,
    /// Include connectors, comment counts, or both separated by a comma.
    #[arg(long, value_delimiter = ',', value_parser = ["connectors", "comments"])]
    pub include: Vec<String>,
    /// The preceding `continue` value.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

fn region(text: &str) -> Result<Value, String> {
    let parts: Vec<f64> = text
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| "the region is four numbers: x,y,w,h".to_owned())?;
    let [x, y, w, h] = parts[..] else {
        return Err("the region is four numbers: x,y,w,h".to_owned());
    };
    Ok(json!({"x": x, "y": y, "w": w, "h": h}))
}

/// Options of `boards find`.
#[derive(Debug, Args)]
pub struct FindArgs {
    /// Words to find in boards and items.
    #[arg(value_name = "QUERY")]
    pub query: String,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// Options of `boards create`; flags override a full JSON argument object.
#[derive(Debug, Args)]
pub struct CreateArgs {
    /// Board title.
    #[arg(long, value_name = "T", required_unless_present = "json")]
    pub title: Option<String>,
    /// Board description.
    #[arg(long, value_name = "D")]
    pub description: Option<String>,
    /// A template id, for example retro.
    #[arg(long, value_name = "ID")]
    pub template: Option<String>,
    /// Initial items: a JSON array, or an object with `items` and `layout`; a file or -.
    #[arg(long, value_name = "FILE|-")]
    pub items: Option<String>,
    /// Full tool argument object from a JSON file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub json: Option<String>,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// Options of `boards add`.
#[derive(Debug, Args)]
pub struct AddArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// A JSON array of items, or an object with `items` and `layout`; a file or -.
    #[arg(long, value_name = "FILE|-")]
    pub items: String,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// Options of `boards update`.
#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// A JSON array of patches `{id, expect, ...}`, or an object with `patches`; a file or -.
    #[arg(long, value_name = "FILE|-")]
    pub patches: String,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

fn pixels(text: &str) -> Result<f64, String> {
    let value: f64 = text
        .parse()
        .map_err(|_| format!("`{text}` is not a number"))?;
    if (0.0..=1000.0).contains(&value) {
        Ok(value)
    } else {
        Err("pixels are 0 to 1000".to_owned())
    }
}

/// Options of `boards arrange`.
#[derive(Debug, Args)]
pub struct ArrangeArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// A JSON array of `{id, expect}`, or an object with `items`; a file or -.
    #[arg(long, value_name = "FILE|-")]
    pub items: String,
    /// The layout.
    #[arg(long, value_parser = ["grid", "column", "row"])]
    pub layout: String,
    /// Grid columns (1 to 20); required for a grid.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=20), required_if_eq("layout", "grid"))]
    pub cols: Option<u32>,
    /// Gap in pixels (0 to 1000); the server's default is 16.
    #[arg(long, value_name = "PX", value_parser = pixels)]
    pub gap: Option<f64>,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// The side of the other item.
const SIDES: [&str; 4] = ["right", "left", "above", "below"];

/// Options of `boards place`.
#[derive(Debug, Args)]
pub struct PlaceArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The item to move.
    #[arg(long, value_name = "ID")]
    pub item: String,
    /// The hash of the item from `boards items`.
    #[arg(long, value_name = "HASH")]
    pub expect: String,
    /// The item to place it next to.
    #[arg(long, value_name = "ID")]
    pub near: String,
    /// Which side of it.
    #[arg(long, value_parser = SIDES)]
    pub side: String,
    /// Gap in pixels (0 to 1000); the server's default is 16.
    #[arg(long, value_name = "PX", value_parser = pixels)]
    pub gap: Option<f64>,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// Options of `boards fit-frame`.
#[derive(Debug, Args)]
pub struct FitFrameArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The frame.
    #[arg(long, value_name = "ID")]
    pub frame: String,
    /// The hash of the frame from `boards items`.
    #[arg(long, value_name = "HASH")]
    pub expect: String,
    /// Every child of the frame: a JSON array of `{id, expect}`, or an object with `children`;
    /// a file or -.
    #[arg(long, value_name = "FILE|-")]
    pub children: String,
    /// Space around the children in pixels (0 to 1000); the server's default is 24.
    #[arg(long, value_name = "PX", value_parser = pixels)]
    pub padding: Option<f64>,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// Options of `boards revert`.
#[derive(Debug, Args)]
pub struct RevertArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// The `revert_token` of the edit.
    #[arg(long, value_name = "TOKEN")]
    pub token: String,
    /// Retry key, reason and confidence.
    #[command(flatten)]
    pub write: BoardWrite,
}

/// Options of `boards export`.
#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The board, for example B-3.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// `json` (portable `harness-board` v1, the default) or `markdown`: every page of
    /// `boards.read_items`.
    // Shadow the global option with the same id and value type, like `notes export`.
    #[arg(long, value_name = "json|markdown", value_parser = clap::builder::PossibleValuesParser::new(["json", "markdown", "md"]).map(|v| if v == "json" { Format::Json } else { Format::Md }))]
    pub format: Option<Format>,
}

/// A batch of `field` entries from an array, or from an object holding `field` (and more).
fn batch(
    path: &str,
    field: &str,
    input: &mut (dyn std::io::Read + Send),
) -> Result<Value, CliError> {
    match mcp::json_source(path, input)? {
        Value::Array(list) => Ok(json!({ field: list })),
        Value::Object(map) if map.get(field).is_some_and(Value::is_array) => Ok(Value::Object(map)),
        _ => Err(CliError::usage(format!(
            "`{path}` must be a JSON array or an object with a `{field}` array"
        ))),
    }
}

pub(crate) async fn run(
    command: &Boards,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Boards::List(a) => {
            let mut args = Map::new();
            optional(&mut args, "q", a.q.as_deref());
            optional(&mut args, "filter", a.filter.as_deref());
            optional(&mut args, "sort", a.sort.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            (
                "boards.list",
                Value::Object(args),
                Shape::Columns(&[("KEY", "key"), ("TITLE", "title")]),
            )
        }
        Boards::Get(a) => ("boards.get", json!({"key": a.key}), Shape::Plain),
        Boards::Items(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            if !a.ids.is_empty() {
                args.insert("ids".to_owned(), json!(a.ids));
            }
            optional(&mut args, "frame", a.frame.as_deref());
            optional(&mut args, "region", a.region.clone());
            if !a.types.is_empty() {
                args.insert("type".to_owned(), json!(a.types));
            }
            if !a.tags.is_empty() {
                args.insert("tag".to_owned(), json!(a.tags));
            }
            optional(&mut args, "q", a.q.as_deref());
            if a.outline {
                args.insert("format".to_owned(), json!("markdown"));
            }
            if !a.include.is_empty() {
                args.insert("include".to_owned(), json!(a.include));
            }
            optional(&mut args, "cursor", a.cursor.as_deref());
            let shape = if a.outline {
                Shape::Text("markdown.text")
            } else {
                Shape::Plain
            };
            ("boards.read_items", Value::Object(args), shape)
        }
        Boards::Find(a) => {
            let mut args = Map::new();
            args.insert("query".to_owned(), json!(a.query));
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            (
                "boards.find",
                Value::Object(args),
                Shape::Columns(&[("KEY", "key"), ("TITLE", "title"), ("ITEM", "item")]),
            )
        }
        Boards::Create(a) => {
            if a.json.as_deref() == Some("-") && a.items.as_deref() == Some("-") {
                return Err(CliError::usage(
                    "only one of --json and --items can read stdin",
                ));
            }
            let mut args = mcp::argument_object(a.json.as_deref(), input)?;
            optional(&mut args, "title", a.title.as_deref());
            optional(&mut args, "description", a.description.as_deref());
            optional(&mut args, "template", a.template.as_deref());
            if let Some(path) = &a.items {
                args.insert("items".to_owned(), batch(path, "items", input)?);
            }
            a.write.apply(&mut args);
            ("boards.create_board", Value::Object(args), mcp::WRITE)
        }
        Boards::Add(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            let Value::Object(batch) = batch(&a.items, "items", input)? else {
                return Err(CliError::failure("unreachable"));
            };
            args.extend(batch);
            a.write.apply(&mut args);
            ("boards.add_items", Value::Object(args), mcp::WRITE)
        }
        Boards::Update(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            let Value::Object(batch) = batch(&a.patches, "patches", input)? else {
                return Err(CliError::failure("unreachable"));
            };
            args.extend(batch);
            a.write.apply(&mut args);
            ("boards.update_items", Value::Object(args), mcp::WRITE)
        }
        Boards::Arrange(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            let Value::Object(items) = batch(&a.items, "items", input)? else {
                return Err(CliError::failure("unreachable"));
            };
            args.insert(
                "items".to_owned(),
                items.get("items").cloned().unwrap_or(Value::Null),
            );
            let mut layout = Map::new();
            optional(&mut layout, "cols", a.cols);
            optional(&mut layout, "gap", a.gap);
            args.insert("layout".to_owned(), json!({ a.layout.as_str(): layout }));
            a.write.apply(&mut args);
            ("boards.arrange_items", Value::Object(args), mcp::WRITE)
        }
        Boards::Place(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            args.insert("item".to_owned(), json!({"id": a.item, "expect": a.expect}));
            args.insert("near".to_owned(), json!(a.near));
            args.insert("side".to_owned(), json!(a.side));
            optional(&mut args, "gap", a.gap);
            a.write.apply(&mut args);
            ("boards.place_item", Value::Object(args), mcp::WRITE)
        }
        Boards::FitFrame(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            args.insert(
                "frame".to_owned(),
                json!({"id": a.frame, "expect": a.expect}),
            );
            let Value::Object(children) = batch(&a.children, "children", input)? else {
                return Err(CliError::failure("unreachable"));
            };
            args.insert(
                "children".to_owned(),
                children.get("children").cloned().unwrap_or(Value::Null),
            );
            optional(&mut args, "padding", a.padding);
            a.write.apply(&mut args);
            ("boards.fit_frame", Value::Object(args), mcp::WRITE)
        }
        Boards::Revert(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            args.insert("revert_token".to_owned(), json!(a.token));
            a.write.apply(&mut args);
            ("boards.revert_edit", Value::Object(args), mcp::WRITE)
        }
        Boards::Export(_) => {
            return Err(CliError::failure("boards export writes its own output"));
        }
    };
    Ok((shape, client.tool(tool, args).await?))
}

/// Pages through `boards.read_items` and returns the bytes to print.
///
/// JSON is the portable `harness-board` v1 envelope with every item, the read-only `hash`
/// removed; Markdown is the outline pages joined in order.
pub(crate) async fn export(args: &ExportArgs, client: &Client) -> Result<Vec<u8>, CliError> {
    let markdown = args.format == Some(Format::Md);
    let mut items: Vec<Value> = Vec::new();
    let mut text = String::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut call = Map::new();
        call.insert("key".to_owned(), json!(args.key));
        call.insert(
            "format".to_owned(),
            json!(if markdown { "markdown" } else { "json" }),
        );
        optional(&mut call, "cursor", cursor.take());
        let page = client
            .tool("boards.read_items", Value::Object(call))
            .await?;
        if markdown {
            if let Some(part) = page.pointer("/markdown/text").and_then(Value::as_str) {
                text.push_str(part);
            }
        } else if let Some(list) = page.get("items").and_then(Value::as_array) {
            for item in list {
                let mut item = item.clone();
                if let Some(map) = item.as_object_mut() {
                    map.remove("hash");
                }
                items.push(item);
            }
        }
        match page.get("continue").and_then(Value::as_str) {
            Some(next) => cursor = Some(next.to_owned()),
            None => break,
        }
    }
    if markdown {
        return Ok(text.into_bytes());
    }
    let envelope = json!({"format": "harness-board", "version": 1, "items": items});
    let mut bytes = serde_json::to_vec_pretty(&envelope)
        .map_err(|e| CliError::failure(format!("cannot encode export: {e}")))?;
    bytes.push(b'\n');
    Ok(bytes)
}
