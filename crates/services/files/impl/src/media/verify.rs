//! Verification of the packaged outputs (ADR-0041 `media.verify_and_clean`): every output is
//! probed, its duration must match the source's within a second, and its playlist must parse
//! and hold segments.

use super::playlist::MediaPlaylist;

/// The most a probed or playlist duration may differ from the source's, in milliseconds.
pub const DRIFT_MS: u64 = 1000;

/// What was measured of one packaged stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputCheck {
    /// `video` or `audio`, for messages.
    pub name: &'static str,
    /// The duration ffprobe reports for the stream's playlist, in milliseconds.
    pub probed_ms: u64,
    /// The parsed playlist.
    pub playlist: MediaPlaylist,
}

/// A failed check.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct VerifyError(pub String);

/// Checks every output against the source duration.
///
/// # Errors
/// The first output with no segments, an unfinished playlist or a duration more than
/// [`DRIFT_MS`] away from `source_ms`.
pub fn verify(source_ms: u64, outputs: &[OutputCheck]) -> Result<(), VerifyError> {
    if outputs.is_empty() {
        return Err(VerifyError("nothing was packaged".to_owned()));
    }
    for out in outputs {
        let fail = |why: String| VerifyError(format!("{}: {why}", out.name));
        if out.playlist.segments.is_empty() {
            return Err(fail("the playlist has no segments".to_owned()));
        }
        if !out.playlist.endlist {
            return Err(fail("the playlist is not finished".to_owned()));
        }
        for (what, got) in [
            ("probed", out.probed_ms),
            ("playlist", out.playlist.total_ms()),
        ] {
            if got.abs_diff(source_ms) > DRIFT_MS {
                return Err(fail(format!(
                    "the {what} duration {got} ms differs from the source's {source_ms} ms by more than {DRIFT_MS} ms"
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::playlist::Segment;

    fn check(name: &'static str, probed_ms: u64, segments: &[u64]) -> OutputCheck {
        OutputCheck {
            name,
            probed_ms,
            playlist: MediaPlaylist {
                version: 7,
                map_uri: Some("init.mp4".to_owned()),
                segments: segments
                    .iter()
                    .enumerate()
                    .map(|(i, d)| Segment {
                        duration_ms: *d,
                        uri: format!("seg_{i:05}.m4s"),
                    })
                    .collect(),
                endlist: true,
            },
        }
    }

    #[test]
    fn verify_accepts_outputs_within_a_second() {
        verify(
            12_000,
            &[
                check("video", 12_000, &[6000, 6000]),
                check("audio", 11_300, &[6000, 5300]),
            ],
        )
        .unwrap();
    }

    #[test]
    fn verify_rejects_duration_drift_over_1s() {
        let err = verify(12_000, &[check("video", 13_100, &[6000, 7100])]).unwrap_err();
        assert!(err.0.contains("video"), "{err}");
        // The playlist can drift while the probe is right.
        assert!(verify(12_000, &[check("audio", 12_000, &[6000, 4000])]).is_err());
        // Exactly one second is fine.
        verify(12_000, &[check("audio", 13_000, &[6000, 7000])]).unwrap();
    }

    #[test]
    fn verify_rejects_empty_or_unfinished_playlists() {
        assert!(verify(1000, &[check("video", 1000, &[])]).is_err());
        let mut open = check("video", 1000, &[1000]);
        open.playlist.endlist = false;
        assert!(verify(1000, &[open]).is_err());
        assert!(verify(1000, &[]).is_err(), "nothing was packaged");
    }
}
