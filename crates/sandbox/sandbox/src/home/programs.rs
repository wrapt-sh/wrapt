//! Running a program: a fixed absolute path, a fixed argv, no shell, a cleared environment plus
//! only the named variables. The program's output is never shown to people.

use std::{
    path::Path,
    process::{Command, Stdio},
};

/// The only `PATH` any program gets (the `wrapt` program calls `docker` through it).
pub const FIXED_PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";

/// What a program did.
#[derive(Debug, Clone)]
pub struct Ran {
    /// It started and exited with status 0.
    pub ok: bool,
    /// Its standard output (lossy), for the callers that parse it.
    pub stdout: String,
}

/// Runs `program` with `args` and `env` (plus [`FIXED_PATH`]). A program that cannot start
/// counts as failed.
#[must_use]
pub fn run(program: &Path, args: &[&str], env: &[(&str, &str)]) -> Ran {
    let output = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", FIXED_PATH)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) => Ran {
            ok: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        },
        Err(_) => Ran {
            ok: false,
            stdout: String::new(),
        },
    }
}
