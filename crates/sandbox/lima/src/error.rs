//! The error of every step. Its text is one line, and the CLI prints it unchanged.

/// Why a setup step failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LimaError {
    /// A tool could not be started.
    #[error("cannot run {program}: {message}")]
    Start {
        /// The program.
        program: String,
        /// Why, on one line.
        message: String,
    },
    /// A tool exited with a failure.
    #[error("{what} failed: {stderr}")]
    Failed {
        /// What was being done.
        what: String,
        /// The tool's stderr on one line.
        stderr: String,
    },
    /// `limactl` is not 2.2 up to 3.
    #[error("Lima >= 2.2.0 and < 3 is required (got: {0})")]
    Version(String),
    /// A VM of this name exists and the caller does not own it.
    #[error("a Lima VM named {0} already exists and was not created by this setup")]
    VmNameTaken(String),
    /// The VM does not exist, and this call never creates one.
    #[error("the Lima VM {0} does not exist")]
    VmMissing(String),
    /// The VM shares host directories.
    #[error(
        "the VM {vm} has host mounts ({mounts}); thread containers must not see the host. Recreate it from the template"
    )]
    Mounts {
        /// The VM.
        vm: String,
        /// The mounts as one line.
        mounts: String,
    },
    /// `limactl` printed mounts that are not JSON.
    #[error("cannot read the VM's mounts from limactl")]
    MountsUnreadable,
    /// `limactl` gave no directory for the VM.
    #[error("no Lima directory for {0}")]
    NoDir(String),
    /// The host guard failed.
    #[error("the host guard failed, so no runner profile was touched: {0}")]
    Guard(String),
    /// The VM's Docker lacks the Sysbox runtime.
    #[error(
        "the Docker daemon in {0} does not list the sysbox-runc runtime; install Sysbox there first (nothing is installed by this command)"
    )]
    NoSysbox(String),
    /// The plane network exists on another bridge.
    #[error(
        "harness-plane-out must use bridge harness-plane0; it is on another bridge, so it cannot be reused"
    )]
    PlaneBridge,
    /// An image reference that is not pinned by digest.
    #[error("the image reference must be pinned as <name>@sha256:<64 hex digits>")]
    NotPinned,
    /// Not enough disk in the VM for a build.
    #[error("the VM has {free_gib} GiB free for Docker and the image build needs {need_gib} GiB")]
    NoSpace {
        /// Whole GiB free.
        free_gib: u64,
        /// Whole GiB needed.
        need_gib: u64,
    },
    /// A script of the source tree is missing.
    #[error("{0} is missing from the source tree")]
    MissingScript(String),
    /// A script failed; `last` is the last line of its stderr.
    #[error("{what} failed: {last}")]
    Script {
        /// What was being done.
        what: String,
        /// The last stderr line, at most 300 characters.
        last: String,
    },
    /// The build printed no version line.
    #[error("the build did not print the version of the image it built")]
    NoVersion,
    /// A file operation failed.
    #[error("cannot {what} {path}: {message}")]
    Io {
        /// What was being done.
        what: String,
        /// The path.
        path: String,
        /// Why.
        message: String,
    },
    /// A name or value that must not reach a command line.
    #[error("{0}")]
    BadArgument(String),
    /// The caller cancelled; the tool's whole process group was stopped.
    #[error("cancelled")]
    Cancelled,
}

/// A message on one line.
#[must_use]
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// At most `max` characters of `text`.
#[must_use]
pub fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}
