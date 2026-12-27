//! Link version 2 (OV4g): Wrapt moved. The accepting side answers the runner's preface with
//! `moved`; the runner persists its new configuration, sends one `moved_ack` line with the same
//! address and both ends close the link. The answer travels inside the pinned mutual TLS, so
//! only a holder of Wrapt's link key can send it.

use std::future::Future;

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

pub use crate::preface::{MovedDirection, MovedNotice};
use crate::{RunnerLink, SUPPORTED_VERSIONS};
use crate::{
    error::LinkError,
    key::PeerKey,
    link::{PairingCheck, runner_h2, runner_preface},
    preface::{
        AcceptedState, EndedState, PREFACE_MAX, PREFACE_TIMEOUT, Preface, PrefaceAnswer, Refusal,
        UpdateSide, read_line,
    },
    streams::LinkIo,
};

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl MovedNotice {
    /// Whether `to` is an origin a runner may follow: `https`, or `http` to a loopback host,
    /// with a host, no credentials, query or fragment.
    #[must_use]
    pub fn origin_is_valid(&self) -> bool {
        let (secure, rest) = if let Some(rest) = self.to.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = self.to.strip_prefix("http://") {
            (false, rest)
        } else {
            return false;
        };
        if rest.is_empty()
            || rest
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '?' | '#' | '\\'))
        {
            return false;
        }
        let authority = rest.split('/').next().unwrap_or_default();
        let host = if let Some(v6) = authority.strip_prefix('[') {
            match v6.split_once(']') {
                Some((host, tail)) if tail.is_empty() || tail.starts_with(':') => host,
                _ => return false,
            }
        } else {
            authority.rsplit_once(':').map_or(authority, |(h, port)| {
                if port.parse::<u16>().is_ok() {
                    h
                } else {
                    authority
                }
            })
        };
        !host.is_empty() && (secure || is_loopback_host(host))
    }
}

/// The runner's one extra line after a `moved` answer.
#[derive(Serialize, Deserialize)]
struct AckLine {
    moved_ack: AckBody,
}

#[derive(Serialize, Deserialize)]
struct AckBody {
    to: String,
}

/// What the runner's preface produced.
#[derive(Debug)]
pub enum RunnerStarted<IO> {
    /// An accepted link, as [`runner_start`](crate::runner_start) returns it.
    Linked(RunnerLink, u16, AcceptedState),
    /// Wrapt moved: persist the new configuration, then [`MovedPending::ack`].
    Moved(MovedPending<IO>),
}

/// A `moved` answer the runner has read and not yet acknowledged.
#[derive(Debug)]
pub struct MovedPending<IO> {
    io: IO,
    notice: MovedNotice,
}

impl<IO: AsyncWrite + Unpin> MovedPending<IO> {
    /// What Wrapt said.
    #[must_use]
    pub fn notice(&self) -> &MovedNotice {
        &self.notice
    }

    /// Sends `moved_ack` with the same address and closes. Call it only after the new
    /// configuration is durably stored.
    ///
    /// # Errors
    /// [`LinkError::Timeout`] or the transport error; Wrapt then tries again later.
    pub async fn ack(mut self) -> Result<(), LinkError> {
        let mut line = serde_json::to_vec(&AckLine {
            moved_ack: AckBody {
                to: self.notice.to.clone(),
            },
        })
        .map_err(|e| LinkError::BadPreface(e.to_string()))?;
        if line.len() > PREFACE_MAX {
            return Err(LinkError::PrefaceTooLarge);
        }
        line.push(b'\n');
        timeout(PREFACE_TIMEOUT, async {
            self.io.write_all(&line).await?;
            self.io.flush().await?;
            self.io.shutdown().await
        })
        .await
        .map_err(|_| LinkError::Timeout)?
        .map_err(LinkError::from_io)
    }
}

/// Like [`runner_start`](crate::runner_start), but hands a `moved` answer to the caller.
///
/// # Errors
/// As [`runner_start`](crate::runner_start).
pub async fn runner_start_or_moved<IO>(
    mut io: IO,
    preface: &Preface,
) -> Result<RunnerStarted<IO>, LinkError>
where
    IO: LinkIo + 'static,
{
    match runner_preface(&mut io, preface).await? {
        PrefaceAnswer::Refused(refusal) => Err(LinkError::Refused(refusal)),
        PrefaceAnswer::Moved(notice) => {
            if !preface.versions.iter().any(|v| *v >= 2) {
                return Err(LinkError::BadPreface(
                    "moved to a runner that speaks version 1".into(),
                ));
            }
            Ok(RunnerStarted::Moved(MovedPending { io, notice }))
        }
        PrefaceAnswer::Accepted { version, state } => {
            if !preface.versions.contains(&version) {
                return Err(LinkError::BadPreface("a version we did not offer".into()));
            }
            let (link, version, state) = runner_h2(io, version, state).await?;
            Ok(RunnerStarted::Linked(link, version, state))
        }
    }
}

/// How telling a runner that Wrapt moved ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovedOutcome {
    /// The runner persisted its new configuration and said so with the same address.
    Acked { preface: Preface },
    /// The answer was written but no matching acknowledgement came (closed, timed out, wrong
    /// address, not an acknowledgement): try again later.
    NotAcked { preface: Preface },
    /// The runner speaks only version 1: it was answered "update this runner".
    UpdateRequired { preface: Preface },
    /// The pairing ended; the usual refusal was sent.
    Ended { preface: Preface, state: EndedState },
    /// The check did not know the pairing; the usual refusal was sent.
    Unknown { preface: Preface },
}

/// Wrapt's side of telling one runner: reads the runner's preface from `io` (which has finished
/// TLS and proved `peer`, whichever side dialed), asks `check` about the pairing, answers
/// `moved` and waits for the acknowledgement. A `Pending` or `Confirmed` verdict both get
/// `moved`; the caller's check decides which pairings are told.
///
/// # Errors
/// [`LinkError::BadPreface`], [`LinkError::PrefaceTooLarge`], [`LinkError::Timeout`] or a
/// transport error before the answer was delivered (the caller tries again).
pub async fn wrapt_answer_moved<IO, C, Fut>(
    mut io: IO,
    peer: PeerKey,
    notice: MovedNotice,
    check: C,
) -> Result<MovedOutcome, LinkError>
where
    IO: AsyncRead + AsyncWrite + Unpin,
    C: FnOnce(Preface, PeerKey) -> Fut,
    Fut: Future<Output = PairingCheck> + Send,
{
    let line = match read_line(&mut io).await {
        Ok(line) => line,
        Err(error) => {
            let _ = io.shutdown().await;
            return Err(error);
        }
    };
    let preface: Preface = match serde_json::from_slice(&line) {
        Ok(preface) => preface,
        Err(error) => {
            let _ = io.shutdown().await;
            return Err(LinkError::BadPreface(error.to_string()));
        }
    };
    let verdict = check(preface.clone(), peer).await;
    let (answer, outcome) = match verdict {
        PairingCheck::Unknown => (
            PrefaceAnswer::Refused(Refusal::PairingUnknown),
            Some(MovedOutcome::Unknown {
                preface: preface.clone(),
            }),
        ),
        PairingCheck::Ended(state) => (
            PrefaceAnswer::Refused(Refusal::PairingEnded { state }),
            Some(MovedOutcome::Ended {
                preface: preface.clone(),
                state,
            }),
        ),
        PairingCheck::Pending | PairingCheck::Confirmed => {
            if crate::preface::negotiate(&preface.versions, SUPPORTED_VERSIONS)
                .is_ok_and(|v| v >= 2)
            {
                (PrefaceAnswer::Moved(notice.clone()), None)
            } else {
                (
                    PrefaceAnswer::Refused(Refusal::VersionUnsupported {
                        supported: vec![2],
                        update: UpdateSide::Runner,
                    }),
                    Some(MovedOutcome::UpdateRequired {
                        preface: preface.clone(),
                    }),
                )
            }
        }
    };
    let written = async {
        io.write_all(&answer.to_line()?)
            .await
            .map_err(LinkError::from_io)?;
        io.flush().await.map_err(LinkError::from_io)
    };
    let written = timeout(PREFACE_TIMEOUT, written)
        .await
        .map_err(|_| LinkError::Timeout)
        .and_then(|r| r);
    if let Some(outcome) = outcome {
        let _ = io.shutdown().await;
        written?;
        return Ok(outcome);
    }
    written?;
    let acked = match read_line(&mut io).await {
        Ok(line) => {
            serde_json::from_slice::<AckLine>(&line).is_ok_and(|ack| ack.moved_ack.to == notice.to)
        }
        Err(_) => false,
    };
    let _ = io.shutdown().await;
    Ok(if acked {
        MovedOutcome::Acked { preface }
    } else {
        MovedOutcome::NotAcked { preface }
    })
}
