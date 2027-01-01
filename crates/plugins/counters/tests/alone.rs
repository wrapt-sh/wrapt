//! The program without a server and without a database: what it can do before anything else is
//! there, and how it ends.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::Write as _;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wrapt_core::time::SystemClock;
use wrapt_plugin_link::wire::{Describe, PLUGIN, PROTOCOL};
use wrapt_plugin_link::{Call, Link, LinkError, Mode, Side, SocketDir, Start, StartKey};

struct Alone {
    child: Child,
    input: Option<ChildStdin>,
    link: Link,
    _dir: SocketDir,
}

impl Drop for Alone {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Alone {
    /// Nobody answers at the server's socket, and the database's port is closed.
    fn start() -> Self {
        let dir = SocketDir::create(&std::env::temp_dir()).unwrap();
        let key = StartKey::generate();
        let start = Start {
            protocol: PROTOCOL,
            plugin: "counters".to_owned(),
            package: Path::new(env!("CARGO_MANIFEST_DIR")).join("package"),
            plugin_socket: dir.plugin(),
            core_socket: dir.core(),
            key: key.clone(),
            database_url: "postgres://nobody:none@127.0.0.1:9/nowhere".to_owned(),
            origin: "https://wrapt.example".to_owned(),
            wrapt: "0.2.0".to_owned(),
            mode: Mode::Paused,
        };
        let mut child = Command::new(env!("CARGO_BIN_EXE_wrapt-plugin-counters"))
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "{}", serde_json::to_string(&start).unwrap()).unwrap();
        Self {
            child,
            input: Some(input),
            link: Link::new(dir.plugin(), key, Side::Wrapt, Arc::new(SystemClock)),
            _dir: dir,
        }
    }

    async fn describe(&self) -> Describe {
        let path = format!("{PLUGIN}/describe");
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match self.link.json(Call::new(http::Method::GET, &path)).await {
                Ok(describe) => return describe,
                Err(LinkError::Unreachable(_)) if Instant::now() < end => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(e) => panic!("{e:?}"),
            }
        }
    }

    /// Waits for the end, less than Wrapt's own patience.
    async fn ended(&mut self) -> ExitStatus {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the program did not end");
    }
}

#[tokio::test]
async fn it_says_what_it_offers_without_a_server_and_a_database() {
    let plugin = Alone::start();
    let offers = plugin.describe().await;
    assert_eq!(
        (offers.plugin.as_str(), offers.protocol),
        ("counters", PROTOCOL)
    );
    assert_eq!(offers.tools.len(), 1);
    assert!(!offers.routes.is_empty() && !offers.jobs.is_empty() && offers.privacy.is_some());
}

#[tokio::test]
async fn it_ends_when_the_server_is_gone() {
    let mut plugin = Alone::start();
    plugin.describe().await;
    drop(plugin.input.take());
    assert!(plugin.ended().await.success());
}

/// The input stays open here, and the program must not wait for its end.
#[tokio::test]
async fn it_ends_when_it_is_asked_to() {
    let mut plugin = Alone::start();
    plugin.describe().await;
    let asked = Command::new("kill")
        .args(["-TERM", &plugin.child.id().to_string()])
        .status()
        .unwrap();
    assert!(asked.success());
    assert!(plugin.ended().await.success());
}
