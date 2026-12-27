//! Segment offsets, content hash and search windows (plan D16, ADR-0044 chunking).

use wrapt_core::time::Timestamp;
use wrapt_meetings::segments::{
    RawLine, Segment, Window, content_hash, relative_segments, search_windows,
};

fn ts(ms: i64) -> Timestamp {
    // 2026-10-27T10:00:00Z plus ms.
    let base: Timestamp = "2026-10-27T10:00:00Z".parse().unwrap();
    Timestamp::from_microsecond(base.as_microsecond() + ms * 1000).unwrap()
}

fn raw(start: i64, end: i64, speaker: &str, text: &str) -> RawLine {
    RawLine {
        start: ts(start),
        end: ts(end),
        speaker: speaker.into(),
        text: text.into(),
    }
}

fn seg(seq: i64, start: i64, end: i64, speaker: &str, words: usize) -> Segment {
    Segment {
        seq,
        start_ms: start,
        end_ms: end,
        speaker: speaker.into(),
        text: vec!["word"; words].join(" "),
    }
}

#[test]
fn offsets_are_relative_to_the_first_line() {
    let lines = [
        raw(5_000, 7_500, "Maya", "Hello everyone"),
        raw(7_500, 12_000, "Tomas", "Hi Maya"),
    ];
    let s = relative_segments(&lines);
    assert_eq!(s.len(), 2);
    assert_eq!((s[0].seq, s[0].start_ms, s[0].end_ms), (0, 0, 2_500));
    assert_eq!((s[1].seq, s[1].start_ms, s[1].end_ms), (1, 2_500, 7_000));
    assert_eq!(s[1].speaker, "Tomas");
}

#[test]
fn lines_are_sorted_by_start_blank_lines_dropped_and_ends_never_precede_starts() {
    let lines = [
        raw(9_000, 8_000, "B", "late but inverted"),
        raw(1_000, 2_000, "A", "first"),
        raw(3_000, 4_000, "A", "   "),
    ];
    let s = relative_segments(&lines);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0].text, "first");
    assert_eq!((s[1].start_ms, s[1].end_ms), (8_000, 8_000));
    assert!(relative_segments(&[]).is_empty());
}

#[test]
fn the_hash_is_stable_and_ignores_the_absolute_start_and_whitespace_noise() {
    let a = relative_segments(&[
        raw(0, 1_000, "A", "Hello  world"),
        raw(1_000, 2_000, "B", "Ok"),
    ]);
    let shifted = relative_segments(&[
        raw(60_000, 61_000, "A", " Hello world "),
        raw(61_000, 62_000, "B", "Ok"),
    ]);
    assert_eq!(content_hash(&a), content_hash(&shifted));
    assert_eq!(content_hash(&a).len(), 64);
}

#[test]
fn the_hash_changes_with_text_speaker_or_timing() {
    let base = relative_segments(&[raw(0, 1_000, "A", "Hello world")]);
    for other in [
        relative_segments(&[raw(0, 1_000, "A", "Hello there")]),
        relative_segments(&[raw(0, 1_000, "B", "Hello world")]),
        relative_segments(&[raw(0, 1_100, "A", "Hello world")]),
        relative_segments(&[
            raw(0, 1_000, "A", "Hello world"),
            raw(1_000, 2_000, "A", "More"),
        ]),
    ] {
        assert_ne!(content_hash(&base), content_hash(&other));
    }
    // Field boundaries are unambiguous.
    let x = relative_segments(&[raw(0, 1_000, "ab", "c")]);
    let y = relative_segments(&[raw(0, 1_000, "a", "bc")]);
    assert_ne!(content_hash(&x), content_hash(&y));
}

fn spans(w: &[Window]) -> Vec<(i64, i64)> {
    w.iter().map(|w| (w.first_seq, w.last_seq)).collect()
}

#[test]
fn windows_close_at_sixty_seconds() {
    // Ten-second segments back to back.
    let s: Vec<_> = (0..14)
        .map(|i| seg(i, i * 10_000, (i + 1) * 10_000, "A", 20))
        .collect();
    let w = search_windows(&s, &[]);
    // 0..=5 spans 60 s; the next window starts with one segment of overlap (seq 5).
    assert_eq!(spans(&w)[0], (0, 5));
    assert_eq!(w[0].start_ms, 0);
    assert_eq!(w[0].end_ms, 60_000);
    assert_eq!(spans(&w)[1].0, 5, "one segment of overlap");
    assert!(w.iter().all(|w| w.end_ms - w.start_ms <= 90_000));
    assert_eq!(w.last().unwrap().last_seq, 13, "the tail is covered");
}

#[test]
fn a_window_never_exceeds_ninety_seconds() {
    let s = vec![seg(0, 0, 50_000, "A", 10), seg(1, 50_000, 100_000, "A", 10)];
    let w = search_windows(&s, &[]);
    assert_eq!(spans(&w), vec![(0, 0), (1, 1)]);
}

#[test]
fn a_window_never_exceeds_250_words() {
    let s: Vec<_> = (0..6)
        .map(|i| seg(i, i * 5_000, (i + 1) * 5_000, "A", 100))
        .collect();
    let w = search_windows(&s, &[]);
    assert!(
        w.iter().all(|w| w.word_count <= 250),
        "{:?}",
        w.iter().map(|w| w.word_count).collect::<Vec<_>>()
    );
    assert!(w.len() >= 3);
}

#[test]
fn one_oversized_segment_is_split_by_words() {
    let s = vec![seg(0, 0, 40_000, "A", 600)];
    let w = search_windows(&s, &[]);
    assert_eq!(w.len(), 3, "250 + 250 + 100 words");
    assert_eq!(
        w.iter().map(|w| w.word_count).collect::<Vec<_>>(),
        [250, 250, 100]
    );
    assert_eq!(w[0].start_ms, 0);
    assert_eq!(w[2].end_ms, 40_000);
    assert!(w.iter().all(|w| (w.first_seq, w.last_seq) == (0, 0)));
}

#[test]
fn a_chapter_start_breaks_a_window_without_overlap() {
    let s: Vec<_> = (0..6)
        .map(|i| seg(i, i * 5_000, (i + 1) * 5_000, "A", 10))
        .collect();
    let w = search_windows(&s, &[15_000]);
    assert_eq!(spans(&w), vec![(0, 2), (3, 5)]);
}

#[test]
fn a_pause_over_twenty_seconds_breaks_a_window_without_overlap() {
    let mut s = vec![seg(0, 0, 5_000, "A", 10), seg(1, 5_000, 10_000, "A", 10)];
    s.push(seg(2, 31_000, 36_000, "A", 10)); // 21 s gap
    s.push(seg(3, 36_000, 40_000, "A", 10));
    let w = search_windows(&s, &[]);
    assert_eq!(spans(&w), vec![(0, 1), (2, 3)]);
    // A gap of exactly twenty seconds does not break.
    let s = vec![seg(0, 0, 5_000, "A", 10), seg(1, 25_000, 30_000, "A", 10)];
    assert_eq!(spans(&search_windows(&s, &[])), vec![(0, 1)]);
}

#[test]
fn window_text_keeps_speaker_labels_and_the_anchor_names_the_main_speaker() {
    let s = vec![
        Segment {
            seq: 0,
            start_ms: 0,
            end_ms: 4_000,
            speaker: "Maya".into(),
            text: "Pricing looks right".into(),
        },
        Segment {
            seq: 1,
            start_ms: 4_000,
            end_ms: 9_000,
            speaker: "Tomas".into(),
            text: "I agree we should ship the annual plan this week".into(),
        },
    ];
    let w = search_windows(&s, &[]);
    assert_eq!(w.len(), 1);
    assert_eq!(
        w[0].text,
        "Maya: Pricing looks right\nTomas: I agree we should ship the annual plan this week"
    );
    assert_eq!(w[0].speaker.as_deref(), Some("Tomas"), "most words");
    assert_eq!(w[0].word_count, 3 + 10);
    assert!(search_windows(&[], &[]).is_empty());
}
