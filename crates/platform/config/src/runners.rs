//! `[runners]`: the static configuration of the runner kinds that need the server operator's own
//! decision (OS4d, ADR-0117 section 4).
//!
//! `[runners.host]` enables the host-worktree runner, which runs the agent as a process on the
//! server's machine with no container. It is read from the server's configuration file (and its
//! `WRAPT__RUNNERS__HOST__*` environment layer) only: no API, screen or profile setting writes
//! it, so nobody who can only reach the application can switch the runner on. The control plane
//! reads the same section from the same file (`wrapt_sandbox::host::config::HostConfig`); the
//! keys here match it so that a file valid for one is valid for the other. Everything is off by
//! default.
//!
//! | Key | What |
//! |---|---|
//! | `enabled` | The gate: without it the core refuses a `host` profile and the runner refuses every claim |
//! | `allowed_users` | Handles of people whose threads may run on the host when the instance has several members |
//! | `allow_loops` | Unattended Loop runs may use the host runner |
//! | `agent_user` | The OS user the agent runs as (`sudo -n -u`) |
//! | `allow_host_daemon` | A container daemon of the host may be used in a thread (single-member instances only) |
//! | `acknowledge_server_user` | Accept that the agent runs as the server's own user with its files |
//! | `root` | The run root, default `~/.workplace/runner-host` |
//! | `toolchain_dir` | The directory of the toolchain bundle |
//!
//! `[runners.managed]` (`root`, default `var/runner`; `toolchain_dir`; `extra_path`, a `:`-separated
//! list searched before `PATH`, default empty; `console_listen` and `tunnel_listen`, the loopback
//! listeners of the console gateway the server runs beside it, LC1) places the managed local
//! runner, which the guarded setting `threads.local_runner` switches on (OV2).

use std::net::SocketAddr;
use std::path::PathBuf;

use garde::Validate;
use serde::{Deserialize, Deserializer, Serialize};

/// `[runners]`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RunnersConfig {
    /// `[runners.host]`.
    #[serde(default)]
    #[garde(skip)]
    pub host: HostRunnerSection,
    /// `[runners.managed]`: where the managed local runner (OV2) keeps its run root and finds
    /// its toolchain bundle. Whether it runs is the guarded setting `threads.local_runner`, not
    /// this section.
    #[serde(default)]
    #[garde(custom(valid_managed))]
    pub managed: ManagedRunnerSection,
    /// `[runners.lima]`: where the Lima VM runner (OV4i) gets its thread image. Whether it runs
    /// is the guarded setting `threads.lima_runner`, not this section.
    #[serde(default)]
    #[garde(dive)]
    pub lima: LimaRunnerSection,
}

/// `[runners.lima]` (OV4i, ADR-0125 section 3). Both keys are optional; nothing changes while the
/// section is absent.
#[derive(Debug, Clone, Default, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct LimaRunnerSection {
    /// The source tree that holds `images/thread/build.sh`; when unset the server looks under
    /// the workspace root it was built from.
    #[serde(default, deserialize_with = "empty_path_is_unset")]
    #[garde(skip)]
    pub source_dir: Option<PathBuf>,
    /// A published thread image, pinned by digest (`<reference>@sha256:<64 lowercase hex>`).
    #[serde(default, deserialize_with = "empty_text_is_unset")]
    #[garde(inner(custom(valid_thread_image)))]
    pub thread_image: Option<String>,
}

fn empty_text_is_unset<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.filter(|v| !v.is_empty()))
}

fn empty_path_is_unset<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PathBuf>, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|v| !v.is_empty())
        .map(PathBuf::from))
}

/// `<reference>@sha256:<64 lowercase hex>`: a reference of printable characters with no space,
/// pinned by a full digest.
fn valid_thread_image(value: &str, _ctx: &()) -> garde::Result {
    let ok = value
        .rsplit_once("@sha256:")
        .is_some_and(|(reference, hex)| {
            !reference.is_empty()
                && reference.chars().all(|c| c.is_ascii_graphic() && c != '@')
                && hex.len() == 64
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        });
    if ok {
        Ok(())
    } else {
        Err(garde::Error::new(
            "must be pinned by digest: <reference>@sha256:<64 lowercase hex digits>",
        ))
    }
}

/// `[runners.managed]` (OV2, ADR-0123 section 3).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedRunnerSection {
    /// The run root, relative to the server's working directory or absolute; made absolute at
    /// start. Default `var/runner`.
    #[serde(default = "default_managed_root")]
    pub root: String,
    /// The toolchain bundle directory; when unset the server looks beside its binary and then
    /// under the run root.
    #[serde(default)]
    pub toolchain_dir: Option<String>,
    /// A `:`-separated list of directories (OV3: the toolchain's Node, the agent CLIs the
    /// server installed, the server's own binary directory). The managed runner's tool lookups
    /// search it before `PATH`, and the supervised controller and its agents get it at the front
    /// of their `PATH`. Default empty: `PATH` as the server has it. Env
    /// `WRAPT__RUNNERS__MANAGED__EXTRA_PATH`.
    #[serde(default)]
    pub extra_path: String,
    /// The browser listener of the console gateway the server runs beside the managed local
    /// runner (ADR-0117, LC1); threads on that runner get `ws://<console_listen>` as their
    /// gateway. With `tunnel_listen`, or neither; loopback only. Unset: no console for that
    /// runner. Env `WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN`.
    #[serde(default)]
    pub console_listen: Option<SocketAddr>,
    /// That gateway's mutual-TLS tunnel listener, which the runner's threads dial (loopback
    /// only). Env `WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN`.
    #[serde(default)]
    pub tunnel_listen: Option<SocketAddr>,
}

impl ManagedRunnerSection {
    /// The managed console's two listeners, when both are configured (LC1).
    #[must_use]
    pub fn console(&self) -> Option<(SocketAddr, SocketAddr)> {
        self.console_listen.zip(self.tunnel_listen)
    }
}

/// LC1: the console listeners are a pair of different loopback addresses, or absent.
fn valid_managed(section: &ManagedRunnerSection, _ctx: &()) -> garde::Result {
    match (section.console_listen, section.tunnel_listen) {
        (None, None) => Ok(()),
        (Some(_), None) => Err(garde::Error::new(
            "tunnel_listen is required with console_listen",
        )),
        (None, Some(_)) => Err(garde::Error::new(
            "console_listen is required with tunnel_listen",
        )),
        (Some(console), _) if !console.ip().is_loopback() => Err(garde::Error::new(
            "console_listen must be a loopback address",
        )),
        (_, Some(tunnel)) if !tunnel.ip().is_loopback() => Err(garde::Error::new(
            "tunnel_listen must be a loopback address",
        )),
        (Some(console), Some(tunnel)) if console == tunnel => Err(garde::Error::new(
            "tunnel_listen must differ from console_listen",
        )),
        _ => Ok(()),
    }
}

fn default_managed_root() -> String {
    "var/runner".to_owned()
}

impl Default for ManagedRunnerSection {
    fn default() -> Self {
        Self {
            root: default_managed_root(),
            toolchain_dir: None,
            extra_path: String::new(),
            console_listen: None,
            tunnel_listen: None,
        }
    }
}

/// `[runners.host]`. The same keys as the control plane's host section.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HostRunnerSection {
    /// The enable gate.
    #[serde(default)]
    pub enabled: bool,
    /// Handles of people whose threads may run on this host on an instance with several members.
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Unattended Loop runs may use the host runner.
    #[serde(default)]
    pub allow_loops: bool,
    /// The OS user the agent runs as.
    #[serde(default)]
    pub agent_user: Option<String>,
    /// Allow the host's container daemon in a thread.
    #[serde(default)]
    pub allow_host_daemon: bool,
    /// Accept that the agent runs as the server's own user.
    #[serde(default)]
    pub acknowledge_server_user: bool,
    /// The run root.
    #[serde(default)]
    pub root: Option<String>,
    /// The toolchain bundle directory.
    #[serde(default)]
    pub toolchain_dir: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use garde::Validate;

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn parse(text: &str) -> RunnersConfig {
        toml::from_str(text).expect("parses")
    }

    #[test]
    fn the_lima_section_is_absent_by_default() {
        let cfg = parse("");
        assert!(cfg.lima.source_dir.is_none());
        assert!(cfg.lima.thread_image.is_none());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn the_lima_section_reads_both_keys() {
        let cfg = parse(&format!(
            "[lima]\nsource_dir = \"/work/wrapt.example\"\nthread_image = \"registry.example/wrapt/thread@sha256:{DIGEST}\"\n"
        ));
        assert_eq!(
            cfg.lima.source_dir.as_deref(),
            Some(std::path::Path::new("/work/wrapt.example"))
        );
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn an_empty_thread_image_is_the_same_as_an_unset_one() {
        let cfg = parse("[lima]\nthread_image = \"\"\nsource_dir = \"\"\n");
        assert!(cfg.lima.thread_image.is_none());
        assert!(cfg.lima.source_dir.is_none());
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn a_thread_image_that_is_not_pinned_by_digest_is_refused() {
        for bad in [
            "registry.example/wrapt/thread:latest",
            "registry.example/wrapt/thread",
            "registry.example/wrapt/thread@sha256:abc",
            &format!(
                "registry.example/wrapt/thread@sha256:{}",
                DIGEST.to_uppercase()
            ),
            &format!("registry.example/wrapt/thread@sha1:{DIGEST}"),
            &format!("@sha256:{DIGEST}"),
            &format!("registry.example/wrapt thread@sha256:{DIGEST}"),
            &format!("registry.example/wrapt/thread@sha256:{DIGEST}0"),
        ] {
            let cfg = parse(&format!("[lima]\nthread_image = \"{bad}\"\n"));
            assert!(cfg.validate().is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn unknown_keys_in_the_lima_section_are_refused() {
        assert!(toml::from_str::<RunnersConfig>("[lima]\nvm_name = \"x\"\n").is_err());
    }
}
