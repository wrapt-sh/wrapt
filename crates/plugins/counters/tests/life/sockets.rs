//! Another program on the computer cannot speak to the plugin, and not to Wrapt as the plugin.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::sync::Arc;

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_core::time::SystemClock;
use wrapt_plugin_link::{Call, Link, LinkError, Side, StartKey};

use crate::world::{Version, World};

/// The folder of the sockets of the running program. Other tests may leave folders behind, so it is
/// the one in which this program answers.
async fn sockets_of(pid: u32) -> PathBuf {
    let root = std::env::temp_dir().join("wrapt-plugins");
    let mode = std::fs::metadata(&root).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "only the server's user gets in");
    for entry in std::fs::read_dir(root).unwrap() {
        let folder = entry.unwrap().path();
        for socket in std::fs::read_dir(&folder).into_iter().flatten() {
            let Ok(open) = tokio::net::UnixStream::connect(socket.unwrap().path()).await else {
                continue;
            };
            if open.peer_cred().unwrap().pid() == i32::try_from(pid).ok() {
                return folder;
            }
        }
    }
    panic!("no socket of the program {pid}");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_can_speak_to_the_sockets() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.running().await;
    let folder = sockets_of(world.pid().unwrap()).await;
    let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    // A program of the same user can open the folder. It has no key, so it can neither ask nor
    // be believed.
    let mut reached = 0;
    for entry in std::fs::read_dir(&folder).unwrap() {
        let socket = entry.unwrap().path();
        for side in [Side::Wrapt, Side::Plugin] {
            let stranger = Link::new(
                socket.clone(),
                StartKey::generate(),
                side,
                Arc::new(SystemClock),
            );
            for call in [
                Call::new(Method::GET, "/_wrapt/v0/describe"),
                Call::new(Method::GET, "/api/v1/counters"),
                Call::post("/_wrapt/v0/pause", &json!({})),
                Call::post(
                    "/_core/v0/actor/resolve",
                    &json!({"actor": {"type": "system", "component": "x"}}),
                ),
            ] {
                match stranger.send(call).await {
                    // Not even the refusal is signed with a key the stranger knows.
                    Err(LinkError::Unreachable(e)) => panic!("the socket is not there: {e}"),
                    Err(_) => reached += 1,
                    Ok(answer) => {
                        assert_eq!(answer.status.as_u16(), 401);
                        reached += 1;
                    }
                }
            }
        }
        // Without any signature.
        let out = std::process::Command::new("curl")
            .args([
                "-s",
                "-o",
                "/dev/null",
                "-w",
                "%{http_code}",
                "--unix-socket",
            ])
            .arg(&socket)
            .arg("http://plugin/api/v1/counters")
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "401");
    }
    assert_eq!(reached, 16, "both sockets were asked");

    // Nothing of it did anything.
    assert_eq!(world.value(&key).await, Some(0));
    // The key is not where other programs look: arguments, environment, files.
    let pid = world.pid().unwrap().to_string();
    let out = std::process::Command::new("ps")
        .args(["eww", "-o", "command=", "-p", &pid])
        .output()
        .unwrap();
    let seen = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(!seen.contains("postgres://"), "{seen}");
    assert_ne!(world.get("/counters").await, Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_gets_nothing_of_the_servers_environment() {
    let mut world = World::new().await;
    world
        .publish(&[Version {
            script: Some("echo names: $(env | cut -d= -f1) :names; exit 1"),
            ..Version::default()
        }])
        .await;
    let (status, answer) = world.install("1.0.0").await;
    assert!(status >= 400, "{answer}");
    // Its last words are in the answer. The shell adds a few names of its own.
    let answer = answer.to_string();
    let names = answer.split("names: ").nth(1).expect("the names");
    let names = names.split(" :names").next().unwrap();
    let known = [
        "PATH", "HOME", "TMPDIR", "TZ", "LANG", "LC_ALL", "PWD", "OLDPWD", "SHLVL", "_",
    ];
    let others: Vec<_> = names.split(' ').filter(|n| !known.contains(n)).collect();
    assert!(names.contains("PATH") && others.is_empty(), "{names}");
}
