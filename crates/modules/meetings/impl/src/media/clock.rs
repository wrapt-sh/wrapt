//! The three clocks of a recorded meeting (CC3 plan D5) and the one pure mapping
//! between them. The same mapping and vectors exist in `@wrapt/media/player`.
//!
//! * the **transcript clock**: milliseconds from `transcript_started_at`, the absolute time of
//!   the first transcript line. Links, transcript lines and chapters use it;
//! * **absolute time**: milliseconds since the Unix epoch;
//! * the **playback clock**: the parts back to back, pauses removed. Each part has an
//!   `offset_ms` on it, and its own HLS timeline starts at 0 (part-local time).

use uuid::Uuid;

/// One packaged part on the clocks. Times are milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartClock {
    /// The recording id.
    pub id: Uuid,
    /// When the part started.
    pub started_ms: i64,
    /// How long the part plays.
    pub duration_ms: i64,
    /// Where the part starts on the playback clock.
    pub offset_ms: i64,
}

impl PartClock {
    /// When the part ends, in absolute time.
    #[must_use]
    pub const fn ended_ms(&self) -> i64 {
        self.started_ms + self.duration_ms
    }
}

/// Lays parts (already ordered by start) back to back on the playback clock.
#[must_use]
pub fn layout(parts: &[(Uuid, i64, i64)]) -> Vec<PartClock> {
    let mut offset = 0;
    parts
        .iter()
        .map(|&(id, started_ms, duration_ms)| {
            let duration_ms = duration_ms.max(0);
            let part = PartClock {
                id,
                started_ms,
                duration_ms,
                offset_ms: offset,
            };
            offset += duration_ms;
            part
        })
        .collect()
}

/// The length of the playback timeline.
#[must_use]
pub fn total_ms(parts: &[PartClock]) -> i64 {
    parts.last().map_or(0, |p| p.offset_ms + p.duration_ms)
}

/// Where a moment lands on the playback clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    /// Inside a part: the playback time.
    At(i64),
    /// Before a part, in a pause or before the first part: the start of the next part.
    Next(i64),
    /// After the last part ended: the line has no play control.
    NotInRecording,
}

impl Playback {
    /// The playback time, if the moment is in the recording or can snap to the next part.
    #[must_use]
    pub const fn ms(self) -> Option<i64> {
        match self {
            Self::At(ms) | Self::Next(ms) => Some(ms),
            Self::NotInRecording => None,
        }
    }
}

/// Transcript time to absolute time.
#[must_use]
pub const fn transcript_to_absolute(anchor_ms: i64, transcript_ms: i64) -> i64 {
    anchor_ms + transcript_ms
}

/// Absolute time to the playback clock.
#[must_use]
pub fn absolute_to_playback(parts: &[PartClock], absolute_ms: i64) -> Playback {
    for p in parts {
        if absolute_ms < p.started_ms {
            return Playback::Next(p.offset_ms);
        }
        if absolute_ms < p.ended_ms() || (p.duration_ms == 0 && absolute_ms == p.started_ms) {
            return Playback::At(p.offset_ms + (absolute_ms - p.started_ms));
        }
    }
    Playback::NotInRecording
}

/// Transcript time to the playback clock.
#[must_use]
pub fn transcript_to_playback(parts: &[PartClock], anchor_ms: i64, transcript_ms: i64) -> Playback {
    absolute_to_playback(parts, transcript_to_absolute(anchor_ms, transcript_ms))
}

/// Playback time to transcript time (highlighting the current line, "Copy link at current time");
/// `None` after the end of the timeline.
#[must_use]
pub fn playback_to_transcript(
    parts: &[PartClock],
    anchor_ms: i64,
    playback_ms: i64,
) -> Option<i64> {
    let p = parts
        .iter()
        .rev()
        .find(|p| playback_ms >= p.offset_ms)
        .filter(|p| playback_ms <= p.offset_ms + p.duration_ms)?;
    Some(p.started_ms + (playback_ms - p.offset_ms) - anchor_ms)
}

/// A moment in a part's own timeline (cue times). The caller clips intervals to the part.
#[must_use]
pub const fn part_local(part: &PartClock, absolute_ms: i64) -> i64 {
    absolute_ms - part.started_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn a_recording_that_starts_five_minutes_after_the_transcript() {
        // The transcript starts at t=1_000_000 ms; the recording starts 5 minutes later and runs
        // 10 minutes.
        let anchor = 1_000_000;
        let parts = layout(&[(id(1), anchor + 300_000, 600_000)]);
        assert_eq!(
            transcript_to_playback(&parts, anchor, 0),
            Playback::Next(0),
            "before the recording: snaps to its start"
        );
        assert_eq!(
            transcript_to_playback(&parts, anchor, 299_999),
            Playback::Next(0)
        );
        assert_eq!(
            transcript_to_playback(&parts, anchor, 300_000),
            Playback::At(0)
        );
        assert_eq!(
            transcript_to_playback(&parts, anchor, 360_000),
            Playback::At(60_000)
        );
        assert_eq!(
            playback_to_transcript(&parts, anchor, 60_000),
            Some(360_000)
        );
    }

    #[test]
    fn two_parts_with_a_pause_between_them() {
        // Part one: 0 to 10 min. Pause 10 to 13 min. Part two: 13 to 20 min.
        let anchor = 5_000;
        let parts = layout(&[(id(1), anchor, 600_000), (id(2), anchor + 780_000, 420_000)]);
        assert_eq!(parts[1].offset_ms, 600_000, "parts are back to back");
        assert_eq!(total_ms(&parts), 1_020_000);
        // In the pause: the start of the next part.
        assert_eq!(
            transcript_to_playback(&parts, anchor, 700_000),
            Playback::Next(600_000)
        );
        // The last moment of part one and the first of part two.
        assert_eq!(
            transcript_to_playback(&parts, anchor, 599_999),
            Playback::At(599_999)
        );
        assert_eq!(
            transcript_to_playback(&parts, anchor, 780_000),
            Playback::At(600_000)
        );
        assert_eq!(
            transcript_to_playback(&parts, anchor, 900_000),
            Playback::At(720_000)
        );
        // And back.
        assert_eq!(
            playback_to_transcript(&parts, anchor, 720_000),
            Some(900_000)
        );
        assert_eq!(playback_to_transcript(&parts, anchor, 5_000_000), None);
    }

    #[test]
    fn a_time_after_the_recording_ends_is_not_in_the_recording() {
        let anchor = 0;
        let parts = layout(&[(id(1), 60_000, 120_000)]);
        assert_eq!(
            transcript_to_playback(&parts, anchor, 180_000),
            Playback::NotInRecording
        );
        assert_eq!(transcript_to_playback(&parts, anchor, 180_000).ms(), None);
        assert_eq!(transcript_to_playback(&parts, anchor, 10).ms(), Some(0));
    }

    #[test]
    fn cue_times_are_part_local() {
        let parts = layout(&[(id(1), 0, 100_000), (id(2), 200_000, 100_000)]);
        assert_eq!(part_local(&parts[1], 230_000), 30_000);
    }
}
