//! Captions and the speaker timeline, generated from transcript lines (CC3 plan D5). Pure: the
//! database work is in `manifest`.

use super::clock::PartClock;

/// The most characters on a caption line (ADR-0041).
pub const MAX_LINE: usize = 42;
/// The most lines in a cue.
pub const MAX_LINES: usize = 2;
/// The longest a cue is shown, in milliseconds.
pub const MAX_CUE_MS: i64 = 7_000;
/// The shortest a cue is shown, in milliseconds.
const MIN_CUE_MS: i64 = 500;

/// One transcript line on the absolute clock (milliseconds since the epoch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// When the line started.
    pub start_ms: i64,
    /// When the line ended.
    pub end_ms: i64,
    /// The speaker's display name.
    pub speaker: String,
    /// The words.
    pub text: String,
}

/// One caption cue, part-local.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    /// Start, from the start of the part.
    pub start_ms: i64,
    /// End, from the start of the part.
    pub end_ms: i64,
    /// The speaker's display name.
    pub speaker: String,
    /// At most two lines of at most 42 characters.
    pub lines: Vec<String>,
}

/// Greedy word wrap to `MAX_LINE` characters; a word longer than a line is cut.
fn wrap(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut word = word.to_owned();
        while word.chars().count() > MAX_LINE {
            let head: String = word.chars().take(MAX_LINE).collect();
            word = word.chars().skip(MAX_LINE).collect();
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            lines.push(head);
        }
        let used = current.chars().count();
        if current.is_empty() {
            current = word;
        } else if used + 1 + word.chars().count() <= MAX_LINE {
            current.push(' ');
            current.push_str(&word);
        } else {
            lines.push(std::mem::take(&mut current));
            current = word;
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// The cues of `lines` for one part: only lines that overlap the part, with times relative to its
/// start, each at most 2 lines x 42 characters and 7 s. A line's time is shared by its cues in
/// proportion to their length.
#[must_use]
pub fn cues(lines: &[Line], part: &PartClock) -> Vec<Cue> {
    let mut out = Vec::new();
    for line in lines {
        let start = line.start_ms - part.started_ms;
        let end = line.end_ms - part.started_ms;
        if end < 0 || start > part.duration_ms {
            continue;
        }
        let wrapped = wrap(&line.text);
        if wrapped.is_empty() {
            continue;
        }
        let groups: Vec<Vec<String>> = wrapped.chunks(MAX_LINES).map(<[String]>::to_vec).collect();
        let weights: Vec<i64> = groups
            .iter()
            .map(|g| i64::try_from(g.iter().map(|l| l.chars().count()).sum::<usize>()).unwrap_or(1))
            .collect();
        let total: i64 = weights.iter().sum::<i64>().max(1);
        let span = (end - start).max(0);
        let mut at = start;
        for (group, weight) in groups.into_iter().zip(weights) {
            let share = span * weight / total;
            let shown = share.clamp(MIN_CUE_MS, MAX_CUE_MS);
            let cue_start = at.max(0);
            out.push(Cue {
                start_ms: cue_start,
                end_ms: cue_start + shown,
                speaker: line.speaker.clone(),
                lines: group,
            });
            at += share;
        }
    }
    out.sort_by_key(|c| (c.start_ms, c.end_ms));
    out
}

fn stamp(ms: i64) -> String {
    let ms = ms.max(0);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn voice_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '<' | '>' | '&' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Renders cues as WebVTT with `<v Name>` voice spans.
#[must_use]
pub fn webvtt(cues: &[Cue]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        let body = cue
            .lines
            .iter()
            .map(|l| escape_text(l))
            .collect::<Vec<_>>()
            .join("\n");
        out.push_str(&format!(
            "{} --> {}\n<v {}>{}</v>\n\n",
            stamp(cue.start_ms),
            stamp(cue.end_ms),
            voice_name(&cue.speaker),
            body
        ));
    }
    out
}

/// One speaking interval on the playback clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Speaking {
    /// Start.
    pub start_ms: i64,
    /// End.
    pub end_ms: i64,
    /// The speaker's display name.
    pub speaker: String,
}

/// The speaking intervals of `lines` on the playback clock: each line clipped to every part it
/// overlaps and moved to that part's offset. Lines in a pause or outside the recording are left
/// out.
#[must_use]
pub fn speaking(lines: &[Line], parts: &[PartClock]) -> Vec<Speaking> {
    let mut out = Vec::new();
    for line in lines {
        for part in parts {
            let from = line.start_ms.max(part.started_ms);
            let to = line.end_ms.min(part.ended_ms());
            if to > from {
                out.push(Speaking {
                    start_ms: part.offset_ms + (from - part.started_ms),
                    end_ms: part.offset_ms + (to - part.started_ms),
                    speaker: line.speaker.clone(),
                });
            }
        }
    }
    out.sort_by_key(|s| (s.start_ms, s.end_ms));
    out
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::media::clock::layout;

    fn line(start: i64, end: i64, who: &str, text: &str) -> Line {
        Line {
            start_ms: start,
            end_ms: end,
            speaker: who.to_owned(),
            text: text.to_owned(),
        }
    }

    #[test]
    fn long_lines_wrap_to_two_lines_of_42_and_split_into_cues_of_7_seconds() {
        let text = (0..90)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let part = layout(&[(Uuid::nil(), 0, 120_000)]);
        let got = cues(&[line(0, 60_000, "Ada Example", &text)], &part[0]);
        assert!(got.len() > 3);
        for c in &got {
            assert!(c.lines.len() <= 2);
            assert!(c.lines.iter().all(|l| l.chars().count() <= 42), "{c:?}");
            assert!(c.end_ms - c.start_ms <= 7_000);
        }
    }

    #[test]
    fn times_are_part_local_and_lines_outside_the_part_are_dropped() {
        let part = layout(&[(Uuid::nil(), 100_000, 50_000)]);
        let lines = [
            line(0, 10_000, "A", "before"),
            line(110_000, 115_000, "B", "inside"),
            line(500_000, 501_000, "C", "after"),
        ];
        let got = cues(&lines, &part[0]);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].start_ms, got[0].end_ms), (10_000, 15_000));
        assert_eq!(
            webvtt(&got),
            "WEBVTT\n\n00:00:10.000 --> 00:00:15.000\n<v B>inside</v>\n\n"
        );
    }

    #[test]
    fn markup_in_text_and_names_is_neutralised() {
        let part = layout(&[(Uuid::nil(), 0, 10_000)]);
        let got = cues(&[line(0, 1_000, "A <b>", "x < y & z")], &part[0]);
        let vtt = webvtt(&got);
        assert!(vtt.contains("<v A  b>x &lt; y &amp; z</v>"), "{vtt}");
    }

    #[test]
    fn speaking_is_clipped_to_parts_on_the_playback_clock() {
        let parts = layout(&[
            (Uuid::nil(), 0, 100_000),
            (Uuid::from_u128(1), 200_000, 100_000),
        ]);
        let lines = [
            line(90_000, 120_000, "A", "crosses the end of part one"),
            line(150_000, 160_000, "B", "in the pause"),
            line(210_000, 220_000, "C", "in part two"),
        ];
        let got = speaking(&lines, &parts);
        let simple: Vec<(i64, i64, &str)> = got
            .iter()
            .map(|s| (s.start_ms, s.end_ms, s.speaker.as_str()))
            .collect();
        assert_eq!(
            simple,
            vec![(90_000, 100_000, "A"), (110_000, 120_000, "C")]
        );
    }
}
