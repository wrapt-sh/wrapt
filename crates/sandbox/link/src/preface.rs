//! The preface (D2): the version negotiation, one JSON line each way inside the authenticated
//! TLS session, before any stream.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::timeout,
};

use crate::error::LinkError;

/// The longest preface or answer line, in bytes without the newline.
pub const PREFACE_MAX: usize = 1024;
/// The preface and its answer must arrive within this time.
pub const PREFACE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the runner writes first: the versions it speaks, its agent version and the pairing it
/// holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preface {
    /// Link versions the runner speaks.
    pub versions: Vec<u16>,
    /// The runner's `wrapt-sandbox` version.
    pub agent: String,
    /// The pairing id the runner holds.
    pub pairing: String,
}

impl Preface {
    /// The line to write: JSON and a newline.
    ///
    /// # Errors
    /// [`LinkError::PrefaceTooLarge`] over [`PREFACE_MAX`].
    pub fn to_line(&self) -> Result<Vec<u8>, LinkError> {
        line_of(self)
    }
}

/// The accepting side's pairing is awaiting confirmation or confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AcceptedState {
    /// Pending: only `/control` may open.
    Pending,
    /// Confirmed: all stream kinds.
    Confirmed,
}

/// How a pairing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndedState {
    /// An admin cancelled it.
    Cancelled,
    /// A confirmed adoption replaced it.
    Replaced,
}

/// Which side must be updated after a version mismatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateSide {
    /// "Update this runner".
    Runner,
    /// "Update Wrapt".
    Wrapt,
}

/// Why the accepting side refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No common version.
    VersionUnsupported {
        /// What Wrapt supports.
        supported: Vec<u16>,
        /// The side to update.
        update: UpdateSide,
    },
    /// The pairing ended.
    PairingEnded {
        /// Cancelled or replaced.
        state: EndedState,
    },
    /// No pairing with that id, key and direction.
    PairingUnknown,
}

/// The accepting side's one-line answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefaceAnswer {
    /// The link serves the pairing at `version`.
    Accepted {
        /// The negotiated version.
        version: u16,
        /// Pending or confirmed.
        state: AcceptedState,
    },
    /// The link is refused and closed.
    Refused(Refusal),
    /// Wrapt has moved (link version 2): the runner persists the new address, answers with a
    /// `moved_ack` line and the link closes.
    Moved(MovedNotice),
}

/// Which way the runner works after Wrapt moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MovedDirection {
    /// The runner dials the new Wrapt's upgrade route (a server).
    RunnerDials,
    /// The new Wrapt dials the runner (a computer).
    WraptDials,
}

/// What a `moved` answer carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedNotice {
    /// The new Wrapt's origin (https, or http on loopback).
    pub to: String,
    /// How the runner works from now on.
    pub direction: MovedDirection,
    /// The origin's certificate comes from its own local authority (a home network): the
    /// runner's outer TLS to it must not require a public chain. The inner pinned TLS still
    /// authenticates Wrapt.
    pub local_certificate: bool,
}

/// The wire form: field order is the serialised order.
#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supported: Option<Vec<u16>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update: Option<UpdateSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direction: Option<MovedDirection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_certificate: Option<bool>,
}

impl Wire {
    const EMPTY: Self = Self {
        refused: None,
        version: None,
        supported: None,
        update: None,
        state: None,
        moved: None,
        direction: None,
        local_certificate: None,
    };
}

fn state_name<T: Serialize>(state: &T) -> Option<String> {
    serde_json::to_value(state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
}

fn state_from<T: for<'de> Deserialize<'de>>(name: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
}

impl Serialize for PrefaceAnswer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Accepted { version, state } => Wire {
                version: Some(*version),
                state: state_name(state),
                ..Wire::EMPTY
            },
            Self::Moved(notice) => Wire {
                moved: Some(notice.to.clone()),
                direction: Some(notice.direction),
                local_certificate: Some(notice.local_certificate),
                ..Wire::EMPTY
            },
            Self::Refused(Refusal::VersionUnsupported { supported, update }) => Wire {
                refused: Some("link_version_unsupported".into()),
                supported: Some(supported.clone()),
                update: Some(*update),
                ..Wire::EMPTY
            },
            Self::Refused(Refusal::PairingEnded { state }) => Wire {
                refused: Some("pairing_ended".into()),
                state: state_name(state),
                ..Wire::EMPTY
            },
            Self::Refused(Refusal::PairingUnknown) => Wire {
                refused: Some("pairing_unknown".into()),
                ..Wire::EMPTY
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PrefaceAnswer {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let wire = Wire::deserialize(deserializer)?;
        if let Some(to) = wire.moved {
            if wire.refused.is_some() {
                return Err(D::Error::custom("moved and refused together"));
            }
            return Ok(Self::Moved(MovedNotice {
                to,
                direction: wire
                    .direction
                    .ok_or_else(|| D::Error::missing_field("direction"))?,
                local_certificate: wire.local_certificate.unwrap_or(false),
            }));
        }
        match wire.refused.as_deref() {
            None => {
                let version = wire
                    .version
                    .ok_or_else(|| D::Error::missing_field("version"))?;
                let state = wire
                    .state
                    .as_deref()
                    .and_then(state_from)
                    .ok_or_else(|| D::Error::custom("unknown state"))?;
                Ok(Self::Accepted { version, state })
            }
            Some("link_version_unsupported") => Ok(Self::Refused(Refusal::VersionUnsupported {
                supported: wire
                    .supported
                    .ok_or_else(|| D::Error::missing_field("supported"))?,
                update: wire
                    .update
                    .ok_or_else(|| D::Error::missing_field("update"))?,
            })),
            Some("pairing_ended") => Ok(Self::Refused(Refusal::PairingEnded {
                state: wire
                    .state
                    .as_deref()
                    .and_then(state_from)
                    .ok_or_else(|| D::Error::custom("unknown state"))?,
            })),
            Some("pairing_unknown") => Ok(Self::Refused(Refusal::PairingUnknown)),
            Some(_) => Err(D::Error::custom("unknown refusal")),
        }
    }
}

fn line_of<T: Serialize>(value: &T) -> Result<Vec<u8>, LinkError> {
    let mut line = serde_json::to_vec(value).map_err(|e| LinkError::BadPreface(e.to_string()))?;
    if line.len() > PREFACE_MAX {
        return Err(LinkError::PrefaceTooLarge);
    }
    line.push(b'\n');
    Ok(line)
}

impl PrefaceAnswer {
    /// The line to write: JSON and a newline.
    ///
    /// # Errors
    /// [`LinkError::PrefaceTooLarge`] over [`PREFACE_MAX`].
    pub fn to_line(&self) -> Result<Vec<u8>, LinkError> {
        line_of(self)
    }
}

/// The highest version both sides speak, or the side to update: [`UpdateSide::Runner`] when the
/// runner's highest is below Wrapt's lowest, otherwise [`UpdateSide::Wrapt`].
///
/// # Errors
/// The side to update when there is no common version.
pub fn negotiate(runner: &[u16], wrapt: &[u16]) -> Result<u16, UpdateSide> {
    if let Some(common) = runner.iter().filter(|v| wrapt.contains(v)).max() {
        return Ok(*common);
    }
    match (runner.iter().max(), wrapt.iter().min()) {
        (Some(runner_highest), Some(wrapt_lowest)) if runner_highest >= wrapt_lowest => {
            Err(UpdateSide::Wrapt)
        }
        _ => Err(UpdateSide::Runner),
    }
}

/// Reads one line without consuming a byte beyond its newline, so the framing that follows
/// starts exactly after it.
///
/// # Errors
/// [`LinkError::PrefaceTooLarge`] past [`PREFACE_MAX`] bytes without a newline,
/// [`LinkError::Timeout`], [`LinkError::Closed`] on EOF, or the I/O error.
pub(crate) async fn read_line<R: AsyncRead + Unpin>(io: &mut R) -> Result<Vec<u8>, LinkError> {
    timeout(PREFACE_TIMEOUT, async {
        let mut line = Vec::with_capacity(128);
        let mut byte = [0u8; 1];
        loop {
            let n = io.read(&mut byte).await.map_err(LinkError::from_io)?;
            if n == 0 {
                return Err(LinkError::Closed);
            }
            if byte[0] == b'\n' {
                return Ok(line);
            }
            if line.len() >= PREFACE_MAX {
                return Err(LinkError::PrefaceTooLarge);
            }
            line.push(byte[0]);
        }
    })
    .await
    .map_err(|_| LinkError::Timeout)?
}
