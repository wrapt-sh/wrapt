//! The `AsUser` executor (OS4d amendment M3): every filesystem and process operation that
//! touches agent-owned state goes through one abstraction. With no agent user it is a direct
//! exec; with one, every command is wrapped as `sudo -n -u <user> -- env -i ... <program>`,
//! never `su -c` with an interpolated string.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;

/// One command: a program, arguments and the complete environment (it is never inherited).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub stdin: Option<Vec<u8>>,
}

impl Invocation {
    #[must_use]
    pub fn new(program: &str, args: &[&str]) -> Self {
        Self {
            program: program.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Self {
        self.env = env;
        self
    }

    #[must_use]
    pub fn with_stdin(mut self, stdin: Vec<u8>) -> Self {
        self.stdin = Some(stdin);
        self
    }
}

/// The result of a command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Exit code; `-1` when the process was killed by a signal.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    #[must_use]
    pub fn success(&self) -> bool {
        self.status == 0
    }
}

/// A started background process. `child` is kept by whoever must reap it; the recording
/// fake has none.
#[derive(Debug)]
pub struct Spawned {
    pub pid: u32,
    pub child: Option<Child>,
}

/// Runs commands as the agent identity.
pub trait AsUser: Send + Sync {
    /// Start `inv` in the background in its own process group, with stdout and stderr appended
    /// to `log` (opened by the controller) or discarded.
    ///
    /// # Errors
    /// The program could not be started.
    fn spawn(&self, inv: &Invocation, log: Option<&Path>) -> std::io::Result<Spawned>;

    /// Start `inv` with piped stdin and stdout (stderr discarded): the guest relay.
    ///
    /// # Errors
    /// The program could not be started.
    fn spawn_piped(&self, inv: &Invocation) -> std::io::Result<Child>;

    /// Run `inv` to completion.
    ///
    /// # Errors
    /// The program could not be started.
    fn run(&self, inv: &Invocation) -> std::io::Result<Output>;

    /// The agent user, or `None` when commands run as the server's own user.
    fn user(&self) -> Option<&str>;

    /// Whether `path` is a directory, asked as the agent identity (`test -d`): a directory the
    /// agent owns with mode 0700 is invisible to the controller.
    fn is_dir(&self, path: &Path) -> bool {
        self.test_path("-d", path)
    }

    /// Whether `path` exists, asked as the agent identity (`test -e`).
    fn exists(&self, path: &Path) -> bool {
        self.test_path("-e", path)
    }

    /// `test <flag> <path>` through [`AsUser::run`].
    fn test_path(&self, flag: &str, path: &Path) -> bool {
        self.run(
            &Invocation::new("test", &[flag, &path_str(path)])
                .with_env(vec![("PATH".to_owned(), "/bin:/usr/bin".to_owned())]),
        )
        .is_ok_and(|o| o.success())
    }
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Filesystem and process helpers built on [`AsUser::run`], so that all of them go through
/// the one executor.
pub trait AsUserExt: AsUser {
    /// `mkdir -p -m <mode> <path>` (mode in octal, for example `700`).
    ///
    /// # Errors
    /// The command could not start or failed.
    fn mkdir_p(&self, path: &Path, mode: &str) -> std::io::Result<()> {
        let out = self.run(&Invocation::new(
            "mkdir",
            &["-p", "-m", mode, &path_str(path)],
        ))?;
        check(&out, "mkdir")
    }

    /// `ln -sfn <target> <link>`: a symbolic link, replacing whatever is at `link`.
    ///
    /// # Errors
    /// The command could not start or failed.
    fn symlink(&self, target: &Path, link: &Path) -> std::io::Result<()> {
        let out = self.run(&Invocation::new(
            "ln",
            &["-sfn", &path_str(target), &path_str(link)],
        ))?;
        check(&out, "ln")
    }

    /// `rm -rf <path>`.
    ///
    /// # Errors
    /// The command could not start or failed.
    fn remove_all(&self, path: &Path) -> std::io::Result<()> {
        let out = self.run(&Invocation::new("rm", &["-rf", &path_str(path)]))?;
        check(&out, "rm")
    }

    /// Write `content` to `path` with `mode` (octal text) through `tee` and `chmod`.
    ///
    /// # Errors
    /// A command could not start or failed.
    fn put_file(&self, path: &Path, content: &[u8], mode: &str) -> std::io::Result<()> {
        let tee = Invocation::new("tee", &[&path_str(path)]).with_stdin(content.to_vec());
        check(&self.run(&tee)?, "tee")?;
        check(
            &self.run(&Invocation::new("chmod", &[mode, &path_str(path)]))?,
            "chmod",
        )
    }

    /// `kill -<signal> <pid>`; a missing process is not an error.
    ///
    /// # Errors
    /// The command could not start.
    fn kill(&self, pid: u32, signal: &str) -> std::io::Result<()> {
        self.run(&Invocation::new(
            "kill",
            &[&format!("-{signal}"), &pid.to_string()],
        ))
        .map(|_| ())
    }
}

impl<T: AsUser + ?Sized> AsUserExt for T {}

fn check(out: &Output, what: &str) -> std::io::Result<()> {
    if out.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{what} failed: {}",
            out.stderr.trim()
        )))
    }
}

fn exec(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    stdin: Option<&[u8]>,
) -> std::io::Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A program that exits before reading closes the pipe; that is not an error here.
        let _ = pipe.write_all(data);
    }
    let out = child.wait_with_output()?;
    Ok(Output {
        status: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

fn exec_spawn(
    program: &str,
    args: &[String],
    env: &[(String, String)],
    log: Option<&Path>,
) -> std::io::Result<Spawned> {
    let (out, err) = match log {
        Some(path) => {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            (Stdio::from(file.try_clone()?), Stdio::from(file))
        }
        None => (Stdio::null(), Stdio::null()),
    };
    let child = Command::new(program)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        // A group of its own, so Stop can signal the whole tree (macOS has no setsid(1)).
        .process_group(0)
        .spawn()?;
    Ok(Spawned {
        pid: child.id(),
        child: Some(child),
    })
}

fn exec_piped(program: &str, args: &[String], env: &[(String, String)]) -> std::io::Result<Child> {
    Command::new(program)
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
}

/// No agent user: a direct exec as the server's own user.
#[derive(Debug, Clone, Copy, Default)]
pub struct DirectUser;

impl AsUser for DirectUser {
    fn spawn_piped(&self, inv: &Invocation) -> std::io::Result<Child> {
        exec_piped(&inv.program, &inv.args, &inv.env)
    }

    fn spawn(&self, inv: &Invocation, log: Option<&Path>) -> std::io::Result<Spawned> {
        exec_spawn(&inv.program, &inv.args, &inv.env, log)
    }

    fn run(&self, inv: &Invocation) -> std::io::Result<Output> {
        exec(&inv.program, &inv.args, &inv.env, inv.stdin.as_deref())
    }

    fn user(&self) -> Option<&str> {
        None
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }
}

/// The command `sudo` is given for `inv`: `sudo -n -u <user> -- env -i K=V... <program> <args>`.
/// The user is a separate argument, never part of a shell string.
#[must_use]
pub fn sudo_wrap(user: &str, inv: &Invocation) -> Invocation {
    let mut args: Vec<String> = ["-n", "-u", user, "--", "env", "-i"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    args.extend(inv.env.iter().map(|(k, v)| format!("{k}={v}")));
    args.push(inv.program.clone());
    args.extend(inv.args.iter().cloned());
    Invocation {
        program: "sudo".to_owned(),
        args,
        env: Vec::new(),
        stdin: inv.stdin.clone(),
    }
}

/// An agent user: every command is wrapped with [`sudo_wrap`]. The privilege drop itself is
/// not exercised by tests (no OS users are created); only command construction is.
#[derive(Debug, Clone)]
pub struct SudoUser {
    user: String,
    path: String,
}

impl SudoUser {
    /// `path` is the `PATH` the `sudo` binary itself is started with.
    #[must_use]
    pub fn new(user: &str, path: &str) -> Self {
        Self {
            user: user.to_owned(),
            path: path.to_owned(),
        }
    }
}

impl AsUser for SudoUser {
    fn spawn_piped(&self, inv: &Invocation) -> std::io::Result<Child> {
        let w = sudo_wrap(&self.user, inv);
        let env = vec![("PATH".to_owned(), self.path.clone())];
        exec_piped(&w.program, &w.args, &env)
    }

    fn spawn(&self, inv: &Invocation, log: Option<&Path>) -> std::io::Result<Spawned> {
        let w = sudo_wrap(&self.user, inv);
        let env = vec![("PATH".to_owned(), self.path.clone())];
        exec_spawn(&w.program, &w.args, &env, log)
    }

    fn run(&self, inv: &Invocation) -> std::io::Result<Output> {
        let w = sudo_wrap(&self.user, inv);
        let env = vec![("PATH".to_owned(), self.path.clone())];
        exec(&w.program, &w.args, &env, w.stdin.as_deref())
    }

    fn user(&self) -> Option<&str> {
        Some(&self.user)
    }
}

type Responder = Box<dyn Fn(&Invocation) -> Output + Send + Sync>;

/// A fake that records every invocation (before any sudo wrapping) and answers from
/// a closure; it runs nothing.
pub struct RecordingUser {
    user: Option<String>,
    log: Mutex<Vec<Invocation>>,
    responder: Responder,
}

impl RecordingUser {
    /// Answers every command with success and empty output.
    #[must_use]
    pub fn new(user: Option<&str>) -> Self {
        Self::with_responder(user, |_| Output::default())
    }

    #[must_use]
    pub fn with_responder(
        user: Option<&str>,
        responder: impl Fn(&Invocation) -> Output + Send + Sync + 'static,
    ) -> Self {
        Self {
            user: user.map(str::to_owned),
            log: Mutex::new(Vec::new()),
            responder: Box::new(responder),
        }
    }

    /// Every invocation so far, in order.
    #[must_use]
    pub fn invocations(&self) -> Vec<Invocation> {
        self.log.lock().map(|l| l.clone()).unwrap_or_default()
    }
}

impl AsUser for RecordingUser {
    fn spawn_piped(&self, inv: &Invocation) -> std::io::Result<Child> {
        if let Ok(mut log) = self.log.lock() {
            log.push(inv.clone());
        }
        // The recorder runs nothing: hand back a harmless real process that exits at once.
        exec_piped(
            "cat",
            &[],
            &[("PATH".to_owned(), "/bin:/usr/bin".to_owned())],
        )
    }

    fn spawn(&self, inv: &Invocation, _log: Option<&Path>) -> std::io::Result<Spawned> {
        if let Ok(mut log) = self.log.lock() {
            log.push(inv.clone());
        }
        Ok(Spawned {
            pid: 4_000_000,
            child: None,
        })
    }

    fn run(&self, inv: &Invocation) -> std::io::Result<Output> {
        let out = (self.responder)(inv);
        if let Ok(mut log) = self.log.lock() {
            log.push(inv.clone());
        }
        Ok(out)
    }

    fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }
}
