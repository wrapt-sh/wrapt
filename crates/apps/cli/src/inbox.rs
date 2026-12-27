//! Inbox list through the shell's MCP tool.

use clap::{Args, Subcommand};
use serde_json::{Map, Value};

use crate::exit::CliError;
use crate::http::Client;
use crate::mcp::optional;
use crate::output::Shape;

/// Commands for the acting person's Inbox.
#[derive(Debug, Subcommand)]
pub enum Inbox {
    /// List readable Inbox items (tool `inbox.list`).
    Ls(ListArgs),
}

/// Options of `inbox ls`.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// The Inbox tab.
    #[arg(long, value_parser = ["all", "needs_action", "mentions", "review", "done", "snoozed"])]
    pub tab: Option<String>,
    /// Page size (1 to 100).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: Option<u32>,
    /// The preceding next_cursor.
    #[arg(long, value_name = "C")]
    pub cursor: Option<String>,
}

pub(crate) async fn run(command: &Inbox, client: &Client) -> Result<(Shape, Value), CliError> {
    let Inbox::Ls(a) = command;
    let mut args = Map::new();
    optional(&mut args, "tab", a.tab.as_deref());
    optional(&mut args, "limit", a.limit);
    optional(&mut args, "cursor", a.cursor.as_deref());
    let value = client.tool("inbox.list", Value::Object(args)).await?;
    Ok((
        Shape::Columns(&[
            ("CLASS", "class"),
            ("TITLE", "title"),
            ("SUBJECT", "subject.ref"),
            ("SUBJECT TITLE", "subject.title"),
            ("DUE", "due_at"),
            ("CREATED", "created_at"),
        ]),
        value,
    ))
}
