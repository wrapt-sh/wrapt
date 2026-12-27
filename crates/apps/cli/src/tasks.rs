//! Named Tasks commands over MCP (MCP2 D12).

use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use crate::config::{Env, Server};
use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::{self, WriteOptions, optional};
use crate::output::Shape;

/// Task search, details and writes.
#[derive(Debug, Subcommand)]
pub enum Tasks {
    /// Search Tasks using DSL or a view (tool `tasks.search`).
    Search(SearchArgs),
    /// Read a task and its description (tool `tasks.get`).
    Get(GetArgs),
    /// Suggest or create a task (tool `tasks.create`).
    Create(CreateArgs),
    /// Update task fields at a version (tool `tasks.update`).
    Update(UpdateArgs),
    /// Print the task's branch name (tool `tasks.branch_name`).
    Branch(KeyArgs),
    /// Print the task's /r/<KEY> URL and open it on a terminal.
    Open(KeyArgs),
}

/// Options of `tasks search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// The Tasks DSL, for example 'status:todo assignee:@me'.
    #[arg(value_name = "QUERY_DSL")]
    pub query: Option<String>,
    /// A built-in view or saved view id or name.
    #[arg(long, value_name = "ID-OR-NAME")]
    pub view: Option<String>,
    /// Text to match in the title or description.
    #[arg(long, value_name = "T")]
    pub text: Option<String>,
    /// Include all completed tasks.
    #[arg(long)]
    pub include_completed: bool,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor, with the same query.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

/// A task's key or id.
#[derive(Debug, Args)]
pub struct KeyArgs {
    /// The task, for example T-205.
    #[arg(value_name = "KEY")]
    pub key: String,
}

/// Options of `tasks get`.
#[derive(Debug, Args)]
pub struct GetArgs {
    /// The task, for example T-205.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Continue the preceding description window.
    #[arg(long, value_name = "C")]
    pub description_cursor: Option<String>,
}

/// How a new task is created.
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Mode {
    /// Suggest a task for a person to accept (required for agents).
    Suggest,
    /// Create accepted work (people only).
    Create,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Suggest => "suggest",
            Self::Create => "create",
        }
    }
}

/// Flags for the task fields people commonly change.
#[derive(Debug, Args)]
pub struct Fields {
    /// Task title.
    #[arg(long, value_name = "T")]
    pub title: Option<String>,
    /// Task status.
    #[arg(long)]
    pub status: Option<String>,
    /// Priority: none, low, medium, high or urgent.
    #[arg(long)]
    pub priority: Option<String>,
    /// The assignee's user UUID.
    #[arg(long, value_name = "USER-ID")]
    pub assignee: Option<String>,
    /// A label; repeat to set multiple labels.
    #[arg(long, value_name = "LABEL")]
    pub label: Vec<String>,
    /// Due date as YYYY-MM-DD.
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub due: Option<String>,
}

impl Fields {
    fn apply(&self, map: &mut Map<String, Value>) {
        optional(map, "title", self.title.as_deref());
        optional(map, "status", self.status.as_deref());
        optional(map, "priority", self.priority.as_deref());
        optional(map, "assignee_id", self.assignee.as_deref());
        optional(map, "due_date", self.due.as_deref());
        if !self.label.is_empty() {
            map.insert("labels".to_owned(), json!(self.label));
        }
    }
}

/// Options of `tasks create`; flags override the full JSON argument object.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("create_input").args(["title", "json"]).required(true).multiple(true)))]
pub struct CreateArgs {
    /// Common task fields.
    #[command(flatten)]
    pub fields: Fields,
    /// Task type key.
    #[arg(long = "type", value_name = "TYPE")]
    pub type_key: Option<String>,
    /// Parent task key.
    #[arg(long, value_name = "KEY")]
    pub parent: Option<String>,
    /// Markdown file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub description: Option<String>,
    /// Suggest or create (agents can only suggest).
    #[arg(long, value_enum)]
    pub mode: Option<Mode>,
    /// Full tool argument object from a JSON file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub json: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

/// Options of `tasks update`; common flags merge into the JSON patch.
#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// The task, for example T-205.
    #[arg(value_name = "KEY")]
    pub key: String,
    /// Common task fields.
    #[command(flatten)]
    pub fields: Fields,
    /// The version read; fetches tasks.get when omitted from flags and JSON.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub expected_version: Option<i64>,
    /// Full tool argument object from a JSON file, or - for stdin.
    #[arg(long, value_name = "FILE|-")]
    pub json: Option<String>,
    /// Retry key and reason.
    #[command(flatten)]
    pub write: WriteOptions,
}

const SEARCH: Shape = Shape::Columns(&[
    ("KEY", "key"),
    ("STATUS", "status"),
    ("PRIORITY", "priority"),
    ("ASSIGNEE", "assignee.name"),
    ("TITLE", "title"),
]);
const GET: Shape = Shape::FieldsAndText(
    &[
        ("key", "key"),
        ("title", "title"),
        ("type", "type"),
        ("status", "status"),
        ("priority", "priority"),
        ("assignee", "assignee.name"),
        ("due", "due_date"),
        ("parent", "parent"),
        ("version", "version"),
        ("description cursor", "description_cursor"),
    ],
    "description_md.text",
);

pub(crate) async fn run(
    command: &Tasks,
    client: &Client,
    input: &mut (dyn std::io::Read + Send),
) -> Result<(Shape, Value), CliError> {
    let (tool, args, shape) = match command {
        Tasks::Search(a) => {
            let mut args = Map::new();
            optional(&mut args, "q", a.query.as_deref());
            optional(&mut args, "view", a.view.as_deref());
            optional(&mut args, "text", a.text.as_deref());
            optional(&mut args, "limit", a.limit);
            optional(&mut args, "cursor", a.cursor.as_deref());
            if a.include_completed {
                args.insert("include_completed".to_owned(), Value::Bool(true));
            }
            ("tasks.search", Value::Object(args), SEARCH)
        }
        Tasks::Get(a) => {
            let mut args = Map::new();
            args.insert("key".to_owned(), json!(a.key));
            optional(
                &mut args,
                "description_cursor",
                a.description_cursor.as_deref(),
            );
            ("tasks.get", Value::Object(args), GET)
        }
        Tasks::Create(a) => {
            if a.json.as_deref() == Some("-") && a.description.as_deref() == Some("-") {
                return Err(CliError::usage(
                    "only one of --json and --description can read stdin",
                ));
            }
            let mut args = mcp::argument_object(a.json.as_deref(), input)?;
            a.fields.apply(&mut args);
            if !args.get("title").is_some_and(Value::is_string) {
                return Err(CliError::usage("a title is required in --title or --json"));
            }
            optional(&mut args, "type", a.type_key.as_deref());
            optional(&mut args, "parent", a.parent.as_deref());
            optional(&mut args, "mode", a.mode.map(Mode::as_str));
            if let Some(path) = &a.description {
                args.insert(
                    "description_md".to_owned(),
                    json!(mcp::source(path, input)?),
                );
            }
            a.write.apply(&mut args);
            ("tasks.create", Value::Object(args), mcp::WRITE)
        }
        Tasks::Update(a) => {
            let mut args = mcp::argument_object(a.json.as_deref(), input)?;
            args.insert("key".to_owned(), json!(a.key));
            let patch = args.entry("patch").or_insert_with(|| json!({}));
            let patch = patch
                .as_object_mut()
                .ok_or_else(|| CliError::usage("patch must be a JSON object"))?;
            a.fields.apply(patch);
            if patch.is_empty() {
                return Err(CliError::usage(
                    "provide task fields or a nonempty JSON patch",
                ));
            }
            optional(&mut args, "expected_version", a.expected_version);
            a.write.apply(&mut args);
            if !args.contains_key("expected_version") {
                let current = client.tool("tasks.get", json!({"key":a.key})).await?;
                let version = current
                    .get("version")
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
                    .ok_or_else(|| CliError::failure("tasks.get returned no valid version"))?;
                args.insert("expected_version".to_owned(), json!(version));
            }
            ("tasks.update", Value::Object(args), mcp::WRITE)
        }
        Tasks::Branch(a) => (
            "tasks.branch_name",
            json!({"key":a.key}),
            Shape::Text("branch"),
        ),
        Tasks::Open(_) => return Err(CliError::failure("tasks open is a local command")),
    };
    Ok((shape, client.tool(tool, args).await?))
}

pub(crate) fn open(key: &str, server: &Server, env: &Env, io: &mut crate::Io) {
    let url = format!("{}/r/{key}", server.origin);
    let _ = io.out.write_all(format!("{url}\n").as_bytes());
    if env.stdout_tty {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(&url).status();
        #[cfg(target_os = "linux")]
        let _ = std::process::Command::new("xdg-open").arg(&url).status();
    }
}
