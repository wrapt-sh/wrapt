//! Fast image hooks: local deny rules, then the daemon socket, then the AG1 spool.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Hook input for the G5 supervisor. Payloads may contain tool input; never log them.
#[derive(Clone, Serialize, Deserialize)]
pub struct HookEvent {
    /// Claude event name or `codex-notify`.
    pub event: String,
    /// Parsed JSON, or the original text when it was not JSON.
    pub payload: Value,
}

/// Run a hook with a process-wide I/O budget, including a stalled stdin or spool.
/// Denials use Claude's JSON decision on stdout (a successful hook exit).
pub fn run(args: &[String]) {
    let args = args.to_vec();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    // The main thread never joins an I/O worker: returning from main also ends blocked workers.
    let _ = std::thread::Builder::new()
        .name("hook".into())
        .spawn(move || {
            let _ = tx.send(dispatch(&args));
        });
    if let Ok(Some(deny)) = rx.recv_timeout(Duration::from_millis(175)) {
        let _ = writeln!(std::io::stdout(), "{deny}");
    }
}

fn dispatch(args: &[String]) -> Option<Value> {
    let event = args.get(1).map_or("unknown", String::as_str);
    let run_dir = option(args, "--run-dir")
        .map(PathBuf::from)
        .or_else(|| wrapt_core::legacy_env::var_os("WRAPT_THREADD_RUN_DIR").map(PathBuf::from))
        .unwrap_or_else(|| "/run/wrapt/threadd".into());
    let thread_json = option(args, "--thread-json")
        .map(PathBuf::from)
        .or_else(|| wrapt_core::legacy_env::var_os("WRAPT_THREADD_THREAD_JSON").map(PathBuf::from))
        .unwrap_or_else(|| "/run/wrapt/thread.json".into());
    let raw = if event == "codex-notify" {
        args.get(2..)
            .and_then(|a| a.last())
            .cloned()
            .unwrap_or_default()
    } else {
        let mut input = String::new();
        let _ = std::io::stdin().read_to_string(&mut input);
        input.trim_end_matches('\n').to_owned()
    };
    let payload = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
    if event == "PreToolUse" {
        let binding: Value = std::fs::read(&thread_json)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        if let Some(reason) = denial(&payload, &binding) {
            return Some(
                json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":reason}}),
            );
        }
    }
    let envelope = json!({"t":"hook","event":event,"payload":payload});
    let sent = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .ok()
        .is_some_and(|rt| {
            rt.block_on(async {
                tokio::time::timeout(Duration::from_millis(100), async {
                    let mut stream =
                        tokio::net::UnixStream::connect(run_dir.join("threadd.sock")).await?;
                    crate::socket::write_json(&mut stream, &envelope).await
                })
                .await
                .is_ok_and(|r| r.is_ok())
            })
        });
    if !sent {
        let spool = wrapt_core::legacy_env::var_os("WRAPT_THREADD_STUB_SPOOL")
            .map_or_else(|| PathBuf::from("/run/wrapt/threadd-stub"), PathBuf::from);
        let _ = std::fs::create_dir_all(&spool);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(spool.join("hooks.jsonl"))
        {
            let line = format!("{}\n", json!({"event":event,"payload":payload}));
            let _ = file.write_all(line.as_bytes());
        }
    }
    None
}

fn option<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|a| a[0] == flag)
        .map(|a| a[1].as_str())
}

/// Evaluate only the two local PreToolUse rules. No network or daemon is needed.
#[must_use]
pub fn denial(payload: &Value, binding: &Value) -> Option<&'static str> {
    let tool = payload["tool_name"].as_str().unwrap_or("");
    let input = &payload["tool_input"];
    let cwd = payload["cwd"].as_str().unwrap_or("/");
    if matches!(tool, "Write" | "Edit" | "MultiEdit")
        && input["file_path"]
            .as_str()
            .is_some_and(|p| protected(p, cwd))
    {
        return Some("Wrapt-managed Claude configuration cannot be changed");
    }
    if tool != "Bash" {
        return None;
    }
    let command = input["command"].as_str().unwrap_or("");
    let mut branches = vec!["main", "master"];
    if let Some(b) = binding["base_branch"].as_str() {
        branches.push(b);
    }
    if let Some(repos) = binding["repos"].as_array() {
        branches.extend(repos.iter().filter_map(|r| r["base_branch"].as_str()));
    }
    shell_denial(command, cwd, &branches, 0)
}

fn protected(path: &str, cwd: &str) -> bool {
    let mut clean = PathBuf::new();
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        Path::new(cwd).join(path)
    };
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                clean.pop();
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    clean.starts_with("/etc/claude-code")
}

// A deliberately small shell lexer: quotes/escapes remain single arguments, while redirects,
// pipelines and command separators get their own tokens. It does not execute or expand input.
struct ShellCommand {
    args: Vec<String>,
    redirects: Vec<usize>,
}

fn words(command: &str) -> Vec<ShellCommand> {
    let mut commands = Vec::new();
    let mut argv = Vec::new();
    let mut redirects = Vec::new();
    let mut token = String::new();
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && quote != Some('\'') {
            if let Some(next) = chars.next()
                && next != '\n'
            {
                token.push(next);
            }
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else {
                token.push(c);
            }
            continue;
        }
        if matches!(c, '\'' | '"') {
            quote = Some(c);
            continue;
        }
        if matches!(c, ';' | '|' | '&' | '\n') {
            if !token.is_empty() {
                argv.push(std::mem::take(&mut token));
            }
            if !argv.is_empty() {
                commands.push(ShellCommand {
                    args: std::mem::take(&mut argv),
                    redirects: std::mem::take(&mut redirects),
                });
            }
        } else if c == '>' {
            if !token.is_empty() {
                argv.push(std::mem::take(&mut token));
            }
            if chars.peek() == Some(&'>') {
                chars.next();
            }
            redirects.push(argv.len());
            argv.push(">".into());
        } else if c.is_whitespace() {
            if !token.is_empty() {
                argv.push(std::mem::take(&mut token));
            }
        } else {
            token.push(c);
        }
    }
    if !token.is_empty() {
        argv.push(token);
    }
    if !argv.is_empty() {
        commands.push(ShellCommand {
            args: argv,
            redirects,
        });
    }
    commands
}

fn shell_denial(command: &str, cwd: &str, branches: &[&str], depth: usize) -> Option<&'static str> {
    if depth > 4 {
        return None;
    }
    for parsed in words(command) {
        let args = parsed.args;
        if parsed
            .redirects
            .iter()
            .any(|i| args.get(i + 1).is_some_and(|target| protected(target, cwd)))
        {
            return Some("Wrapt-managed Claude configuration cannot be changed");
        }
        let Some(program) = args.iter().position(|a| {
            !a.contains('=')
                && !matches!(a.as_str(), "sudo" | "env" | "command" | "exec")
                && !a.starts_with('-')
        }) else {
            continue;
        };
        let name = Path::new(&args[program])
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let tail = &args[program + 1..];
        let writes = match name {
            "tee" => tail
                .iter()
                .any(|p| !p.starts_with('-') && protected(p, cwd)),
            "cp" | "mv" | "install" => {
                let target = tail
                    .windows(2)
                    .find(|w| matches!(w[0].as_str(), "-t" | "--target-directory"))
                    .map(|w| w[1].as_str())
                    .or_else(|| {
                        tail.iter()
                            .find_map(|a| a.strip_prefix("--target-directory="))
                    })
                    .or_else(|| {
                        tail.iter()
                            .find_map(|a| a.strip_prefix("-t").filter(|a| !a.is_empty()))
                    })
                    .or_else(|| tail.last().map(String::as_str));
                target.is_some_and(|p| protected(p, cwd))
            }
            "sed" => {
                tail.iter()
                    .any(|p| p == "-i" || p.starts_with("-i") || p.starts_with("--in-place"))
                    && tail.iter().any(|p| protected(p, cwd))
            }
            _ => false,
        };
        if writes {
            return Some("Wrapt-managed Claude configuration cannot be changed");
        }
        if matches!(name, "sh" | "bash" | "zsh")
            && let Some(script) = tail
                .windows(2)
                .find(|w| w[0] == "-c")
                .map(|w| w[1].as_str())
            && let Some(reason) = shell_denial(script, cwd, branches, depth + 1)
        {
            return Some(reason);
        }
        if name == "git" && force_default_push(tail, branches) {
            return Some("Force-pushing a repository default branch is not allowed");
        }
    }
    None
}

fn force_default_push(args: &[String], branches: &[&str]) -> bool {
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if matches!(arg.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree") {
            index += 2;
        } else if arg.starts_with('-') {
            index += 1;
        } else {
            break;
        }
    }
    if args.get(index).map(String::as_str) != Some("push") {
        return false;
    }
    let tail = &args[index + 1..];
    let forced = tail.iter().any(|s| {
        s == "--force"
            || s == "--force-with-lease"
            || s.starts_with("--force-with-lease=")
            || (!s.starts_with("--") && s.starts_with('-') && s.contains('f'))
    });
    let all = tail
        .iter()
        .any(|s| matches!(s.as_str(), "--all" | "--mirror"));
    if all && (forced || tail.iter().any(|s| s == "--mirror")) {
        return true;
    }
    let mut positionals = Vec::new();
    let mut skip = false;
    let mut has_remote = false;
    for s in tail {
        if skip {
            skip = false;
            continue;
        }
        if matches!(
            s.as_str(),
            "--repo" | "--receive-pack" | "--exec" | "-o" | "--push-option"
        ) {
            skip = true;
            if s == "--repo" {
                has_remote = true;
            }
            continue;
        }
        if s.starts_with("--repo=") {
            has_remote = true;
            continue;
        }
        if s.starts_with('-') {
            continue;
        }
        positionals.push(s.as_str());
    }
    let refs = if has_remote {
        positionals.as_slice()
    } else {
        positionals.get(1..).unwrap_or_default()
    };
    if refs.is_empty() && tail.iter().any(|a| a == "--tags") {
        return false;
    }
    if refs.is_empty() {
        return forced;
    }
    refs.iter().any(|r| {
        let plus = r.starts_with('+');
        if !forced && !plus {
            return false;
        }
        let r = r.trim_start_matches('+');
        let dest = r.split_once(':').map_or(r, |(_, dest)| dest);
        let dest = dest.strip_prefix("refs/heads/").unwrap_or(dest);
        branches.contains(&dest) || dest.contains('*') || dest == "HEAD"
    })
}
