//! The AI tools with fake programs: shell scripts stand in for the login shell, `script`,
//! `claude`, `codex` and `opencode` (as the native server's tests write a fake `postgres`). Every
//! key and token here is fictional.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;

/// A token of the right shape (fictional).
const TOKEN: &str = "sk-ant-oat01-Fict1onal_Token-Value_42";

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let rig = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(rig.bin()).unwrap();
        std::fs::create_dir_all(rig.home()).unwrap();
        std::fs::create_dir_all(rig.data()).unwrap();
        // script(1) without a terminal: runs the command it was given, in both forms.
        rig.script(
            &rig.dir.path().join("script"),
            "if [ \"$1\" = \"-qec\" ]; then exec /bin/sh -c \"$2\"; fi\nshift 2\nexec \"$@\"",
        );
        rig
    }
    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }
    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }
    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }
    /// A file the fakes write what they saw into.
    fn note(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn read_note(&self, name: &str) -> String {
        std::fs::read_to_string(self.note(name)).unwrap_or_default()
    }
    fn script(&self, path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let text = format!("#!/bin/sh\n{body}\n");
        #[cfg(not(unix))]
        std::fs::write(path, text).unwrap();
        // Another process writes the file: were it open for writing here while another test starts
        // a program, that program would hold it for a moment, and Linux refuses to run a file
        // somebody has open for writing.
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::process::{Command, Stdio};
            let mut writer = Command::new("/bin/sh")
                .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
                .arg(path)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = writer.stdin.take().unwrap();
            input.write_all(text.as_bytes()).unwrap();
            drop(input);
            assert!(writer.wait().unwrap().success());
        }
    }
    /// A login shell whose `PATH` is `bin/` and the system's own directories (after a greeting, as
    /// profiles print one), so nothing installed on the computer running the tests is found.
    fn login_shell(&self) -> PathBuf {
        let path = self.dir.path().join("login-sh");
        self.script(
            &path,
            &format!(
                "echo 'Welcome back'\nPATH=\"{}:/usr/bin:/bin\"\nexport PATH\n[ \"$1\" = \"-lc\" ] || exit 2\neval \"$2\"",
                self.bin().display()
            ),
        );
        path
    }
    fn config(&self) -> Config {
        Config {
            shell: None,
            home: Some(self.home()),
            system_places: vec![],
            base_path: std::env::var_os("PATH"),
            script: self.dir.path().join("script"),
            tmp: self.data().join(TMP_DIR),
            probe_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(20),
            import_timeout: Duration::from_secs(20),
            models_timeout: Duration::from_secs(20),
            grace: Duration::from_millis(200),
            data_home: None,
        }
    }
    fn tools(&self, config: Config) -> Arc<AiTools> {
        Arc::new(AiTools::new(config))
    }
}

/// Waits (bounded) until `path` exists.
async fn appears(path: &Path) {
    for _ in 0..400 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{} never appeared", path.display());
}

/// Whether the process is gone (waits a little: a killed child may be reaped late).
async fn gone(pid: &str) -> bool {
    for _ in 0..200 {
        let alive = std::process::Command::new("/bin/kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !alive {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

fn claude() -> &'static Tool {
    tool("claude").unwrap()
}

fn codex() -> &'static Tool {
    tool("codex").unwrap()
}

fn opencode() -> &'static Tool {
    tool("opencode").unwrap()
}

/// The one credential of a connect that gives one (Claude Code, Codex).
fn only(connection: Connection) -> Credential {
    assert!(connection.not_imported.is_empty());
    let mut credentials = connection.credentials;
    assert_eq!(credentials.len(), 1);
    credentials.remove(0)
}

// --- the table ---

#[test]
fn the_table_has_claude_code_codex_then_opencode_with_their_accounts() {
    let ids: Vec<&str> = TOOLS.iter().map(|t| t.id).collect();
    assert_eq!(ids, ["claude", "codex", "opencode"]);
    let accounts = |t: &Tool| -> Vec<(&str, &str, &str, &str)> {
        t.accounts
            .iter()
            .map(|a| (a.id, a.provider, a.credential_type, a.name))
            .collect()
    };
    assert_eq!(claude().name, "Claude Code");
    assert_eq!(claude().binary, "claude");
    assert_eq!(claude().byline, "by Anthropic");
    assert_eq!(claude().connect, ConnectMethod::SetupToken);
    assert_eq!(
        accounts(claude()),
        [("claude", "anthropic", "claude_oauth_token", "Claude Code")]
    );
    assert_eq!(codex().name, "Codex");
    assert_eq!(codex().binary, "codex");
    assert_eq!(codex().byline, "by OpenAI");
    assert_eq!(codex().connect, ConnectMethod::CodexLogin);
    assert_eq!(
        accounts(codex()),
        [("codex", "openai", "codex_auth_json", "Codex")]
    );
    assert_eq!(opencode().name, "OpenCode");
    assert_eq!(opencode().binary, "opencode");
    assert_eq!(opencode().byline, "with API keys");
    assert_eq!(opencode().connect, ConnectMethod::OpencodeImport);
    assert_eq!(
        accounts(opencode()),
        [
            (
                "opencode-anthropic",
                "anthropic_api",
                "anthropic_api_key",
                "your Anthropic API key"
            ),
            (
                "opencode-openai",
                "openai_api",
                "openai_api_key",
                "your OpenAI API key"
            ),
        ]
    );
    assert!(tool("gemini").is_none());
    let (t, a) = account("opencode-openai").unwrap();
    assert_eq!((t.id, a.provider), ("opencode", "openai_api"));
    assert!(account("opencode").is_none());
}

#[test]
fn the_known_places_are_in_the_order_of_the_plan() {
    let config = Config {
        system_places: vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into()],
        home: Some("/Users/maya".into()),
        ..Rig::new().config()
    };
    let places: Vec<String> = config
        .places(codex())
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    assert_eq!(
        places,
        [
            "/Users/maya/.local/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/Users/maya/.npm-global/bin",
            "/Users/maya/.codex/bin",
        ]
    );
    let system = Config::system(Path::new("/tmp/app-data"));
    assert_eq!(system.tmp, Path::new("/tmp/app-data/setup-tmp"));
    assert_eq!(system.probe_timeout, Duration::from_secs(5));
    assert_eq!(system.connect_timeout, Duration::from_secs(600));
}

// --- finding them (D5) ---

#[cfg(unix)]
#[tokio::test]
async fn a_tool_on_the_login_shells_path_is_found_with_its_version() {
    let r = Rig::new();
    r.script(
        &r.bin().join("claude"),
        "[ \"$1\" = \"--version\" ] && echo '2.1.4 (Claude Code)'",
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let found = tools.find_all().await;
    assert_eq!(found[0].id, "claude");
    assert!(found[0].found);
    assert_eq!(found[0].version.as_deref(), Some("2.1.4"));
    assert_eq!(found[0].name, "Claude Code");
    assert_eq!(found[0].byline, "by Anthropic");
    // Nothing of the greeting is taken for a path.
    assert_eq!(tools.locate(claude()).await, Some(r.bin().join("claude")));
    assert!(!found[1].found, "codex is nowhere");
    assert_eq!(found[1].version, None);
}

#[cfg(unix)]
#[tokio::test]
async fn a_tool_in_a_known_place_is_found_when_the_path_has_none() {
    let r = Rig::new();
    let place = r.home().join(".local/bin/codex");
    r.script(&place, "echo 'codex-cli 0.71.0'");
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    assert_eq!(tools.locate(codex()).await, Some(place));
    let found = tools.find_all().await;
    assert!(found[1].found);
    assert_eq!(found[1].version.as_deref(), Some("0.71.0"));
    // `~/.<tool>/bin` is a known place too.
    let own = r.home().join(".claude/bin/claude");
    r.script(&own, "echo 2.0.0");
    assert_eq!(tools.locate(claude()).await, Some(own));
}

#[cfg(unix)]
#[tokio::test]
async fn a_tool_nowhere_is_not_found_and_a_file_that_cannot_run_does_not_count() {
    let r = Rig::new();
    let place = r.home().join(".local/bin/claude");
    std::fs::create_dir_all(place.parent().unwrap()).unwrap();
    std::fs::write(&place, "not a program").unwrap();
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let found = tools.find_all().await;
    assert!(found.iter().all(|f| !f.found && f.version.is_none()));
    assert_eq!(found.len(), TOOLS.len());
}

#[cfg(unix)]
#[tokio::test]
async fn a_version_that_does_not_answer_in_time_is_left_out() {
    let r = Rig::new();
    r.script(&r.bin().join("claude"), "sleep 30");
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        probe_timeout: Duration::from_millis(500),
        ..r.config()
    });
    let started = std::time::Instant::now();
    let found = tools.find_all().await;
    assert!(found[0].found);
    assert_eq!(found[0].version, None);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "it waited out the fake"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_login_shell_that_hangs_is_cut_and_the_known_places_still_count() {
    let r = Rig::new();
    let hang = r.dir.path().join("hang-sh");
    r.script(&hang, "sleep 30");
    let place = r.home().join(".npm-global/bin/claude");
    r.script(&place, "echo 2.1.4");
    let tools = r.tools(Config {
        shell: Some(hang),
        probe_timeout: Duration::from_millis(300),
        ..r.config()
    });
    assert_eq!(tools.locate(claude()).await, Some(place));
}

#[test]
fn versions_are_read_from_what_the_tools_print() {
    assert_eq!(
        parse_version("2.1.4 (Claude Code)\n").as_deref(),
        Some("2.1.4")
    );
    assert_eq!(parse_version("codex-cli 0.71.0").as_deref(), Some("0.71.0"));
    assert_eq!(
        parse_version("\n  1.0.0-beta.2, built today").as_deref(),
        Some("1.0.0-beta.2")
    );
    assert_eq!(parse_version("no version here"), None);
    // OpenCode 2.x (spike, 2026-12-17).
    assert_eq!(parse_version("opencode v2.2.7\n").as_deref(), Some("2.2.7"));
    assert_eq!(parse_version("v1.19.6").as_deref(), Some("1.19.6"));
    assert_eq!(parse_version("version vNext"), None);
    assert_eq!(parse_version(""), None);
}

// --- terminal output ---

#[test]
fn the_token_is_found_among_terminal_codes() {
    let raw = format!(
        "\x1b[2J\x1b[H\x1b]0;Claude Code\x07\x1b[1mYour OAuth token:\x1b[22m\r\n\x1b[38;5;214m{TOKEN}\x1b[39m\r\n\x1b(BStore it safely.\r\n"
    );
    let text = clean(raw.as_bytes());
    assert!(!text.contains('\x1b'));
    assert!(!text.contains('\r'));
    assert_eq!(claude_tokens(&text), [TOKEN]);
    // A screen that redraws the same token still has one.
    let twice = format!("{raw}\r\x1b[2K{TOKEN}\r\n");
    assert_eq!(claude_tokens(&clean(twice.as_bytes())), [TOKEN]);
    // An OSC ended by ST, and a CR that overwrites a line.
    let st = format!("\x1b]8;;https://claude.example\x1b\\link\x1b]8;;\x1b\\\rwait\r{TOKEN}\n");
    assert_eq!(claude_tokens(&clean(st.as_bytes())), [TOKEN]);
}

#[test]
fn two_different_tokens_or_none_are_not_a_login_and_the_last_line_is_redacted() {
    let two = format!("{TOKEN}\nsk-ant-oat01-Another_One\nexport TOKEN=sk-ant-oat01-Another_One\n");
    assert_eq!(claude_tokens(&two).len(), 2);
    let line = last_line(&two);
    assert_eq!(line, "export TOKEN=[redacted]");
    assert!(!line.contains("sk-ant-oat01-Another"));
    assert_eq!(redact("sk-ant-oat01- alone"), "sk-ant-oat01- alone");
    assert!(claude_tokens("sk-ant-oat01-").is_empty());
    let long = "x".repeat(500);
    assert_eq!(last_line(&long).chars().count(), 201);
    assert_eq!(last_line("\n\n  \n"), "");
}

// --- Connect: Claude Code (D6) ---

#[cfg(unix)]
#[tokio::test]
async fn claude_connect_reads_the_token_from_setup_token_under_a_terminal() {
    let r = Rig::new();
    r.script(
        &r.bin().join("claude"),
        &format!(
            "echo \"$*\" > '{}'\nprintf '\\033[1mYour token\\033[0m\\r\\n\\033[33m{TOKEN}\\033[0m\\r\\nUse it as CLAUDE_CODE_OAUTH_TOKEN.\\r\\n'",
            r.note("claude-args").display()
        ),
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let credential = only(tools.connect("claude").await.unwrap());
    assert_eq!(credential.tool.id, "claude");
    assert_eq!(credential.account.id, "claude");
    assert_eq!(credential.secret.expose(), TOKEN);
    assert_eq!(r.read_note("claude-args").trim(), "setup-token");
    // The value never shows in a debug print.
    assert!(!format!("{credential:?}").contains(TOKEN));
}

#[cfg(unix)]
#[tokio::test]
async fn claude_that_prints_its_token_and_waits_is_stopped_after_the_grace() {
    let r = Rig::new();
    r.script(
        &r.bin().join("claude"),
        &format!(
            "echo $$ > '{}'\nprintf '{TOKEN}\\r\\nPress Enter to continue\\r\\n'\nsleep 30",
            r.note("pid").display()
        ),
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let started = std::time::Instant::now();
    let credential = only(tools.connect("claude").await.unwrap());
    assert_eq!(credential.secret.expose(), TOKEN);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(gone(r.read_note("pid").trim()).await, "the tool still runs");
}

#[cfg(unix)]
#[tokio::test]
async fn claude_without_a_token_is_a_failure_with_its_last_line_redacted() {
    let r = Rig::new();
    r.script(
        &r.bin().join("claude"),
        "printf 'Opening the browser\\r\\n\\033[31mError: sign-in was cancelled\\033[0m\\r\\n'\nexit 1",
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    assert_eq!(
        tools.connect("claude").await.unwrap_err(),
        ConnectError::NoCredential {
            last_line: "Error: sign-in was cancelled".into()
        }
    );
    // Two different tokens: no guess, and the line that names one is redacted.
    r.script(
        &r.bin().join("claude"),
        "printf 'sk-ant-oat01-First_one\\nsk-ant-oat01-Second_one\\n'",
    );
    let error = tools.connect("claude").await.unwrap_err();
    assert_eq!(error.code(), "no_credential");
    assert_eq!(
        error,
        ConnectError::NoCredential {
            last_line: "[redacted]".into()
        }
    );
}

// --- Connect: Codex (D6) ---

#[cfg(unix)]
#[tokio::test]
async fn codex_connect_uses_file_storage_in_a_private_codex_home_and_removes_it() {
    let r = Rig::new();
    r.script(
        &r.bin().join("codex"),
        &format!(
            "printf '%s\\n' \"$@\" > '{args}'\necho \"$CODEX_HOME\" > '{home}'\nls -ld \"$CODEX_HOME\" > '{mode}'\nprintf '{{\"auth_mode\":\"chatgpt\",\"tokens\":{{\"account_id\":\"acct-example\",\"refresh_token\":\"rt-fictional\"}}}}' > \"$CODEX_HOME/auth.json\"\necho 'Successfully logged in'",
            args = r.note("codex-args").display(),
            home = r.note("codex-home").display(),
            mode = r.note("codex-mode").display(),
        ),
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let credential = only(tools.connect("codex").await.unwrap());
    assert_eq!(credential.tool.id, "codex");
    assert_eq!(credential.account.id, "codex");
    let json: serde_json::Value = serde_json::from_str(credential.secret.expose()).unwrap();
    assert_eq!(json["tokens"]["account_id"], "acct-example");
    assert_eq!(
        r.read_note("codex-args").lines().collect::<Vec<_>>(),
        ["login", "-c", "cli_auth_credentials_store=\"file\""]
    );
    let home = PathBuf::from(r.read_note("codex-home").trim());
    assert!(
        home.starts_with(r.data().join(TMP_DIR)),
        "{}",
        home.display()
    );
    assert!(
        !home.starts_with(r.home()),
        "never the person's own ~/.codex"
    );
    assert!(
        r.read_note("codex-mode").starts_with("drwx------"),
        "{}",
        r.read_note("codex-mode")
    );
    assert!(!home.exists(), "the private CODEX_HOME is removed");
    assert!(!r.home().join(".codex").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn codex_without_a_valid_auth_json_is_a_failure_and_the_directory_goes() {
    let r = Rig::new();
    r.script(
        &r.bin().join("codex"),
        &format!(
            "echo \"$CODEX_HOME\" > '{}'\necho '{{\"tokens\":{{}}}}' > \"$CODEX_HOME/auth.json\"\necho 'Error: login failed' >&2\nexit 1",
            r.note("codex-home").display()
        ),
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    assert_eq!(
        tools.connect("codex").await.unwrap_err(),
        ConnectError::NoCredential {
            last_line: "Error: login failed".into()
        }
    );
    assert!(!PathBuf::from(r.read_note("codex-home").trim()).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn a_sign_in_that_times_out_is_killed_and_its_directory_removed() {
    let r = Rig::new();
    r.script(
        &r.bin().join("codex"),
        &format!(
            "echo \"$CODEX_HOME\" > '{}'\necho $$ > '{}'\nsleep 30",
            r.note("codex-home").display(),
            r.note("pid").display()
        ),
    );
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        connect_timeout: Duration::from_millis(800),
        ..r.config()
    });
    assert_eq!(
        tools.connect("codex").await.unwrap_err(),
        ConnectError::TimedOut
    );
    assert!(gone(r.read_note("pid").trim()).await);
    assert!(!PathBuf::from(r.read_note("codex-home").trim()).exists());
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_the_sign_in_and_one_connect_runs_at_a_time() {
    let r = Rig::new();
    r.script(
        &r.bin().join("codex"),
        &format!(
            "echo \"$CODEX_HOME\" > '{}'\necho $$ > '{}'\nsleep 30",
            r.note("codex-home").display(),
            r.note("pid").display()
        ),
    );
    r.script(&r.bin().join("claude"), &format!("echo {TOKEN}"));
    let tools = r.tools(Config {
        shell: Some(r.login_shell()),
        ..r.config()
    });
    let running = {
        let tools = Arc::clone(&tools);
        tokio::spawn(async move { tools.connect("codex").await })
    };
    appears(&r.note("pid")).await;
    // One at a time: the second waits for nothing and is refused.
    assert_eq!(
        tools.connect("claude").await.unwrap_err(),
        ConnectError::Busy
    );
    tools.cancel();
    assert_eq!(running.await.unwrap().unwrap_err(), ConnectError::Cancelled);
    assert!(gone(r.read_note("pid").trim()).await, "cancel kills it");
    assert!(!PathBuf::from(r.read_note("codex-home").trim()).exists());
    // The slot is free again.
    assert_eq!(
        only(tools.connect("claude").await.unwrap()).secret.expose(),
        TOKEN
    );
    // Cancel with nothing running does nothing.
    tools.cancel();
}

#[cfg(unix)]
#[tokio::test]
async fn connect_refuses_an_unknown_tool_and_one_that_is_not_here() {
    let r = Rig::new();
    let tools = r.tools(r.config());
    assert_eq!(
        tools.connect("gemini").await.unwrap_err(),
        ConnectError::UnknownTool
    );
    assert_eq!(
        tools.connect("claude").await.unwrap_err(),
        ConnectError::NotFound
    );
    assert_eq!(ConnectError::NotFound.code(), "not_found");
}

// --- Connect: OpenCode (OV3b-1) ---

/// Keys in the form the server takes, and sign-in tokens that must never come out (all fictional).
const ANTHROPIC_KEY: &str = "sk-ant-api03-Fictional-Anthropic-Key-0001";
const OLD_ANTHROPIC_KEY: &str = "sk-ant-api03-Fictional-Anthropic-Key-0002";
const OPENAI_KEY: &str = "sk-proj-Fictional-OpenAI-Key-0001";
const OLD_OPENAI_KEY: &str = "sk-proj-Fictional-OpenAI-Key-0002";
const ACCESS: &str = "at-fictional-access-0001";
const REFRESH: &str = "rt-fictional-refresh-0001";
const COPILOT_ACCESS: &str = "gha-fictional-0001";
const COPILOT_REFRESH: &str = "ghr-fictional-0001";

/// A stored key and a sign-in as `auth list --format json` shows them (no secrets).
const KEY: &str = r#"{"type":"credential","id":"cred_k","label":"Work","method":"key"}"#;
const OAUTH: &str = r#"{"type":"credential","id":"cred_o","label":"Plan","method":"oauth"}"#;

fn listed(id: &str, name: &str, connections: &[&str]) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","connections":[{}]}}"#,
        connections.join(",")
    )
}

fn env_var(name: &str) -> String {
    format!(r#"{{"type":"env","name":"{name}"}}"#)
}

/// An entry of `auth export`.
fn key_entry(integration: &str, active: bool, key: &str) -> String {
    format!(
        r#"{{"id":"cred_{key}","integrationID":"{integration}","label":"Work","active":{active},"value":{{"type":"key","key":"{key}"}}}}"#
    )
}

fn oauth_entry(integration: &str, active: bool) -> String {
    format!(
        r#"{{"id":"cred_o","integrationID":"{integration}","label":"Plan","active":{active},"value":{{"type":"oauth","methodID":"chatgpt-browser","refresh":"{REFRESH}","access":"{ACCESS}","expires":1999999999999}}}}"#
    )
}

fn list_of(items: &[String]) -> String {
    format!("[{}]", items.join(","))
}

fn not_imported(name: &str, reason: &str) -> NotImported {
    NotImported {
        name: name.to_owned(),
        reason: reason.to_owned(),
    }
}

const SIGN_IN: &str = "signed in with an account, not an API key";
const NONE_IN_USE: &str = "no login in use";
const NOT_USABLE: &str = "Wrapt can't use its logins yet";
const MALFORMED: &str = "its key is not in the expected form";

impl Rig {
    /// A fake `opencode`. `--version` prints `version`; `auth list` prints the file `list.json`;
    /// `auth export <id>` prints `export-<id>.json`, or `[]`. Each call writes its arguments to the
    /// note `opencode-args` (a line each) and its OpenCode settings to `opencode-env`. `extra` runs
    /// first, to fail or hang a call.
    fn opencode(&self, version: &str, list: &str, exports: &[(&str, String)], extra: &str) {
        std::fs::write(self.note("list.json"), list).unwrap();
        for (id, json) in exports {
            std::fs::write(self.note(&format!("export-{id}.json")), json).unwrap();
        }
        let dir = self.dir.path().display();
        self.script(
            &self.bin().join("opencode"),
            &format!(
                r#"echo "$*" >> '{dir}/opencode-args'
echo "$OPENCODE_DISABLE_AUTOUPDATE $OPENCODE_DISABLE_MODELS_FETCH" > '{dir}/opencode-env'
{extra}
case "$1 $2" in
  "--version ") echo '{version}' ;;
  "auth list") cat '{dir}/list.json' ;;
  "auth export") if [ -f '{dir}/export-'"$3"'.json' ]; then cat '{dir}/export-'"$3"'.json'; else echo '[]'; fi ;;
  *) echo "unexpected: $*" >&2; exit 9 ;;
esac"#
            ),
        );
    }
    fn opencode_calls(&self) -> Vec<String> {
        self.read_note("opencode-args")
            .lines()
            .map(str::to_owned)
            .collect()
    }
    fn forget_calls(&self) {
        let _ = std::fs::remove_file(self.note("opencode-args"));
    }
    fn opencode_tools(&self, config: Config) -> Arc<AiTools> {
        self.tools(Config {
            shell: Some(self.login_shell()),
            ..config
        })
    }
}

fn keys_of(connection: &Connection) -> Vec<(&'static str, String)> {
    connection
        .credentials
        .iter()
        .map(|c| (c.account.id, c.secret.expose().to_owned()))
        .collect()
}

const MODELS: &str = "models --standalone";

/// OpenCode as `find_all` shows it.
async fn found_opencode(tools: &AiTools) -> Found {
    let all = tools.find_all().await;
    all.into_iter().find(|f| f.id == "opencode").unwrap()
}

#[tokio::test]
async fn opencodes_models_on_this_computer_are_found_with_it() {
    let r = Rig::new();
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        r#"if [ "$1" = models ]; then
  printf 'ollama/qwen3.8:27b\nollama/gpt-oss:120b-cloud\nollama/kimi:cloud\nopencode/big-pickle\nanthropic/claude-opus-5-5\nollama/\nollama/qwen4:latest\n'
  exit 0
fi"#,
    );
    let opencode = found_opencode(&r.opencode_tools(r.config())).await;
    // Only what runs here: no hosted model, no other provider.
    assert_eq!(opencode.local_models, ["qwen3.8:27b", "qwen4:latest"]);
    assert_eq!(r.opencode_calls(), ["--version", MODELS]);
    assert_eq!(r.read_note("opencode-env").trim(), "1 1");
    let json = serde_json::to_value(&opencode).unwrap();
    assert_eq!(json["localModels"][0], "qwen3.8:27b");
}

#[tokio::test]
async fn an_opencode_that_cannot_list_its_models_is_still_found() {
    let r = Rig::new();
    // It fails.
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        r#"if [ "$1" = models ]; then echo 'ollama/half'; exit 3; fi"#,
    );
    let tools = r.opencode_tools(r.config());
    let opencode = found_opencode(&tools).await;
    assert!(opencode.found && opencode.local_models.is_empty());
    // It hangs.
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        r#"if [ "$1" = models ]; then sleep 30; fi"#,
    );
    let tools = r.opencode_tools(Config {
        models_timeout: Duration::from_millis(300),
        ..r.config()
    });
    let opencode = found_opencode(&tools).await;
    assert!(opencode.found && opencode.local_models.is_empty());
    // Version 1 has no such command with a private server.
    r.forget_calls();
    r.opencode("1.0.223", "[]", &[], "");
    assert!(found_opencode(&tools).await.local_models.is_empty());
    assert_eq!(r.opencode_calls(), ["--version"]);
}

const LIST: &str = "auth list --format json --standalone";

#[cfg(unix)]
#[tokio::test]
async fn opencode_connect_copies_both_api_keys_through_its_own_cli() {
    let r = Rig::new();
    r.opencode(
        "opencode v2.4.6",
        &list_of(&[
            listed("anthropic", "Anthropic", &[KEY]),
            listed("openai", "OpenAI", &[KEY]),
        ]),
        &[
            (
                "anthropic",
                list_of(&[key_entry("anthropic", true, ANTHROPIC_KEY)]),
            ),
            ("openai", list_of(&[key_entry("openai", true, OPENAI_KEY)])),
        ],
        "",
    );
    let connection = r
        .opencode_tools(r.config())
        .connect("opencode")
        .await
        .unwrap();
    assert_eq!(connection.tool.id, "opencode");
    assert_eq!(
        keys_of(&connection),
        [
            ("opencode-anthropic", ANTHROPIC_KEY.to_owned()),
            ("opencode-openai", OPENAI_KEY.to_owned()),
        ]
    );
    assert!(connection.not_imported.is_empty());
    // OpenCode's own reader, always with a private server; the version first.
    assert_eq!(
        r.opencode_calls(),
        [
            "--version",
            LIST,
            "auth export anthropic --standalone",
            "auth export openai --standalone",
        ]
    );
    // No update and no network while it reads.
    assert_eq!(r.read_note("opencode-env").trim(), "1 1");
    // Nothing on disk, and the keys never show in a debug print.
    assert!(!r.data().join(TMP_DIR).exists());
    let debug = format!("{connection:?}");
    assert!(!debug.contains(ANTHROPIC_KEY) && !debug.contains(OPENAI_KEY));
}

#[cfg(unix)]
#[tokio::test]
async fn only_anthropic_and_openai_with_a_stored_key_are_exported_and_the_rest_is_listed() {
    let r = Rig::new();
    r.opencode(
        "opencode v2.4.6",
        &list_of(&[
            listed(
                "anthropic",
                "Anthropic",
                &[KEY, &env_var("ANTHROPIC_API_KEY")],
            ),
            listed("openai", "OpenAI", &[OAUTH]),
            listed("openrouter", "OpenRouter", &[KEY]),
            listed("github-copilot", "GitHub Copilot", &[OAUTH]),
            listed("google", "Google", &[]),
        ]),
        &[(
            "anthropic",
            list_of(&[
                key_entry("anthropic", false, OLD_ANTHROPIC_KEY),
                key_entry("anthropic", true, ANTHROPIC_KEY),
            ]),
        )],
        "",
    );
    let connection = r
        .opencode_tools(r.config())
        .connect("opencode")
        .await
        .unwrap();
    // The active key, not the older one.
    assert_eq!(
        keys_of(&connection),
        [("opencode-anthropic", ANTHROPIC_KEY.to_owned())]
    );
    assert_eq!(
        connection.not_imported,
        [
            not_imported("OpenAI", SIGN_IN),
            not_imported("OpenRouter", NOT_USABLE),
            not_imported("GitHub Copilot", NOT_USABLE),
        ]
    );
    // A sign-in only integration and every other integration are never exported.
    assert_eq!(
        r.opencode_calls(),
        ["--version", LIST, "auth export anthropic --standalone"]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_active_entry_decides_and_sign_in_tokens_never_come_out() {
    let r = Rig::new();
    let list = list_of(&[
        listed("anthropic", "Anthropic", &[KEY]),
        listed("openai", "OpenAI", &[KEY, OAUTH]),
    ]);
    // Anthropic: a key that is not in use. OpenAI: a key beside the sign-in that is in use.
    r.opencode(
        "opencode v2.4.6",
        &list,
        &[
            (
                "anthropic",
                list_of(&[key_entry("anthropic", false, OLD_ANTHROPIC_KEY)]),
            ),
            (
                "openai",
                list_of(&[
                    key_entry("openai", false, OPENAI_KEY),
                    oauth_entry("openai", true),
                ]),
            ),
        ],
        "",
    );
    let tools = r.opencode_tools(r.config());
    let error = tools.connect("opencode").await.unwrap_err();
    assert_eq!(
        error,
        ConnectError::NoApiKey {
            not_imported: vec![
                not_imported("Anthropic", NONE_IN_USE),
                not_imported("OpenAI", SIGN_IN),
            ]
        }
    );
    assert_eq!(error.code(), "no_api_key");
    // Reading is not importing: what was read and not taken is never in the answer.
    let debug = format!("{error:?}");
    for secret in [ACCESS, REFRESH, OPENAI_KEY, OLD_ANTHROPIC_KEY] {
        assert!(!debug.contains(secret), "{secret}");
    }
    // Two keys, the second in use: the second.
    r.opencode(
        "opencode v2.4.6",
        &list,
        &[(
            "openai",
            list_of(&[
                key_entry("openai", false, OLD_OPENAI_KEY),
                oauth_entry("openai", false),
                key_entry("openai", true, OPENAI_KEY),
            ]),
        )],
        "",
    );
    std::fs::remove_file(r.note("export-anthropic.json")).unwrap();
    let connection = tools.connect("opencode").await.unwrap();
    assert_eq!(
        keys_of(&connection),
        [("opencode-openai", OPENAI_KEY.to_owned())]
    );
    // Anthropic's export is empty now: nothing is in use.
    assert_eq!(
        connection.not_imported,
        [not_imported("Anthropic", NONE_IN_USE)]
    );
    let debug = format!("{connection:?}");
    for secret in [ACCESS, REFRESH, OLD_OPENAI_KEY, OPENAI_KEY] {
        assert!(!debug.contains(secret), "{secret}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn keys_only_in_the_environment_or_in_another_form_are_not_imported_and_names_are_plain() {
    let r = Rig::new();
    let odd = format!("Odd\u{7} provider {}", "x".repeat(80));
    let odd_json = serde_json::to_string(&odd).unwrap();
    let list = format!(
        "[{},{},{{\"id\":\"odd\",\"name\":{odd_json},\"connections\":[{KEY}]}}]",
        listed("anthropic", "Anthropic", &[&env_var("ANTHROPIC_API_KEY")]),
        listed("openai", "OpenAI", &[KEY]),
    );
    for bad in [
        "sk-proj has spaces in it-0001",
        "sk-short01",
        &"k".repeat(401),
    ] {
        r.opencode(
            "opencode v2.4.6",
            &list,
            &[("openai", list_of(&[key_entry("openai", true, bad)]))],
            "",
        );
        let error = r
            .opencode_tools(r.config())
            .connect("opencode")
            .await
            .unwrap_err();
        let ConnectError::NoApiKey { not_imported: got } = error else {
            panic!("{error:?}");
        };
        assert_eq!(got.len(), 3);
        assert_eq!(
            got[0],
            not_imported(
                "Anthropic",
                "only in the environment (ANTHROPIC_API_KEY), which Wrapt does not read"
            )
        );
        assert_eq!(got[1], not_imported("OpenAI", MALFORMED));
        assert_eq!(got[2].reason, NOT_USABLE);
        // OpenCode's name, with no control character and cut to 60 characters.
        assert_eq!(got[2].name, format!("Odd provider {}…", "x".repeat(47)));
        assert!(!format!("{got:?}").contains(bad));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_empty_store_has_no_key_and_exports_nothing() {
    let r = Rig::new();
    r.opencode("opencode v2.4.6", "[]", &[], "");
    assert_eq!(
        r.opencode_tools(r.config())
            .connect("opencode")
            .await
            .unwrap_err(),
        ConnectError::NoApiKey {
            not_imported: vec![]
        }
    );
    assert_eq!(r.opencode_calls(), ["--version", LIST]);
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_unreadable_or_hanging_cli_fails_without_showing_what_it_printed() {
    let r = Rig::new();
    let printed = "sk-ant-api03-Fictional-Printed-Key-0001";
    // It fails: the last line of its error output, with anything like a key redacted.
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        &format!(
            "if [ \"$1\" = auth ]; then echo '{printed}'; echo 'Error: database is locked by sk-ant-api03-Fictional-Leaked-Key-0000' >&2; exit 1; fi"
        ),
    );
    let tools = r.opencode_tools(r.config());
    let error = tools.connect("opencode").await.unwrap_err();
    assert_eq!(
        error,
        ConnectError::ReadFailed {
            last_line: "Error: database is locked by [redacted]".into()
        }
    );
    assert_eq!(error.code(), "read_failed");
    assert!(!format!("{error:?}").contains(printed));
    // It prints something that is not its JSON: its output is never shown.
    r.opencode(
        "opencode v2.4.6",
        &format!("here is {printed}, not JSON"),
        &[],
        "",
    );
    let error = tools.connect("opencode").await.unwrap_err();
    assert_eq!(
        error,
        ConnectError::ReadFailed {
            last_line: String::new()
        }
    );
    // It hangs: killed at the limit.
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        &format!(
            "if [ \"$1\" = auth ]; then echo $$ > '{}'; sleep 30; fi",
            r.note("pid").display()
        ),
    );
    let tools = r.opencode_tools(Config {
        import_timeout: Duration::from_millis(500),
        ..r.config()
    });
    let started = std::time::Instant::now();
    assert_eq!(
        tools.connect("opencode").await.unwrap_err(),
        ConnectError::TimedOut
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(
        gone(r.read_note("pid").trim()).await,
        "the reader still runs"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_stops_the_opencode_reader_and_it_holds_the_one_slot() {
    let r = Rig::new();
    r.opencode(
        "opencode v2.4.6",
        "[]",
        &[],
        &format!(
            "if [ \"$1\" = auth ]; then echo $$ > '{}'; sleep 30; fi",
            r.note("pid").display()
        ),
    );
    let tools = r.opencode_tools(r.config());
    let running = {
        let tools = Arc::clone(&tools);
        tokio::spawn(async move { tools.connect("opencode").await })
    };
    appears(&r.note("pid")).await;
    assert_eq!(
        tools.connect("claude").await.unwrap_err(),
        ConnectError::Busy
    );
    tools.cancel();
    assert_eq!(running.await.unwrap().unwrap_err(), ConnectError::Cancelled);
    assert!(gone(r.read_note("pid").trim()).await, "cancel kills it");
}

#[cfg(unix)]
#[tokio::test]
async fn an_opencode_whose_version_cannot_be_read_is_not_read_at_all() {
    let r = Rig::new();
    let hang = "if [ \"$1\" = --version ]; then sleep 30; fi";
    let fail = "if [ \"$1\" = --version ]; then echo 'boom' >&2; exit 3; fi";
    for (version, extra) in [
        ("opencode v2.4.6", hang),
        ("opencode v2.4.6", fail),
        ("opencode (development build)", ""),
    ] {
        r.forget_calls();
        r.opencode(version, "[]", &[], extra);
        let tools = r.opencode_tools(Config {
            probe_timeout: Duration::from_millis(500),
            ..r.config()
        });
        let error = tools.connect("opencode").await.unwrap_err();
        assert_eq!(error, ConnectError::UnknownVersion, "{version} {extra}");
        assert_eq!(error.code(), "unknown_version");
        // Review M1: no other command runs, so a legacy OpenCode never sees an unknown one.
        assert_eq!(r.opencode_calls(), ["--version"]);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_old_opencode_is_read_from_its_auth_json_and_runs_no_auth_command() {
    let r = Rig::new();
    let ran = r.note("auth-ran");
    r.opencode(
        "1.19.6",
        "[]",
        &[],
        &format!(
            "if [ \"$1\" = auth ]; then echo ran > '{}'; exit 9; fi",
            ran.display()
        ),
    );
    let store = r.home().join(".local/share/opencode");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("auth.json"),
        format!(
            r#"{{"anthropic":{{"type":"api","key":"{ANTHROPIC_KEY}"}},"openai":{{"type":"oauth","refresh":"{REFRESH}","access":"{ACCESS}","expires":1}},"github-copilot":{{"type":"oauth","refresh":"{COPILOT_REFRESH}","access":"{COPILOT_ACCESS}","expires":1}}}}"#
        ),
    )
    .unwrap();
    let connection = r
        .opencode_tools(r.config())
        .connect("opencode")
        .await
        .unwrap();
    assert_eq!(
        keys_of(&connection),
        [("opencode-anthropic", ANTHROPIC_KEY.to_owned())]
    );
    assert_eq!(
        connection.not_imported,
        [
            not_imported("GitHub Copilot", NOT_USABLE),
            not_imported("OpenAI", SIGN_IN),
        ]
    );
    assert_eq!(r.opencode_calls(), ["--version"]);
    assert!(!ran.exists(), "no auth command on an old OpenCode");
    let debug = format!("{connection:?}");
    for secret in [
        ACCESS,
        REFRESH,
        COPILOT_REFRESH,
        COPILOT_ACCESS,
        ANTHROPIC_KEY,
    ] {
        assert!(!debug.contains(secret), "{secret}");
    }
    // `XDG_DATA_HOME` moves the store.
    let xdg = r.dir.path().join("xdg");
    std::fs::create_dir_all(xdg.join("opencode")).unwrap();
    std::fs::write(
        xdg.join("opencode/auth.json"),
        format!(r#"{{"openai":{{"type":"api","key":"{OPENAI_KEY}"}}}}"#),
    )
    .unwrap();
    let moved = r.opencode_tools(Config {
        data_home: Some(xdg.clone()),
        ..r.config()
    });
    assert_eq!(
        keys_of(&moved.connect("opencode").await.unwrap()),
        [("opencode-openai", OPENAI_KEY.to_owned())]
    );
    // No file: no key.
    std::fs::remove_file(xdg.join("opencode/auth.json")).unwrap();
    assert_eq!(
        moved.connect("opencode").await.unwrap_err(),
        ConnectError::NoApiKey {
            not_imported: vec![]
        }
    );
}

#[test]
fn long_words_in_an_error_line_are_redacted() {
    assert_eq!(
        redact_long("Error: key sk-ant-api03-Fictional-0123456789 refused at opencode.db"),
        "Error: key [redacted] refused at opencode.db"
    );
    assert_eq!(redact_long("short words stay"), "short words stay");
    assert_eq!(
        redact_long("a.b.c eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl end"),
        "a.b.c [redacted] end"
    );
}

// --- the temporary directory ---

#[cfg(unix)]
#[test]
fn leftovers_in_setup_tmp_are_removed_at_app_start() {
    let r = Rig::new();
    let left = r.data().join(TMP_DIR).join("codex-left-over");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("auth.json"), "{}").unwrap();
    clean_tmp(&r.data()).unwrap();
    assert!(!r.data().join(TMP_DIR).exists());
    // Nothing there is fine too.
    clean_tmp(&r.data()).unwrap();
    assert!(r.data().exists(), "only setup-tmp goes");
}

#[test]
fn the_terminal_runs_setup_token_wide_enough_for_the_token() {
    let args: Vec<String> = script_args(Path::new("/Users/maya/.local/bin/claude"))
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    if cfg!(target_os = "macos") {
        assert_eq!(args[..4], ["-q", "/dev/null", "/bin/sh", "-c"]);
        assert!(args[4].starts_with("stty cols 1000 "));
        assert!(args[4].ends_with("exec \"$0\" setup-token"));
        assert_eq!(args[5], "/Users/maya/.local/bin/claude");
    } else {
        assert_eq!(args[0], "-qec");
        assert!(args[1].starts_with("stty cols 1000 "));
        assert!(args[1].ends_with("exec '/Users/maya/.local/bin/claude' setup-token"));
        assert_eq!(args[2], "/dev/null");
    }
    assert_eq!(shell_quote("it's"), "'it'\\''s'");
}
