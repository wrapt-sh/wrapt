use serde_json::{Value, json};
use std::{io::Write, path::Path, process::Stdio};
use tokio::{io::BufReader, net::UnixStream};

pub fn run() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(driver());
}

fn log(value: &Value) {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(".wrapt/fake-log.jsonl")
        .unwrap();
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    f.write_all(&bytes).unwrap();
}

async fn emit(stream: &mut tokio::net::unix::OwnedWriteHalf, value: Value) {
    use tokio::io::AsyncWriteExt;
    stream
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
}

async fn driver() {
    let config: Value = std::fs::read(".wrapt/fake.json")
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(json!({}));
    let cwd = std::env::current_dir().unwrap();
    let _ = std::fs::remove_file(".wrapt/fake.sock");
    let control = tokio::net::UnixListener::bind(".wrapt/fake.sock").unwrap();
    let mut term =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
    let socket = UnixStream::connect(std::env::var_os("WRAPT_THREADD_SOCKET").unwrap())
        .await
        .unwrap();
    let (read, mut write) = socket.into_split();
    let mut read = wrapt_threadd::socket::LineReader::new(BufReader::new(read));
    let attempts = std::fs::read_to_string(".wrapt/fake-log.jsonl")
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("\"attempt\":true"))
        .count();
    log(&json!({"attempt":true}));
    if config["fail_handshakes"]
        .as_u64()
        .is_some_and(|n| attempts < usize::try_from(n).unwrap())
    {
        return;
    }
    if config["no_hello"] == true {
        std::future::pending::<()>().await;
    }
    let nonce = std::env::var("WRAPT_DRIVER_NONCE").unwrap();
    emit(&mut write, json!({"t":"hello","nonce":if config["bad_nonce"] == true {"wrong"} else {&nonce},"version":"fake-1","agent":null})).await;
    loop {
        tokio::select! {
            line = read.next_line() => {
                let Some(bytes) = line.unwrap() else {return;};
                let command: Value = serde_json::from_slice(&bytes).unwrap();
                log(&command);
                match command["t"].as_str().unwrap() {
                    "start" => {
                        let codex = std::env::var_os("FAKE_CODEX_AUTH_FILE")
                            .and_then(|path| std::fs::read_to_string(path).ok());
                        let claude = std::env::var("CLAUDE_CODE_OAUTH_TOKEN").ok();
                        log(&json!({"launch":true,
                            "seat_a":claude.as_deref()==Some("fictional-claude-seat") || codex.as_deref()==Some(r#"{"token":"fictional-codex-seat"}"#),
                            "seat_b":claude.as_deref()==Some("fictional-seat-b") || codex.as_deref()==Some(r#"{"token":"fictional-seat-b"}"#),
                            "owner_b":std::env::var("ACME_API_TOKEN").ok().as_deref()==Some("fictional-owner-b")
                        }));
                        let session = command["session"].as_str().unwrap_or("fictional-codex-thread");
                        let agent = command["agent"].as_str().unwrap();
                        if config["no_session_file"] != true {
                            let path = if agent == "claude" {
                                cwd.parent().unwrap().join(format!("home/.claude/projects/-workspace/{session}.jsonl"))
                            } else {
                                cwd.parent().unwrap().join(format!("home/.codex/sessions/2026/10/25/rollout-example-{session}.jsonl"))
                            };
                            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                            // `leak` stands in for an agent that printed credentials (`env`, a prompt
                            // injection): the values land in its session file and its events.
                            let leak = config["leak"].as_array().map(|v| v.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "));
                            let body = match &leak {
                                Some(values) => format!("fictional session\n{{\"type\":\"tool_result\",\"content\":\"{values}\"}}\n"),
                                None => "fictional session\n".to_string(),
                            };
                            std::fs::write(path, body).unwrap();
                        }
                        if config["crash_on_start"] == true {std::process::exit(23);}
                        emit(&mut write, json!({"t":"session","session_id":session})).await;
                        let env = |key: &str, expected: &str| std::env::var(key).ok().as_deref() == Some(expected);
                        // Only predicates leave the child. Credential values and the nonce are
                        // never copied into an event, log or fixture file.
                        emit(&mut write, json!({"t":"event","event":{
                            "event_id":"0190a1b2-0000-7000-8000-000000000aaa", "kind":"system", "turn":null,
                            "data":{"code":"fake.environment",
                              "claude_seat":env("CLAUDE_CODE_OAUTH_TOKEN","fictional-claude-seat"),
                              "api_key":env("ANTHROPIC_API_KEY","fictional-api-key"),
                              "harness":std::env::var_os("WRAPT_TOKEN").is_some(),
                              "acme":env("ACME_API_TOKEN","fictional-acme-token"),
                              "nonce_valid":nonce.len()==64 && nonce.bytes().all(|c|c.is_ascii_hexdigit()),
                              "home":std::env::var("HOME").ok(), "user":std::env::var("USER").ok(),
                              "logname":std::env::var("LOGNAME").ok(),"path":std::env::var("PATH").ok(),
                              "claude_home":std::env::var("CLAUDE_CONFIG_DIR").ok(),"codex_home":std::env::var("CODEX_HOME").ok(),
                              "mise_data_dir":std::env::var("MISE_DATA_DIR").ok(),
                              "shell":std::env::var("SHELL").ok(),"lang":std::env::var("LANG").ok(),
                              "endpoints":env("FICTIONAL_ENDPOINT","http://localhost:1234"),
                              "identity":std::fs::read_to_string("/proc/self/status").ok().map(|s|s.lines().filter(|l|l.starts_with("Uid:")||l.starts_with("Gid:")||l.starts_with("Groups:")).collect::<Vec<_>>().join("\n")),
                              "parent_leak":std::env::vars_os().any(|(k,_)|k.to_string_lossy().starts_with("WRAPT_TEST_") || k.to_string_lossy().starts_with("CARGO_"))
                            }}})).await;
                        if let Some(values) = config["leak"].as_array().map(|v| v.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")) {
                            for (id, kind, key) in [
                                ("0190a1b2-0000-7000-8000-000000000b01", "tool.output", "output"),
                                ("0190a1b2-0000-7000-8000-000000000b02", "message.agent", "text"),
                            ] {
                                emit(&mut write, json!({"t":"event","event":{
                                    "event_id":id, "kind":kind, "turn":null,
                                    "data":{key:format!("env shows {values}")}}})).await;
                            }
                        }
                        emit(&mut write,json!({"t":"state","busy":config["busy_on_start"]==true})).await;
                        // OpenCode's console (OS5c-2): the driver says how its terminal starts.
                        if command["console"].is_string() {
                            if let Some(ms)=config["console_delay_ms"].as_u64() {
                                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                            }
                            let line = if let Some(why) = config["console_fails"].as_str() {
                                json!({"t":"error","code":"console_failed","message":why})
                            } else {
                                json!({"t":"console","argv":["/opt/fictional/opencode","--session",session],"cwd":"/fictional/terminal","env":{"OPENCODE_SERVER_PASSWORD":"fictional-guard"}})
                            };
                            emit(&mut write,line).await;
                        }
                    },
                    "stop" if config["ignore_stop"] != true => {
                        log(&json!({"credential_present_at_stop":Path::new(&std::env::var("FAKE_CREDENTIAL_FILE").unwrap_or_default()).exists()}));
                        if config["final_events"]==true {
                            use tokio::io::AsyncWriteExt;
                            let mut bytes=Vec::new();
                            for n in 0..32 {
                                bytes.extend(format!("{}\n",json!({"t":"event","event":{"event_id":uuid::Uuid::new_v4(),"kind":"system","data":{"code":"fake.final","n":n}}})).as_bytes());
                            }
                            write.write_all(&bytes).await.unwrap();
                        }
                        // The driver's last words about a console: what it read at the end, then "all sent".
                        if let Some(lines)=config["console_end"].as_array() {
                            let start=std::fs::read_to_string(".wrapt/fake-log.jsonl").unwrap().lines().rev()
                                .map(|l|serde_json::from_str::<Value>(l).unwrap()).find(|l|l["t"]=="start").unwrap();
                            if let Some(id)=start["console"].as_str() {
                                for line in lines {
                                    let mut line=line.clone();
                                    line["console"]=id.into();
                                    emit(&mut write,line).await;
                                }
                            }
                        }
                        emit(&mut write,json!({"t":"stopped"})).await;
                        return;
                    },
                    _=>{}
                }
            },
            incoming = control.accept() => {
                let (stream,_) = incoming.unwrap();
                let mut lines = wrapt_threadd::socket::LineReader::new(BufReader::new(stream));
                let action: Value = serde_json::from_slice(&lines.next_line().await.unwrap().unwrap()).unwrap();
                if action["crash"]==true {std::process::exit(24);}
                if action["disconnect"]==true {
                    drop(write);
                    std::future::pending::<()>().await;
                    return;
                }
                emit(&mut write, action).await;
            },
            _ = term.recv() => {
                log(&json!({"signal":"SIGTERM"}));
                if config["ignore_term"]!=true {return;}
            }
        }
    }
}

/// The libtest name of the test `function` of the module `module` (a caller's `module_path!()`):
/// the module path without the crate root, then the function name. This helper is shared by
/// `g5a` and `g6`, so its own `module_path!()` cannot name the caller; the caller passes its own.
pub fn qualified(module: &str, function: &str) -> String {
    match module.split_once("::") {
        Some((_, module)) => format!("{module}::{function}"),
        None => function.to_owned(),
    }
}

/// The driver command that re-runs this test executable for the entry point `fake_driver`
/// (the caller's `qualified(module_path!(), "fake_driver")`).
pub fn child_command(fake_driver: &str) -> String {
    format!(
        "{} --exact {fake_driver} --nocapture",
        std::env::current_exe().unwrap().display()
    )
}

/// Re-runs this test executable for the probe test `probe` (the caller's
/// `qualified(module_path!(), "environment_probe")`) and checks that it ran exactly that one test.
pub fn isolated_probe(probe: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", probe, "--nocapture"])
        .env("WRAPT_TEST_PARENT_SECRET", "fictional-parent-secret")
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("running 1 test\n") && stdout.contains("1 passed"),
        "the child did not run exactly one test (`{probe}`):\n{stdout}"
    );
}
