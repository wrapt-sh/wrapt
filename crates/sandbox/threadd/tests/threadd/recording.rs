//! Recorder contracts, independently of tmux and the network.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

use flate2::read::MultiGzDecoder;
use serde_json::Value;
use sha2::{Digest, Sha256};
use wrapt_threadd::Pane;
use wrapt_threadd::recording::{Config, Recorder, SpoolChunk};
use wrapt_tunnel_api::proto::RecordingAck;

fn pane(id: &str) -> Pane {
    Pane {
        id: id.into(),
        window: "shell".into(),
        window_index: 1,
        cols: 100,
        rows: 30,
    }
}

fn config(dir: &tempfile::TempDir) -> Config {
    Config {
        run_dir: dir.path().into(),
        ..Config::default()
    }
}

fn cast(chunks: &[SpoolChunk]) -> Vec<Value> {
    let mut sorted = chunks.to_vec();
    sorted.sort_by_key(|c| c.meta.seq);
    assert_eq!(sorted[0].meta.seq, 0, "recording lost its header");
    let mut gzip = Vec::new();
    for chunk in sorted {
        let bytes = std::fs::read(&chunk.path).unwrap();
        assert_eq!(Sha256::digest(&bytes).to_vec(), chunk.meta.sha256);
        assert!(chunk.meta.ended_at_unix_ms >= chunk.meta.started_at_unix_ms);
        gzip.extend(bytes);
    }
    let mut text = String::new();
    MultiGzDecoder::new(gzip.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines[0]["version"], 2);
    assert_eq!(lines[0]["env"]["TERM"], "xterm-256color");
    let mut previous = 0.0;
    for event in &lines[1..] {
        let event = event.as_array().expect("event follows header");
        assert_eq!(event.len(), 3);
        let at = event[0].as_f64().unwrap();
        assert!(at >= previous, "event time went backwards");
        previous = at;
        assert!(matches!(event[1].as_str(), Some("o" | "r" | "m")));
        assert!(event[2].is_string());
    }
    lines
}

fn recordings(chunks: Vec<SpoolChunk>) -> BTreeMap<String, Vec<SpoolChunk>> {
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for chunk in chunks {
        grouped
            .entry(chunk.meta.recording_id.clone())
            .or_default()
            .push(chunk);
    }
    grouped
}

// Deterministic poorly compressible output, with no wall clock or random fixture dependencies.
fn output(seed: u64) -> Vec<u8> {
    let mut state = seed + 1;
    (0..512)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            32 + u8::try_from(state % 90).unwrap()
        })
        .collect()
}

#[tokio::test]
async fn markers_resize_utf8_and_gzip_members_form_one_asciicast() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.output("%1", b"hello \xf0\x9f").unwrap();
    recorder.flush().unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    recorder.output("%1", b"\x8c\x8d\n").unwrap();
    let mut resized = pane("%1");
    resized.cols = 132;
    resized.rows = 40;
    recorder.update_pane(resized).unwrap();
    recorder.mark(Some("%1"), "driver: console").unwrap();
    recorder.mark(None, "approval: allowed").unwrap();
    recorder.finish().unwrap();
    let chunks = recorder.pending();
    assert!(chunks.len() >= 2);
    let id = uuid::Uuid::parse_str(&chunks[0].meta.recording_id).unwrap();
    assert_eq!(id.get_version_num(), 7);
    let lines = cast(&chunks);
    assert_eq!(lines[0]["title"], "TH-27 shell %1");
    assert!(lines.iter().any(|e| e[1] == "r" && e[2] == "132x40"));
    assert!(
        lines
            .iter()
            .any(|e| e[1] == "m" && e[2] == "driver: console")
    );
    assert!(
        lines
            .iter()
            .any(|e| e[1] == "m" && e[2] == "approval: allowed")
    );
    let text: String = lines
        .iter()
        .filter(|e| e[1] == "o")
        .map(|e| e[2].as_str().unwrap())
        .collect();
    assert_eq!(text, "hello 🌍\n");
    assert!(recorder.last_activity("%1").is_some());
}

#[tokio::test]
async fn size_limit_chunks_uncompressed_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.chunk_bytes = 256;
    let mut recorder = Recorder::new("TH-27", cfg).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    for _ in 0..8 {
        recorder.output("%1", &[b'x'; 100]).unwrap();
    }
    recorder.finish().unwrap();
    let chunks = recorder.pending();
    assert!(chunks.len() >= 3);
    for (seq, chunk) in chunks.iter().enumerate() {
        assert_eq!(chunk.meta.seq, seq as u64);
    }
    let lines = cast(&chunks);
    let count: usize = lines
        .iter()
        .filter(|e| e[1] == "o")
        .map(|e| e[2].as_str().unwrap().len())
        .sum();
    assert_eq!(count, 800);
}

#[tokio::test(start_paused = true)]
async fn timer_closes_chunks_at_the_shared_interval() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.output("%1", b"first").unwrap();
    tokio::time::advance(Duration::from_secs(59)).await;
    recorder.tick().unwrap();
    assert!(recorder.pending().is_empty());
    tokio::time::advance(Duration::from_secs(1)).await;
    recorder.tick().unwrap();
    assert_eq!(recorder.pending().len(), 1);
    recorder.output("%1", b"second").unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
    recorder.tick().unwrap();
    assert_eq!(recorder.pending().len(), 2);
    cast(&recorder.pending());
}

#[tokio::test]
async fn spool_retains_unacked_retry_digest_and_removes_only_on_ok() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.output("%1", b"evidence").unwrap();
    recorder.flush().unwrap();
    let chunk = recorder.pending()[0].clone();
    let original = std::fs::read(&chunk.path).unwrap();
    let mut ack = RecordingAck {
        recording_id: chunk.meta.recording_id.clone(),
        seq: 0,
        ok: false,
        retry: true,
    };
    recorder.acknowledge(&ack).unwrap();
    assert_eq!(recorder.pending()[0].meta.sha256, chunk.meta.sha256);
    assert_eq!(std::fs::read(&chunk.path).unwrap(), original);
    ack.recording_id = uuid::Uuid::new_v4().to_string();
    ack.ok = true;
    recorder.acknowledge(&ack).unwrap();
    assert_eq!(recorder.pending().len(), 1);
    ack.recording_id = chunk.meta.recording_id;
    ack.retry = false;
    recorder.acknowledge(&ack).unwrap();
    assert!(recorder.pending().is_empty());
    assert!(!chunk.path.exists());
}

#[tokio::test]
async fn overflow_pins_headers_rotates_and_recovery_uploads_valid_casts() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.spool_bytes = 2000;
    let mut recorder = Recorder::new("TH-27", cfg).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.flush().unwrap();
    let first = recorder.pending()[0].meta.recording_id.clone();
    for seed in 0..6 {
        recorder.output("%1", &output(seed)).unwrap();
        recorder.flush().unwrap();
        assert!(recorder.spool_bytes() <= 2000);
        for chunks in recordings(recorder.pending()).values() {
            cast(chunks);
        }
    }
    recorder.finish().unwrap();
    let groups = recordings(recorder.pending());
    assert!(
        groups.contains_key(&first),
        "the oldest pinned header fits and must survive"
    );
    assert!(groups.keys().any(|id| id != &first));
    let mut gap = false;
    for (id, chunks) in &groups {
        let lines = cast(chunks);
        if id != &first {
            assert_eq!(lines[1][1], "m");
            assert!(lines[1][2].as_str().unwrap().starts_with("recording gap: "));
            gap = true;
        }
    }
    assert!(gap);
    // Recovery receives every pending recording in sequence, acknowledges only after storage.
    for chunks in groups.values() {
        for chunk in chunks {
            recorder
                .acknowledge(&RecordingAck {
                    recording_id: chunk.meta.recording_id.clone(),
                    seq: chunk.meta.seq,
                    ok: true,
                    retry: false,
                })
                .unwrap();
        }
    }
    assert_eq!(recorder.spool_bytes(), 0);
}

#[tokio::test]
async fn pinned_headers_over_cap_drop_whole_recordings_and_mark_the_gap() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.spool_bytes = 450;
    let mut recorder = Recorder::new("TH-27", cfg).unwrap();
    for id in ["%1", "%2", "%3", "%4"] {
        recorder.add_pane(pane(id)).unwrap();
        recorder.flush().unwrap();
    }
    assert!(recorder.spool_bytes() <= 450);
    assert!(!recorder.pending().is_empty());
    for chunks in recordings(recorder.pending()).values() {
        cast(chunks);
    }
    // Free the spool, then the pane whose header was dropped must restart with a gap.
    for chunk in recorder.pending() {
        recorder
            .acknowledge(&RecordingAck {
                recording_id: chunk.meta.recording_id,
                seq: chunk.meta.seq,
                ok: true,
                retry: false,
            })
            .unwrap();
    }
    recorder.output("%1", b"after recovery").unwrap();
    recorder.remove_pane("%1").unwrap();
    let groups = recordings(recorder.pending());
    let chunks = groups
        .values()
        .find(|chunks| chunks[0].meta.pane == "%1")
        .unwrap();
    let lines = cast(chunks);
    assert_eq!(lines[1][1], "m");
    assert!(lines[1][2].as_str().unwrap().starts_with("recording gap: "));
}

#[tokio::test]
async fn shutdown_flushes_and_disappearing_panes_end_the_recording() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.add_pane(pane("%2")).unwrap();
    recorder.output("%1", b"removed").unwrap();
    recorder.remove_pane("%1").unwrap();
    recorder.output("%2", b"shutdown").unwrap();
    recorder.finish().unwrap();
    assert_eq!(recordings(recorder.pending()).len(), 2);
    for chunks in recordings(recorder.pending()).values() {
        cast(chunks);
    }
    assert!(recorder.output("%1", b"late").is_err());
}

#[tokio::test]
async fn unacked_spool_is_recovered_when_the_recorder_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.output("%1", b"persist").unwrap();
    recorder.finish().unwrap();
    let original = recorder.pending();
    drop(recorder);
    let recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    assert_eq!(recorder.pending()[0].meta, original[0].meta);
    cast(&recorder.pending());
}

#[tokio::test]
async fn window_rename_keeps_each_recording_bound_to_one_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.output("%1", b"before rename").unwrap();
    recorder.flush().unwrap();
    let mut renamed = pane("%1");
    renamed.window = "work".into();
    recorder.update_pane(renamed).unwrap();
    recorder.output("%1", b"after rename").unwrap();
    recorder.finish().unwrap();
    let groups = recordings(recorder.pending());
    assert_eq!(groups.len(), 2, "D11 binds the window on the first chunk");
    for chunks in groups.values() {
        assert!(
            chunks
                .iter()
                .all(|c| c.meta.window == chunks[0].meta.window)
        );
        cast(chunks);
    }
}

#[tokio::test(start_paused = true)]
async fn idle_activity_counts_only_output() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    assert!(recorder.last_activity("%1").is_none());
    recorder.output("%1", b"output").unwrap();
    let at = recorder.last_activity("%1").unwrap();
    tokio::time::advance(Duration::from_secs(12)).await;
    recorder.mark(None, "approval").unwrap();
    let mut resized = pane("%1");
    resized.cols = 132;
    recorder.update_pane(resized).unwrap();
    assert_eq!(recorder.last_activity("%1"), Some(at));
    recorder.output("%1", b"").unwrap();
    assert_eq!(recorder.last_activity("%1"), Some(at));
    recorder.output("%1", b"more").unwrap();
    assert!(recorder.last_activity("%1").unwrap() > at);
}

#[tokio::test]
async fn spool_reload_preserves_sequence_order_when_wall_time_moves_backwards() {
    use prost::Message;
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.flush().unwrap();
    recorder.output("%1", b"later event").unwrap();
    recorder.finish().unwrap();
    for chunk in recorder.pending() {
        let mut meta = chunk.meta;
        meta.started_at_unix_ms = if meta.seq == 0 { 2000 } else { 1000 };
        meta.ended_at_unix_ms = meta.started_at_unix_ms;
        std::fs::write(chunk.path.with_extension("meta"), meta.encode_to_vec()).unwrap();
    }
    drop(recorder);
    let recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    let seqs: Vec<_> = recorder.pending().iter().map(|c| c.meta.seq).collect();
    assert_eq!(seqs, [0, 1]);
    cast(&recorder.pending());
}

#[tokio::test]
async fn spool_cap_includes_metadata_files_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&dir);
    cfg.spool_bytes = 450;
    let mut recorder = Recorder::new("TH-27", cfg).unwrap();
    for id in ["%1", "%2", "%3", "%4"] {
        recorder.add_pane(pane(id)).unwrap();
        recorder.flush().unwrap();
        let actual: u64 = std::fs::read_dir(dir.path().join("spool"))
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        assert!(actual <= 450, "metadata must fit too: {actual} bytes");
        assert_eq!(recorder.spool_bytes() as u64, actual);
    }
}

#[tokio::test]
async fn permanent_rejection_is_retained_across_reload_and_counts_toward_cap() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.flush().unwrap();
    recorder.output("%1", &output(1)).unwrap();
    recorder.flush().unwrap();
    recorder.add_pane(pane("%2")).unwrap();
    recorder.flush().unwrap();
    let header = recorder.pending()[0].clone();
    let original = std::fs::read(&header.path).unwrap();
    let retained_bytes = recorder.spool_bytes();
    recorder
        .acknowledge(&RecordingAck {
            recording_id: header.meta.recording_id.clone(),
            seq: 0,
            ok: false,
            retry: false,
        })
        .unwrap();
    assert!(
        recorder
            .pending()
            .iter()
            .all(|c| c.meta.recording_id != header.meta.recording_id),
        "permanently rejected recording stayed pending"
    );
    assert_eq!(
        recorder.spool_bytes(),
        retained_bytes,
        "rejected evidence escaped the spool cap"
    );
    let path = dir
        .path()
        .join("spool/rejected")
        .join(header.path.file_name().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert!(path.with_extension("meta").exists());
    // Later output of a recording whose header was rejected cannot upload a headerless suffix.
    recorder.output("%1", b"after rejection").unwrap();
    recorder.flush().unwrap();
    assert!(
        recorder
            .pending()
            .iter()
            .all(|c| c.meta.recording_id != header.meta.recording_id)
    );
    drop(recorder);
    let recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    assert!(recorder.pending().iter().all(|c| c.meta.pane == "%2"));
    assert!(recorder.spool_bytes() >= retained_bytes);
    drop(recorder);
    let mut capped = config(&dir);
    capped.spool_bytes = retained_bytes - 1;
    let recorder = Recorder::new("TH-27", capped.clone()).unwrap();
    assert!(recorder.spool_bytes() <= capped.spool_bytes);
    let actual: u64 = [dir.path().join("spool"), dir.path().join("spool/rejected")]
        .iter()
        .flat_map(|directory| std::fs::read_dir(directory).unwrap())
        .map(|entry| entry.unwrap().metadata().unwrap())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum();
    assert_eq!(recorder.spool_bytes() as u64, actual);
}

#[tokio::test]
async fn window_names_encode_to_distinct_accepted_components() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    let names = [
        "feature/api".to_owned(),
        "feature\\api".into(),
        "feature%2Fapi".into(),
        ".".into(),
        "..".into(),
        String::new(),
        "line\nbreak".into(),
        "null\0byte".into(),
        "λ".repeat(120),
        "x".repeat(201),
    ];
    let mut encoded = std::collections::HashSet::new();
    for (index, name) in names.iter().enumerate() {
        let mut pane = pane(&format!("%{index}"));
        pane.window.clone_from(name);
        recorder.add_pane(pane).unwrap();
    }
    recorder.finish().unwrap();
    for chunk in recorder.pending() {
        let name = &chunk.meta.window;
        assert!(
            !name.is_empty()
                && name.len() <= 200
                && !matches!(name.as_str(), "." | "..")
                && !name.chars().any(|c| c.is_control() || "/\\".contains(c)),
            "core rejects encoded window component: {name:?}"
        );
        assert!(
            encoded.insert(name.clone()),
            "distinct window names collided"
        );
        let index: usize = chunk.meta.pane.trim_start_matches('%').parse().unwrap();
        assert_eq!(
            cast(&[chunk])[0]["title"],
            format!("TH-27 {} %{index}", names[index])
        );
    }
    assert!(encoded.contains("feature%2Fapi"));
    assert!(encoded.contains("feature%252Fapi"));
}

#[tokio::test]
async fn interrupted_rejection_keeps_recording_out_of_pending_after_reload() {
    let dir = tempfile::tempdir().unwrap();
    let mut recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    recorder.add_pane(pane("%1")).unwrap();
    recorder.flush().unwrap();
    recorder.output("%1", b"later chunk").unwrap();
    recorder.finish().unwrap();
    let header = recorder.pending()[0].clone();
    let total = recorder.spool_bytes();
    drop(recorder);
    let rejected = dir.path().join("spool/rejected");
    std::fs::create_dir(&rejected).unwrap();
    // Stop after the first payload rename: metadata and the suffix are still pending.
    std::fs::rename(
        &header.path,
        rejected.join(header.path.file_name().unwrap()),
    )
    .unwrap();
    let recorder = Recorder::new("TH-27", config(&dir)).unwrap();
    assert!(
        recorder.pending().is_empty(),
        "reload retried the suffix of a rejected recording"
    );
    assert_eq!(recorder.spool_bytes(), total);
    assert_eq!(std::fs::read_dir(rejected).unwrap().count(), 4);
}
