//! The real [`Commands`] of the runner mode: processes and files. Thin; the logic is in
//! `runnermode`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::localserver::BoxFuture;
use crate::runnermode::{Cmd, Commands, Iface, Output, parse_ifconfig, parse_ip_addr};

/// At most this much of a command's output is kept.
const MAX_OUTPUT: usize = 256 * 1024;

pub struct SystemCommands {
    /// `<app data>/runner`: where the Lima template is written.
    dir: PathBuf,
}

impl SystemCommands {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("runner"),
        }
    }
}

/// The first existing executable of the fixed places, then a search of `PATH`.
fn find(name: &str, places: &[&str]) -> Option<PathBuf> {
    let fixed = places.iter().map(PathBuf::from).find(|p| p.is_file());
    fixed.or_else(|| {
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|p| p.is_file())
        })
    })
}

fn clip(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_OUTPUT)]).into_owned()
}

impl Commands for SystemCommands {
    fn limactl(&self) -> Option<PathBuf> {
        find(
            "limactl",
            &["/opt/homebrew/bin/limactl", "/usr/local/bin/limactl"],
        )
    }

    fn pkexec(&self) -> Option<PathBuf> {
        find("pkexec", &["/usr/bin/pkexec"])
    }

    fn os_release(&self) -> Option<String> {
        std::fs::read_to_string("/etc/os-release").ok()
    }

    fn runner_installed(&self) -> bool {
        Path::new(crate::runnermode::LINUX_UNIT).is_file()
    }

    fn run<'a>(&'a self, cmd: &'a Cmd, timeout: Duration) -> BoxFuture<'a, Output> {
        Box::pin(async move {
            let child = tokio::process::Command::new(&cmd.program)
                .args(&cmd.args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .output();
            match tokio::time::timeout(timeout, child).await {
                Ok(Ok(out)) => Output {
                    code: out.status.code(),
                    stdout: clip(&out.stdout),
                    stderr: clip(&out.stderr),
                },
                Ok(Err(e)) => Output {
                    code: None,
                    stdout: String::new(),
                    stderr: e.to_string(),
                },
                Err(_) => Output {
                    code: None,
                    stdout: String::new(),
                    stderr: "The command took too long.".to_owned(),
                },
            }
        })
    }

    fn write_template(&self, text: &str) -> std::io::Result<PathBuf> {
        use std::io::Write as _;
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join("wrapt-runner.yaml");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(text.as_bytes())?;
        Ok(path)
    }

    fn interfaces(&self) -> BoxFuture<'_, Vec<Iface>> {
        Box::pin(async move {
            let (program, args, mac): (&str, &[&str], bool) = if cfg!(target_os = "macos") {
                ("/sbin/ifconfig", &[], true)
            } else {
                ("ip", &["-4", "-o", "addr"], false)
            };
            let cmd = Cmd {
                program: PathBuf::from(program),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            };
            let out = self.run(&cmd, Duration::from_secs(10)).await;
            if mac {
                parse_ifconfig(&out.stdout)
            } else {
                parse_ip_addr(&out.stdout)
            }
        })
    }

    fn pause(&self, d: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(d))
    }
}
