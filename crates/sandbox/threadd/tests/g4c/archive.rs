use super::*;

#[rstest::rstest]
#[case("claude", CLAUDE_PATH)]
#[case("codex", CODEX_PATH)]
#[tokio::test]
async fn discovery_archives_latest_matching_session_and_only_changed_content(
    #[case] agent: &str,
    #[case] path: &str,
) {
    let dir = temp();
    let cfg = settings(dir.path());
    let original = b"{\"message\":\"fictional first turn\"}\n";
    write_session(&cfg, agent, path, original);
    let other = path.replace(SESSION, "0190a1b2-0000-7000-8000-00000000000c");
    write_session(&cfg, agent, &other, b"decoy for another session");
    let older = if agent == "claude" {
        path.replace("-data-workspace-shop", "-old-project")
    } else {
        path.replace("/25/", "/24/")
    };
    let old = write_session(&cfg, agent, &older, b"older matching session");
    std::fs::File::open(old)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    let (s, mut p) = start(&cfg, Config::default()).await;
    s.handle.archive().track(agent, SESSION).await.unwrap();
    s.handle.archive().check().await;
    let parts = collect_archive(&mut p).await;
    verify_archive(&parts, agent, path, original);
    ack(&mut p, &parts[0], "stored").await;
    s.handle.archive().check().await;
    no_message(&mut p, "archive").await;
    let changed = b"{\"message\":\"fictional final turn\"}\n";
    write_session(&cfg, agent, path, changed);
    s.handle.archive().check().await;
    let next = collect_archive(&mut p).await;
    verify_archive(&next, agent, path, changed);
    assert_ne!(next[0]["id"], parts[0]["id"]);
    ack(&mut p, &next[0], "stored").await;
    s.shutdown().await;
}

#[tokio::test]
async fn periodic_archive_and_large_file_chunking_stay_within_relay_limit() {
    let dir = temp();
    let cfg = settings(dir.path());
    let content = random_bytes(2 * 1024 * 1024);
    write_session(&cfg, "codex", CODEX_PATH, &content);
    let (s, mut p) = start(
        &cfg,
        Config {
            archive_interval: Duration::from_millis(80),
            ..Config::default()
        },
    )
    .await;
    s.handle.archive().track("codex", SESSION).await.unwrap();
    let parts = collect_archive(&mut p).await;
    assert!(parts.len() >= 3);
    verify_archive(&parts, "codex", CODEX_PATH, &content);
    ack(&mut p, &parts[0], "stored").await;
    no_message(&mut p, "archive").await;
    s.shutdown().await;
}

#[tokio::test]
async fn pending_is_replayed_after_reconnect_until_stored_and_failed_retries_on_tick() {
    let dir = temp();
    let cfg = settings(dir.path());
    write_session(&cfg, "claude", CLAUDE_PATH, b"fictional session");
    let (s, mut p) = start(
        &cfg,
        Config {
            archive_interval: Duration::from_millis(80),
            ..Config::default()
        },
    )
    .await;
    s.handle.archive().track("claude", SESSION).await.unwrap();
    let parts = collect_archive(&mut p).await;
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    assert_eq!(collect_archive(&mut p).await, parts);
    ack(&mut p, &parts[0], "failed").await;
    assert_eq!(collect_archive(&mut p).await, parts);
    ack(&mut p, &parts[0], "stored").await;
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    no_message(&mut p, "archive").await;
    s.shutdown().await;
}

#[tokio::test]
async fn newer_pending_content_replaces_old_and_stale_ack_cannot_confirm_it() {
    let dir = temp();
    let cfg = settings(dir.path());
    write_session(&cfg, "claude", CLAUDE_PATH, b"first");
    let (s, mut p) = start(&cfg, Config::default()).await;
    s.handle.archive().track("claude", SESSION).await.unwrap();
    s.handle.archive().check().await;
    let first = collect_archive(&mut p).await;
    write_session(&cfg, "claude", CLAUDE_PATH, b"newer");
    s.handle.archive().check().await;
    let next = collect_archive(&mut p).await;
    verify_archive(&next, "claude", CLAUDE_PATH, b"newer");
    ack(&mut p, &first[0], "stored").await;
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    assert_eq!(collect_archive(&mut p).await, next);
    ack(&mut p, &next[0], "stored").await;
    s.shutdown().await;
}

#[tokio::test]
async fn oversize_content_emits_one_system_event_per_sha_and_stays_on_volume() {
    let dir = temp();
    let cfg = settings(dir.path());
    let content = random_bytes(4096);
    let path = write_session(&cfg, "claude", CLAUDE_PATH, &content);
    let (s, mut p) = start(
        &cfg,
        Config {
            archive_max_bytes: 128,
            ..Config::default()
        },
    )
    .await;
    s.handle.archive().track("claude", SESSION).await.unwrap();
    for _ in 0..3 {
        s.handle.archive().check().await;
    }
    no_message(&mut p, "archive").await;
    let events = s.handle.outbox.pending();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "system");
    assert_eq!(events[0]["data"]["code"], "archive.too_large");
    assert_eq!(events[0]["data"]["session_id"], SESSION);
    assert_eq!(
        events[0]["data"]["bytes"].as_u64().unwrap(),
        STANDARD.decode(encoded(&content)).unwrap().len() as u64
    );
    assert_eq!(std::fs::read(path).unwrap(), content);
    write_session(&cfg, "claude", CLAUDE_PATH, &random_bytes(8192));
    s.handle.archive().check().await;
    assert_eq!(s.handle.outbox.pending().len(), 2);
    s.shutdown().await;
}

#[tokio::test]
async fn missing_files_send_nothing_and_track_persists_for_restart() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    s.handle.archive().track("codex", SESSION).await.unwrap();
    let record = cfg.data_root.join("home/.wrapt/session.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&record).unwrap()).unwrap(),
        json!({"agent":"codex","session_id":SESSION})
    );
    assert_mode(&record, 0o644);
    s.handle.archive().check().await;
    no_message(&mut p, "archive").await;
    s.shutdown().await;
    let (s, mut p) = start(&cfg, Config::default()).await;
    let tracked = s.handle.archive().tracked().unwrap();
    assert_eq!(tracked.agent, "codex");
    assert_eq!(tracked.session_id, SESSION);
    write_session(&cfg, "codex", CODEX_PATH, b"after restart");
    s.handle.archive().check().await;
    let parts = collect_archive(&mut p).await;
    verify_archive(&parts, "codex", CODEX_PATH, b"after restart");
    ack(&mut p, &parts[0], "stored").await;
    s.shutdown().await;
}

#[tokio::test]
async fn binding_tracks_known_session_without_a_driver_report() {
    let dir = temp();
    let cfg = settings(dir.path());
    write_session(&cfg, "claude", CLAUDE_PATH, b"from binding");
    let (s, mut p) = start(&cfg, Config::default()).await;
    p.bind(3).await;
    s.handle.archive().check().await;
    let parts = collect_archive(&mut p).await;
    verify_archive(&parts, "claude", CLAUDE_PATH, b"from binding");
    ack(&mut p, &parts[0], "stored").await;
    s.shutdown().await;
}

#[tokio::test]
async fn failed_pending_archive_retries_even_if_the_volume_copy_disappears() {
    let dir = temp();
    let cfg = settings(dir.path());
    let path = write_session(&cfg, "claude", CLAUDE_PATH, b"pending volume copy");
    let (s, mut p) = start(
        &cfg,
        Config {
            archive_interval: Duration::from_millis(80),
            ..Config::default()
        },
    )
    .await;
    s.handle.archive().track("claude", SESSION).await.unwrap();
    let parts = collect_archive(&mut p).await;
    std::fs::remove_file(path).unwrap();
    ack(&mut p, &parts[0], "failed").await;
    assert_eq!(collect_archive(&mut p).await, parts);
    ack(&mut p, &parts[0], "stored").await;
    s.shutdown().await;
}

#[tokio::test]
async fn null_codex_binding_keeps_the_driver_reported_session() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    s.handle.archive().track("codex", SESSION).await.unwrap();
    let mut binding = fixture("thread_binding");
    binding["agent"] = "codex".into();
    binding["session_id"] = Value::Null;
    p.send(json!({"t":"binding", "binding":binding})).await;
    barrier(&mut p).await;
    assert_eq!(s.handle.archive().tracked().unwrap().session_id, SESSION);
    s.shutdown().await;
}
