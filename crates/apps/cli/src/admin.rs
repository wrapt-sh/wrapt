//! Administrative commands over the REST API.
use crate::cli::{Admin, AdminPrivacy, AdminSearch};
use crate::config::Format;
use crate::exit::CliError;
use crate::http::Client;
use crate::output::Shape;
use serde_json::{Value, json};
/// How the result of an admin command is shaped for the table and markdown formats.
pub(crate) const fn shape(command: &Admin) -> Shape {
    match command {
        Admin::Search(_) => Shape::Plain,
        Admin::Privacy(AdminPrivacy::Ropa) => Shape::Ropa,
    }
}

/// The format to print `command` in: a command with a document of its own prints it as
/// Markdown unless a format was asked for (`--format`, `WRAPT_FORMAT`).
pub(crate) const fn format_for(command: &Admin, asked: bool, format: Format) -> Format {
    match command {
        Admin::Privacy(AdminPrivacy::Ropa) if !asked => Format::Md,
        _ => format,
    }
}

pub(crate) async fn run(command: &Admin, client: &Client) -> Result<Value, CliError> {
    match command {
        Admin::Privacy(AdminPrivacy::Ropa) => client
            .api(
                &reqwest::Method::GET,
                "/api/v1/admin/privacy/registry",
                &[],
                None,
            )
            .await
            .map_err(|mut e| {
                if e.body["code"] == "forbidden" || e.exit == 5 {
                    e.body["hint"] =
                        json!("A PAT with the `harness:admin` scope is needed for this command.");
                }
                e
            }),
        Admin::Search(AdminSearch::Reindex(args)) => {
            let mut body = json!({"mode":args.mode.as_str()});
            if !args.kinds.is_empty() {
                body["kinds"] = json!(args.kinds);
            }
            let headers = vec![("Idempotency-Key".into(), super::idempotency_key()?)];
            client
                .api(
                    &reqwest::Method::POST,
                    "/api/v1/admin/search:reindex",
                    &headers,
                    Some(&body),
                )
                .await
                .map_err(|mut e| {
                    if e.body["code"] == "forbidden" || e.exit == 5 {
                        e.body["hint"] = json!(
                            "A PAT with the `harness:admin` scope is needed for this command."
                        );
                    }
                    e
                })
        }
    }
}
