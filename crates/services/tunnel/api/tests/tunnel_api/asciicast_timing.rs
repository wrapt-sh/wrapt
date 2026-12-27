#![allow(clippy::unwrap_used)]

use std::{collections::BTreeMap, time::Duration};

use wrapt_tunnel_api::asciicast::{EventWriter, Header};
use wrapt_tunnel_api::timing::*;

fn header() -> Header {
    Header {
        width: 132,
        height: 40,
        timestamp: 1_793_016_000,
        env: BTreeMap::from([("TERM".into(), "xterm-256color".into())]),
        title: "TH-1 shell %1".into(),
    }
}

#[test]
fn asciicast_header_json_golden() {
    assert_eq!(
        serde_json::to_string(&header()).unwrap(),
        r#"{"version":2,"width":132,"height":40,"timestamp":1793016000,"env":{"TERM":"xterm-256color"},"title":"TH-1 shell %1"}"#
    );
}

#[test]
fn asciicast_event_lines_golden_and_monotonic_clamp() {
    let mut writer = EventWriter::new(Vec::new(), &header()).unwrap();
    writer
        .output(Duration::from_micros(1_234_567), b"hello\r\n")
        .unwrap();
    writer.resize(Duration::from_secs(2), 80, 24).unwrap();
    writer
        .marker(Duration::from_secs(1), "driver: console")
        .unwrap();
    let text = String::from_utf8(writer.finish().unwrap()).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], serde_json::to_string(&header()).unwrap());
    assert_eq!(
        &lines[1..],
        &[
            r#"[1.234567, "o", "hello\r\n"]"#,
            r#"[2.000000, "r", "80x24"]"#,
            r#"[2.000000, "m", "driver: console"]"#
        ]
    );
    for line in lines {
        assert!(serde_json::from_str::<serde_json::Value>(line).is_ok());
    }
}

#[test]
fn asciicast_utf8_split_carry() {
    let mut writer = EventWriter::new(Vec::new(), &header()).unwrap();
    writer.output(Duration::from_secs(1), b"a\xf0\x9f").unwrap();
    writer.output(Duration::from_secs(2), b"\x98\x80b").unwrap();
    let text = String::from_utf8(writer.finish().unwrap()).unwrap();
    assert_eq!(
        text.lines().skip(1).collect::<Vec<_>>(),
        [r#"[1.000000, "o", "a"]"#, r#"[2.000000, "o", "😀b"]"#]
    );
}

#[test]
fn asciicast_invalid_and_unfinished_utf8_become_replacement() {
    let mut writer = EventWriter::new(Vec::new(), &header()).unwrap();
    writer
        .output(Duration::from_secs(1), b"a\xffb\xc3")
        .unwrap();
    writer.output(Duration::from_secs(2), b"(\xe2\x82").unwrap();
    let text = String::from_utf8(writer.finish().unwrap()).unwrap();
    assert_eq!(
        text.lines().skip(1).collect::<Vec<_>>(),
        [
            r#"[1.000000, "o", "a�b"]"#,
            r#"[2.000000, "o", "�("]"#,
            r#"[2.000000, "o", "�"]"#
        ]
    );
}

#[test]
fn asciicast_all_multibyte_split_positions() {
    for value in ["λ", "中", "😀"] {
        for split in 1..value.len() {
            let mut writer = EventWriter::new(Vec::new(), &header()).unwrap();
            writer
                .output(Duration::from_secs(1), &value.as_bytes()[..split])
                .unwrap();
            writer
                .marker(Duration::from_millis(1500), "between reads")
                .unwrap();
            writer
                .output(Duration::from_secs(2), &value.as_bytes()[split..])
                .unwrap();
            let text = String::from_utf8(writer.finish().unwrap()).unwrap();
            let output: Vec<serde_json::Value> = text
                .lines()
                .skip(1)
                .map(|line| serde_json::from_str(line).unwrap())
                .filter(|event: &serde_json::Value| event[1] == "o")
                .collect();
            assert_eq!(output, vec![serde_json::json!([2.0, "o", value])]);
        }
    }
}

#[test]
fn asciicast_propagates_write_errors() {
    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("recording sink failed"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    assert!(EventWriter::new(Broken, &header()).is_err());
}

#[test]
fn backoff_exponential_cap_and_reset_with_fixed_random_source() {
    let mut backoff = Backoff::new(|ceiling| ceiling);
    let actual: Vec<_> = backoff.by_ref().take(8).collect();
    let expected = [250, 500, 1000, 2000, 4000, 5000, 5000, 5000].map(Duration::from_millis);
    assert_eq!(actual, expected);
    backoff.reset();
    assert_eq!(backoff.next(), Some(Duration::from_millis(250)));
    let mut half = Backoff::new(|ceiling| ceiling / 2);
    assert_eq!(half.next(), Some(Duration::from_millis(125)));
    let mut zero = Backoff::new(|_| Duration::ZERO);
    assert_eq!(zero.next(), Some(Duration::ZERO));
}

#[test]
fn shared_limits_match_plan() {
    assert_eq!(OUTPUT_BATCH_INTERVAL, Duration::from_millis(16));
    assert_eq!(OUTPUT_BATCH_BYTES, 32 * 1024);
    assert_eq!(VIEWER_BUFFER_BYTES, 1024 * 1024);
    assert_eq!(HEARTBEAT_INTERVAL, Duration::from_secs(15));
    assert_eq!(HEARTBEAT_MISSED_LIMIT, 3);
    assert_eq!(BACKOFF_INITIAL, Duration::from_millis(250));
    assert_eq!(BACKOFF_MAX, Duration::from_secs(5));
    assert_eq!(ACCESS_RECHECK_INTERVAL, Duration::from_secs(20));
    assert_eq!(ACCESS_CHECK_TIMEOUT, Duration::from_secs(10));
    assert_eq!(AUTHORIZATION_VALIDITY, Duration::from_secs(45));
    assert_eq!(RECORDING_CHUNK_INTERVAL, Duration::from_secs(60));
    assert_eq!(RECORDING_CHUNK_BYTES, 1024 * 1024);
    assert_eq!(RECORDING_SPOOL_BYTES, 64 * 1024 * 1024);
    assert_eq!(TUNNEL_CERT_VALIDITY, Duration::from_secs(24 * 3600));
    assert_eq!(TUNNEL_CERT_RENEW_AFTER, TUNNEL_CERT_VALIDITY * 2 / 3);
    assert_eq!(SSH_CERT_VALIDITY, Duration::from_secs(15 * 60));
}
