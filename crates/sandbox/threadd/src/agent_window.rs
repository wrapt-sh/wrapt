//! Local agent-window placeholder and its requests to the driver owner, without telemetry.
use crate::{
    Error,
    socket::{self, LineReader},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::Path,
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream};

/// Human-facing placeholder text; entity IDs never appear in the window.
#[must_use]
pub fn text(driver: &str, agent: &str) -> String {
    if driver == "none" {
        "No agent is running.".into()
    } else {
        format!(
            "Chat has the agent ({}). Press Enter to continue in console.",
            agent_name(agent)
        )
    }
}

/// What the agent window says while a switch to the console waits for the chat's turn to end.
#[must_use]
pub fn waiting_text(agent: &str) -> String {
    format!(
        "{} is finishing its turn in chat. It continues here when the turn ends.",
        agent_name(agent)
    )
}

/// The agent's name as people read it.
fn agent_name(agent: &str) -> &'static str {
    match agent {
        "codex" => "Codex",
        "opencode" => "OpenCode",
        _ => "Claude Code",
    }
}

/// The note a loop run's window shows instead of offering the console (ADR-0052).
#[must_use]
pub fn loop_run_text() -> &'static str {
    "This thread is a loop run: its agent works unattended in chat."
}

/// One local JSON request. Status is bounded; a switch waits for the actual turn boundary.
///
/// # Errors
/// Returns I/O, timeout or malformed response failures without copying the response text.
pub async fn request(run_dir: &Path, value: Value) -> Result<Value, Error> {
    let switching = value["t"] == "switch_driver";
    let exchange = async {
        let mut stream = UnixStream::connect(run_dir.join("threadd.sock")).await?;
        socket::write_json(&mut stream, &value).await?;
        let line = LineReader::new(BufReader::new(stream))
            .next_line()
            .await?
            .ok_or_else(|| Error::Message("agent-window request failed".into()))?;
        serde_json::from_slice(&line)
            .map_err(|_| Error::Message("agent-window response invalid".into()))
    };
    if switching {
        exchange.await
    } else {
        tokio::time::timeout(Duration::from_secs(5), exchange)
            .await
            .map_err(|_| Error::Message("agent-window request timed out".into()))?
    }
}

/// Run the placeholder. Enter asks the supervisor to switch; it does not launch an agent itself.
///
/// # Errors
/// Returns unavailable socket, failed switch or terminal I/O failures.
pub fn run(run_dir: &Path, input: &mut impl BufRead, output: &mut impl Write) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let status = runtime.block_on(request(run_dir, json!({"t":"agent_window"})))?;
    let driver = status["driver"].as_str().unwrap_or("none");
    if status["loop_run"] == true && driver != "none" {
        writeln!(output, "{}", loop_run_text())?;
        output.flush()?;
        return Ok(());
    }
    let agent = status["agent"].as_str().unwrap_or("claude");
    if status["waiting"] == true && driver != "none" {
        // A switch to the console is under way: it asks for nothing more (OS5c-3 D1), and stays
        // in the pane until threadd replaces it (tmux keeps an exited pane and prints "Pane is
        // dead" under the text). Enter is ignored.
        writeln!(output, "{}", waiting_text(agent))?;
        output.flush()?;
        let mut line = String::new();
        while input.read_line(&mut line)? != 0 {
            line.clear();
        }
        return Ok(());
    }
    writeln!(output, "{}", text(driver, agent))?;
    output.flush()?;
    if driver == "none" {
        return Ok(());
    }
    let mut line = String::new();
    if input.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let result = runtime.block_on(request(
        run_dir,
        json!({"t":"switch_driver","to":"console","interrupt":false}),
    ))?;
    if result["outcome"] != "ok" {
        return Err(Error::Message("agent-window switch failed".into()));
    }
    Ok(())
}
