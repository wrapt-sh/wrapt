//! The `wrapt` command line (ADR-0012 item 10).
//!
//! [`run`] takes the arguments, the environment, the output streams and a token store, so tests
//! run whole commands in the process. The tool-shaped commands (`whoami`, `get`, `links`,
//! `tools`) speak stateless MCP over `POST /mcp` ([`mcp::request`]); `api` is plain REST. Both
//! paths decode answers the same way, so a problem or a tool error exits with the same code.
//!
//! Output: `json` is pretty-printed (two spaces); `ndjson` is one compact line per element of
//! `items` (or `tools`) and one line otherwise; `table` is aligned columns for `whoami`, `get`,
//! `links` and `tools list` and the JSON for everything else. Errors go to stderr as JSON.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod ab;
pub mod admin;
pub mod boards;
pub mod campaigns;
pub mod cli;
pub mod config;
pub mod crm;
pub mod entry;
pub mod exit;
pub mod http;
pub mod inbox;
pub mod login;
pub mod loops;
pub mod mail;
pub mod marketplace;
pub mod mcp;
pub mod meetings;
pub mod notes;
pub mod output;
pub mod plugin;
pub mod product;
pub mod projects;
pub mod revenue;
pub mod runner;
pub mod runner_lima;
pub mod runner_profiles;
pub mod runner_remote;
pub mod runner_setup;
pub mod seed;
pub mod server;
pub mod server_native;
pub mod ssh;
pub mod store;
pub mod tasks;
pub mod threads;
pub mod web;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use clap::Parser;
use reqwest::Method;
use serde_json::{Map, Value, json};

use crate::cli::{
    ApiArgs, Auth, Cli, Command, LinksArgs, LoginArgs, Refs, SearchArgs, ThreadCommand,
    ToolCallArgs, Tools,
};
pub use crate::config::{Browser, Env, Format, Server, SystemBrowser};
use crate::exit::CliError;
use crate::http::Client;
use crate::output::Shape;
use crate::runner::RunnerCommand;
pub use crate::store::{
    KeyringStore, MemoryStore, MigratingStore, Secret, TokenStore, UnavailableStore,
};

/// The version of this program: the release it was built for (`WRAPT_RELEASE` at build time, set by
/// the release workflow), else the crate's version. `wrapt server` runs the images of this version.
pub const VERSION: &str = version_of(option_env!("WRAPT_RELEASE"), env!("CARGO_PKG_VERSION"));

const fn version_of(release: Option<&'static str>, own: &'static str) -> &'static str {
    match release {
        Some(release) if !release.is_empty() => release,
        _ => own,
    }
}

/// Where output goes.
pub struct Io {
    /// Standard input: argument and Markdown sources named `-`, and secrets read from stdin.
    pub input: Box<dyn Read + Send>,
    /// Standard output.
    pub out: Box<dyn Write + Send>,
    /// Standard error.
    pub err: Box<dyn Write + Send>,
}

impl Io {
    /// The process's stdout and stderr.
    #[must_use]
    pub fn process() -> Self {
        Self {
            input: Box::new(std::io::stdin()),
            out: Box::new(std::io::stdout()),
            err: Box::new(std::io::stderr()),
        }
    }

    /// Replaces standard input with `bytes` (tests).
    #[must_use]
    pub fn with_stdin(mut self, bytes: Vec<u8>) -> Self {
        self.input = Box::new(std::io::Cursor::new(bytes));
        self
    }

    /// In-memory buffers and the handle to read them.
    #[must_use]
    pub fn capture() -> (Self, Captured) {
        let captured = Captured::default();
        (
            Self {
                input: Box::new(std::io::empty()),
                out: Box::new(captured.out.clone()),
                err: Box::new(captured.err.clone()),
            },
            captured,
        )
    }
}

/// A shared byte buffer.
#[derive(Debug, Clone, Default)]
pub struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a captured run printed.
#[derive(Debug, Clone, Default)]
pub struct Captured {
    out: Buffer,
    err: Buffer,
}

impl Captured {
    fn text(buffer: &Buffer) -> String {
        let bytes = buffer
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Everything written to stdout.
    #[must_use]
    pub fn stdout(&self) -> String {
        Self::text(&self.out)
    }

    /// Everything written to stderr.
    #[must_use]
    pub fn stderr(&self) -> String {
        Self::text(&self.err)
    }
}

/// Runs one command line and returns the process exit code. `args` starts with the program name.
pub async fn run<I, T>(args: I, env: Env, io: Io, store: &dyn TokenStore) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    ExitCode::from(run_code(args, env, io, store).await)
}

/// [`run`] with the exit code as a number.
pub async fn run_code<I, T>(args: I, env: Env, mut io: Io, store: &dyn TokenStore) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            let code = e.exit_code();
            let text = e.render().to_string();
            // `--help` and `--version` are output; usage errors are errors.
            let stream = if e.use_stderr() {
                &mut io.err
            } else {
                &mut io.out
            };
            let _ = stream.write_all(text.as_bytes());
            return u8::try_from(code).unwrap_or(2);
        }
    };
    // Runner tools work offline and have their own exit codes (conformance table).
    if let Command::Runner(
        command @ (RunnerCommand::Conformance(_)
        | RunnerCommand::ServeFake
        | RunnerCommand::Host(_)
        | RunnerCommand::Test(_)
        | RunnerCommand::Doctor(_)),
    ) = &cli.command
    {
        return runner::run(command, &mut io).await;
    }
    // The self-host driver needs no server and no token.
    if let Command::Server(command) = &cli.command {
        return server::run(command, &env, &mut io).await;
    }
    match execute(&cli, &env, &mut io, store).await {
        Ok(()) => 0,
        Err(error) => {
            let mut line = serde_json::to_string(&error.body).unwrap_or_default();
            line.push('\n');
            let _ = io.err.write_all(line.as_bytes());
            error.exit
        }
    }
}

fn print(io: &mut Io, format: Format, shape: Shape, value: &Value) {
    let text = output::render(format, shape, value);
    let _ = io.out.write_all(text.as_bytes());
}

async fn execute(
    cli: &Cli,
    env: &Env,
    io: &mut Io,
    store: &dyn TokenStore,
) -> Result<(), CliError> {
    // The removed verb: a pointer, before anything resolves a server or a token.
    if matches!(cli.command, Command::Project(_)) {
        return Err(projects::moved());
    }
    let format = config::resolve_format(cli.format, env)?;
    // An author packs a plugin on a computer that may know no server.
    if let Command::Plugin(plugin::Plugin::Pack(args)) = &cli.command {
        let packed = plugin::pack(args)?;
        print(io, format, Shape::Plain, &packed);
        return Ok(());
    }
    let server = config::resolve_server(cli.server.as_deref(), env)?;
    match &cli.command {
        Command::Auth(Auth::Login(args)) | Command::Login(args) => {
            login_command(args, env, io, store, &server, format).await
        }
        Command::Auth(Auth::Logout) => {
            let existed = store.delete(&server.origin)?;
            let doc = json!({"server": server.origin, "signed_out": existed});
            if format == Format::Table {
                let text = if existed {
                    format!("Signed out of {}.\n", server.origin)
                } else {
                    format!("No stored token for {}.\n", server.origin)
                };
                let _ = io.out.write_all(text.as_bytes());
            } else {
                print(io, format, Shape::Plain, &doc);
            }
            Ok(())
        }
        Command::Auth(Auth::Status) => {
            let source = if env.var("WRAPT_TOKEN").is_some() {
                Some("environment")
            } else if store.get(&server.origin)?.is_some() {
                Some("keychain")
            } else {
                None
            };
            // Only whether a token exists, never the token.
            if format == Format::Table {
                let text = match source {
                    Some(source) => format!("{}: signed in (token from {source})\n", server.origin),
                    None => format!("{}: not signed in\n", server.origin),
                };
                let _ = io.out.write_all(text.as_bytes());
            } else {
                let doc = json!({"server": server.origin, "signed_in": source.is_some(), "source": source});
                print(io, format, Shape::Plain, &doc);
            }
            Ok(())
        }
        Command::Thread(ThreadCommand::Connect(command)) => {
            ssh::execute(command, env, io, store, server).await
        }
        Command::Thread(ThreadCommand::Open(args)) => threads::open(args, env, io, &server),
        Command::Tasks(tasks::Tasks::Open(args)) => {
            tasks::open(&args.key, &server, env, io);
            Ok(())
        }
        Command::Crm(crm::Crm::Export(args)) => {
            let token = config::resolve_token(env, store, &server)?;
            let client = Client::new(server, token)?.with_sandbox_from(env);
            let bytes = crm::export(args, &client).await?;
            io.out
                .write_all(&bytes)
                .map_err(|e| CliError::failure(format!("cannot write export: {e}")))
        }
        Command::Notes(notes::Notes::Export(args)) => {
            let token = config::resolve_token(env, store, &server)?;
            let client = Client::new(server, token)?.with_sandbox_from(env);
            let bytes = notes::export(args, &client).await?;
            io.out
                .write_all(&bytes)
                .map_err(|e| CliError::failure(format!("cannot write export: {e}")))
        }
        Command::Boards(boards::Boards::Export(args)) => {
            let token = config::resolve_token(env, store, &server)?;
            let client = Client::new(server, token)?.with_sandbox_from(env);
            let bytes = boards::export(args, &client).await?;
            io.out
                .write_all(&bytes)
                .map_err(|e| CliError::failure(format!("cannot write export: {e}")))
        }
        other => {
            let token = config::resolve_token(env, store, &server)?;
            // The setup commands touch the machine: no login, nothing is touched.
            if token.is_none()
                && matches!(
                    other,
                    Command::Runner(RunnerCommand::Lima(_) | RunnerCommand::Remote(_))
                )
            {
                return Err(CliError::new(
                    "unauthenticated",
                    format!("not signed in to {}", server.origin),
                    false,
                    Some(
                        "run `wrapt login` first; the setup commands change nothing without a login",
                    ),
                ));
            }
            let client = Client::new(server, token)?
                .with_sandbox_from(env)
                .with_project(config::resolve_project(cli.project.as_deref(), env));
            if let Command::Runner(command @ (RunnerCommand::Lima(_) | RunnerCommand::Remote(_))) =
                other
            {
                return runner_setup::run(command, env, &client, io).await;
            }
            let (shape, value) = if let Command::Runner(command) = other {
                runner_profiles::run(command, cli.project.as_deref(), &client, io).await?
            } else {
                remote(other, &client, io).await?
            };
            // `--json` of the threads commands forces JSON whatever the format.
            let format = if threads::wants_json(other)
                || ab::wants_json(other)
                || runner_profiles::wants_json(other)
            {
                Format::Json
            } else if let Command::Admin(command) = other {
                let asked = cli.format.is_some() || env.var("WRAPT_FORMAT").is_some();
                admin::format_for(command, asked, format)
            } else {
                format
            };
            print(io, format, shape, &value);
            Ok(())
        }
    }
}

async fn login_command(
    args: &LoginArgs,
    env: &Env,
    io: &mut Io,
    store: &dyn TokenStore,
    server: &Server,
    format: Format,
) -> Result<(), CliError> {
    store.check_writable()?;
    let options = login::LoginOptions {
        server,
        no_browser: args.no_browser,
        timeout: env.login_timeout,
        browser: env.browser.as_ref(),
    };
    let mut announce = |url: &str, show: bool| {
        if show {
            // The URL is the product of `--no-browser` (or of a browser that would not start).
            let text = format!("Open this URL in your browser to sign in:\n{url}\n");
            let _ = io.out.write_all(text.as_bytes());
        } else if format == Format::Table {
            // Progress for a person; machine formats keep stderr for the error document.
            let text = "Opening your browser to sign in. Waiting for you to approve there...\n";
            let _ = io.err.write_all(text.as_bytes());
        }
    };
    let token = login::login(&options, &mut announce).await?;
    store.set(&server.origin, &token)?;
    if format == Format::Table {
        let _ = io
            .out
            .write_all(format!("Signed in to {}.\n", server.origin).as_bytes());
    } else {
        print(
            io,
            format,
            Shape::Plain,
            &json!({"server": server.origin, "signed_in": true}),
        );
    }
    Ok(())
}

fn object(raw: &str, what: &str) -> Result<Value, CliError> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|e| CliError::usage(format!("{what} is not valid JSON: {e}")))?;
    Ok(value)
}

fn read_file(path: &str) -> Result<String, CliError> {
    std::fs::read_to_string(path).map_err(|e| CliError::usage(format!("cannot read `{path}`: {e}")))
}

async fn remote(
    command: &Command,
    client: &Client,
    io: &mut Io,
) -> Result<(Shape, Value), CliError> {
    match command {
        Command::Whoami => Ok((Shape::Whoami, client.tool("wrapt.whoami", json!({})).await?)),
        Command::Get(args) | Command::Refs(Refs::Resolve(args)) => Ok((
            Shape::Get,
            client.tool("wrapt.get", json!({"refs": args.refs})).await?,
        )),
        Command::Links(args) => Ok((
            Shape::Links,
            client.tool("links.list", links_args(args)).await?,
        )),
        Command::Tools(Tools::List) => {
            Ok((Shape::Tools, client.mcp("tools/list", json!({})).await?))
        }
        Command::Tools(Tools::Call(args)) => Ok((Shape::Plain, tools_call(args, client).await?)),
        Command::Admin(command) => Ok((admin::shape(command), admin::run(command, client).await?)),
        Command::Seed(command) => Ok((Shape::Plain, seed::run(command, client).await?)),
        Command::Api(args) => Ok((Shape::Plain, api(args, client).await?)),
        Command::Search(args) => Ok((Shape::Plain, search(args, client).await?)),
        threads if threads::handles(threads) => threads::remote(threads, client, io).await,
        Command::Loop(command) => loops::run(command, client).await,
        Command::Project(_) => Err(projects::moved()),
        Command::Tasks(command) => tasks::run(command, client, &mut *io.input).await,
        Command::Notes(command) => notes::run(command, client, &mut *io.input).await,
        Command::Boards(command) => boards::run(command, client, &mut *io.input).await,
        Command::Meetings(command) => meetings::run(command, client).await,
        Command::Product(command) => product::run(command, client, &mut *io.input).await,
        Command::Web(command) => web::run(command, client).await,
        Command::Inbox(command) => inbox::run(command, client).await,
        Command::Campaigns(command) => campaigns::run(command, client, &mut *io.input).await,
        Command::Crm(command) => crm::run(command, client).await,
        Command::Ab(command) => ab::run(command, client, &mut *io.input).await,
        Command::Mail(command) => mail::run(command, client, &mut *io.input).await,
        Command::Marketplace(command) => marketplace::run(command, client).await,
        Command::Plugin(command) => plugin::run(command, client).await,
        Command::Revenue(command) => revenue::run(command, client).await,
        Command::Auth(_)
        | Command::Login(_)
        | Command::Thread(_)
        | Command::Pool(_)
        | Command::Runner(_)
        | Command::Server(_) => Err(CliError::failure("not a remote command")),
    }
}

fn links_args(args: &LinksArgs) -> Value {
    let mut map = Map::new();
    map.insert("ref".to_owned(), Value::from(args.reference.clone()));
    if let Some(direction) = args.direction {
        map.insert("direction".to_owned(), Value::from(direction.as_str()));
    }
    if let Some(kind) = &args.kind {
        map.insert("kind".to_owned(), Value::from(kind.clone()));
    }
    if let Some(limit) = args.limit {
        map.insert("limit".to_owned(), Value::from(limit));
    }
    if let Some(cursor) = &args.cursor {
        map.insert("cursor".to_owned(), Value::from(cursor.clone()));
    }
    Value::Object(map)
}

async fn tools_call(args: &ToolCallArgs, client: &Client) -> Result<Value, CliError> {
    let raw = match (&args.args, &args.args_file) {
        (Some(raw), _) => Some(raw.clone()),
        (None, Some(path)) => Some(read_file(path)?),
        (None, None) => None,
    };
    let arguments = match raw {
        Some(raw) => object(&raw, "--args")?,
        None => json!({}),
    };
    if !arguments.is_object() {
        return Err(CliError::usage("the tool arguments must be a JSON object"));
    }
    client.tool(&args.name, arguments).await
}

pub(crate) fn idempotency_key() -> Result<String, CliError> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| CliError::failure(format!("no source of randomness: {e}")))?;
    Ok(format!(
        "cli-{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

fn search_path(args: &SearchArgs, project: Option<&str>) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("q", &args.query);
    if let Some(kinds) = &args.kinds {
        query.append_pair("kinds", kinds);
    }
    if let Some(limit) = args.limit {
        query.append_pair("limit", &limit.to_string());
    }
    if let Some(project) = project {
        query.append_pair("project", project);
    }
    format!("/api/v1/search?{}", query.finish())
}

async fn search(args: &SearchArgs, client: &Client) -> Result<Value, CliError> {
    let path = search_path(args, client.project());
    client.api(&Method::GET, &path, &[], None).await
}

async fn api(args: &ApiArgs, client: &Client) -> Result<Value, CliError> {
    let method = Method::from_bytes(args.method.to_ascii_uppercase().as_bytes())
        .ok()
        .filter(|m| {
            matches!(
                *m,
                Method::GET | Method::POST | Method::PUT | Method::PATCH | Method::DELETE
            )
        })
        .ok_or_else(|| CliError::usage("the method must be GET, POST, PUT, PATCH or DELETE"))?;
    let mut chars = args.path.chars();
    let one_slash = chars.next() == Some('/') && !matches!(chars.next(), Some('/' | '\\'));
    if !one_slash || args.path.contains('\\') {
        return Err(CliError::usage(
            "the path must start with a single `/` and contain no backslash",
        ));
    }
    let mut headers = Vec::new();
    for raw in &args.headers {
        let (name, value) = raw
            .split_once(':')
            .map(|(n, v)| (n.trim(), v.trim()))
            .filter(|(n, _)| !n.is_empty())
            .ok_or_else(|| {
                CliError::usage(format!("`{raw}` is not a header, use `Name: value`"))
            })?;
        headers.push((name.to_owned(), value.to_owned()));
    }
    if method == Method::POST
        && !headers
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case("idempotency-key"))
    {
        headers.push(("Idempotency-Key".to_owned(), idempotency_key()?));
    }
    let body = match (&args.data, &args.data_file) {
        (Some(raw), _) => Some(object(raw, "--data")?),
        (None, Some(path)) => Some(object(&read_file(path)?, "--data-file")?),
        (None, None) => None,
    };
    client
        .api(&method, &args.path, &headers, body.as_ref())
        .await
}

#[cfg(test)]
mod tests {
    use super::version_of;

    #[test]
    fn a_release_build_carries_the_release_version_and_any_other_build_the_crate_version() {
        assert_eq!(version_of(Some("0.2.0-rc.1"), "0.1.0"), "0.2.0-rc.1");
        assert_eq!(version_of(None, "0.1.0"), "0.1.0");
        assert_eq!(version_of(Some(""), "0.1.0"), "0.1.0");
    }
}
