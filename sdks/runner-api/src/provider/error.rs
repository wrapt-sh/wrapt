/// Errors contain resource metadata only, never runtime-file contents.
#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    #[error("invalid sandbox request: {0}")]
    InvalidRequest(String),
    #[error("{kind} not found: {id}")]
    NotFound { kind: &'static str, id: String },
    #[error("sandbox operation conflicts with existing state: {0}")]
    Conflict(String),
    /// An exclusivity race may be retried with jitter. Persistent attachment or
    /// client-token conflicts use `Conflict`, which must not be retried.
    #[error("sandbox resource is busy: {0}")]
    Busy(String),
    #[error("sandbox capacity exhausted: {running} claimed, maximum {max}")]
    CapacityExhausted { running: u32, max: u32 },
    #[error("sandbox image missing: {0}")]
    ImageMissing(String),
    #[error("sandbox plane unavailable: {0}")]
    PlaneUnavailable(String),
    #[error("Docker daemon is not the threads VM: {0}")]
    NotThreadsVm(String),
    #[error("sandbox boot failed; failed units: {failed_units:?}")]
    Boot { failed_units: Vec<String> },
    #[error("sandbox operation timed out: {0}")]
    Timeout(String),
    #[error("sandbox operation unsupported: {0}")]
    Unsupported(&'static str),
    #[error("sandbox backend error: {0}")]
    Backend(String),
}

impl SandboxError {
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Timeout(_) | Self::Backend(_) | Self::Busy(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_errors_are_retryable() {
        for error in [
            SandboxError::Timeout("waiting".into()),
            SandboxError::Backend("unavailable".into()),
            SandboxError::Busy("workspace operation in progress".into()),
        ] {
            assert!(error.is_retryable());
        }
        for error in [
            SandboxError::InvalidRequest("invalid".into()),
            SandboxError::NotFound {
                kind: "machine",
                id: "missing".into(),
            },
            SandboxError::Conflict("already attached".into()),
            SandboxError::CapacityExhausted { running: 3, max: 3 },
            SandboxError::ImageMissing("stable".into()),
            SandboxError::PlaneUnavailable("mirror".into()),
            SandboxError::NotThreadsVm("wrong daemon".into()),
            SandboxError::Boot {
                failed_units: vec!["docker.service".into()],
            },
            SandboxError::Unsupported("memory suspend"),
        ] {
            assert!(!error.is_retryable());
        }
    }
}
