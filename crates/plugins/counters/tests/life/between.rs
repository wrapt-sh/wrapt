//! A program that stands between Wrapt and the real one. When a test asks for it, it loses an
//! answer of the plugin after the plugin gave it, lets a call never arrive or refuses it.
//!
//! It is the test binary itself, running [`a_program_between`].

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use wrapt_plugin_link::StartKey;
use wrapt_plugin_link::sign::{ANSWER, SIGNATURE};

use crate::asked::GOSSIP;

/// Where the program finds what a test asks for.
const FOLDER: &str = "BETWEEN";

/// What happens to a call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    /// The plugin answers and the answer is lost.
    Lost,
    /// The plugin answers and stops before anybody hears it.
    Killed,
    /// The call never reaches the plugin.
    Dropped,
    /// The call waits without an end and never reaches the plugin.
    Waits,
    /// The plugin refuses the call and says [`GOSSIP`].
    Refused,
}

impl Fate {
    const ALL: [Self; 5] = [
        Self::Lost,
        Self::Killed,
        Self::Dropped,
        Self::Waits,
        Self::Refused,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Lost => "lost",
            Self::Killed => "killed",
            Self::Dropped => "dropped",
            Self::Waits => "waits",
            Self::Refused => "refused",
        }
    }
}

pub(crate) struct Between(TempDir);

impl Between {
    pub(crate) fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    /// The program of a version, as a shell script.
    pub(crate) fn script(&self) -> String {
        format!(
            "{FOLDER}='{}' exec '{}' --exact between::a_program_between wrapt-plugin-counters \
             --ignored --nocapture",
            self.0.path().display(),
            std::env::current_exe().unwrap().display(),
        )
    }

    fn file(folder: &Path, fate: Fate) -> PathBuf {
        folder.join(fate.name())
    }

    /// From now on the next `times` calls of `path` have this fate.
    pub(crate) fn next(&self, times: u32, path: &str, fate: Fate) {
        let text = json!({"times": times, "path": path, "seen": 0}).to_string();
        std::fs::write(Self::file(self.0.path(), fate), text).unwrap();
    }

    /// How many calls had this fate.
    pub(crate) fn seen(&self, fate: Fate) -> u64 {
        let text = std::fs::read_to_string(Self::file(self.0.path(), fate)).unwrap_or_default();
        let asked: Value = serde_json::from_str(&text).unwrap_or_default();
        asked["seen"].as_u64().unwrap_or(0)
    }
}

/// What happens to a call of `path`.
fn fate_of(folder: &Path, path: &str) -> Option<Fate> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    Fate::ALL.into_iter().find(|fate| {
        let file = Between::file(folder, *fate);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut asked: Value = serde_json::from_str(&text).unwrap_or_default();
        let (Some(times), Some(seen)) = (asked["times"].as_u64(), asked["seen"].as_u64()) else {
            return false;
        };
        let applies = seen < times && asked["path"] == path;
        if applies {
            asked["seen"] = json!(seen + 1);
            // Whole or not at all: the test reads it at any time.
            let new = file.with_extension("new");
            std::fs::write(&new, asked.to_string()).unwrap();
            std::fs::rename(new, file).unwrap();
        }
        applies
    })
}

/// The plugin's refusal of the call that begins with `head`.
fn refusal(key: &StartKey, head: &str) -> String {
    let mut lines = head.lines().filter_map(|line| line.split_once(": "));
    let signature = lines.find(|(name, _)| *name == SIGNATURE).unwrap().1;
    let answer = key.sign_answer(signature, 500);
    let body = json!({"code": "no_luck", "detail": GOSSIP}).to_string();
    format!(
        "HTTP/1.1 500 Internal Server Error\r\n{ANSWER}: {answer}\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Passes one connection on. Each has one call.
async fn pass(
    mut from: UnixStream,
    inside: &Path,
    folder: &Path,
    key: &StartKey,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if from.read_buf(&mut head).await? == 0 {
            return Ok(());
        }
    }
    let line = String::from_utf8_lossy(&head);
    let fate = fate_of(folder, line.split(' ').nth(1).unwrap_or_default());
    match fate {
        Some(Fate::Dropped) => return Ok(()),
        Some(Fate::Waits) => std::future::pending().await,
        Some(Fate::Refused) => return from.write_all(refusal(key, &line).as_bytes()).await,
        _ => {}
    }
    let mut to = UnixStream::connect(inside).await?;
    to.write_all(&head).await?;
    if fate.is_none() {
        tokio::io::copy_bidirectional(&mut from, &mut to).await?;
        return Ok(());
    }
    // The answer comes when the plugin has done its work.
    let (mut to_read, mut to_write) = to.split();
    let mut answer = [0_u8; 1];
    tokio::select! {
        done = to_read.read(&mut answer) => assert_eq!(done?, 1, "the plugin did not answer"),
        failed = async {
            tokio::io::copy(&mut from, &mut to_write).await?;
            std::future::pending::<std::io::Result<()>>().await
        } => failed?,
    }
    if fate == Some(Fate::Killed) {
        std::process::exit(9);
    }
    Ok(())
}

/// Not a test: see above.
#[tokio::test]
#[ignore = "started by the tests that use it"]
async fn a_program_between() {
    let folder = PathBuf::from(std::env::var(FOLDER).expect("the folder of the test"));
    let mut input = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    input.read_line(&mut line).await.unwrap();
    let mut start: Value = serde_json::from_str(&line).unwrap();
    let outside = PathBuf::from(start["plugin_socket"].as_str().unwrap());
    let inside = outside.with_file_name("in");
    start["plugin_socket"] = json!(inside);
    let key: StartKey = serde_json::from_value(start["key"].clone()).unwrap();
    let mut real = tokio::process::Command::new(env!("CARGO_BIN_EXE_wrapt-plugin-counters"))
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut told = real.stdin.take().unwrap();
    told.write_all(format!("{start}\n").as_bytes())
        .await
        .unwrap();
    let passes = async {
        while UnixStream::connect(&inside).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let listener = wrapt_plugin_link::socket::listen(&outside).unwrap();
        loop {
            let (from, _) = listener.accept().await.unwrap();
            let (inside, folder, key) = (inside.clone(), folder.clone(), key.clone());
            tokio::spawn(async move { pass(from, &inside, &folder, &key).await });
        }
    };
    let ended = tokio::select! {
        () = passes => unreachable!(),
        // Wrapt asks it to stop by closing its input.
        _ = input.read_line(&mut line) => None,
        ended = real.wait() => Some(ended),
    };
    let ended = match ended {
        Some(ended) => ended,
        None => {
            drop(told);
            real.wait().await
        }
    };
    std::process::exit(ended.unwrap().code().unwrap_or(1));
}
