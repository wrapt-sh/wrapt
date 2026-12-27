use super::*;

#[tokio::test]
async fn deferred_capacity_covers_maximum_restore_burst_and_other_messages() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = Config::default();
    let parts = config
        .archive_max_bytes
        .div_ceil(3)
        .saturating_mul(4)
        .div_ceil(wrapt_threadd::archive::PART_BYTES);
    let (s, mut p) = start(&cfg, config).await;
    let mut deferred = s.handle.subscribe_deferred();
    for _ in 0..parts + 128 {
        p.send(
            json!({"t":"restore_unavailable","agent":"codex","session_id":SESSION,"reason":"none"}),
        )
        .await;
    }
    barrier(&mut p).await;
    assert!(
        deferred.try_recv().is_ok(),
        "maximum legitimate restore burst lagged its deferred receiver"
    );
    s.shutdown().await;
}

#[rstest::rstest]
#[case("claude", CLAUDE_PATH)]
#[case("codex", CODEX_PATH)]
#[tokio::test]
async fn restore_reassembles_out_of_order_verifies_and_publishes_private_file(
    #[case] agent: &'static str,
    #[case] path: &str,
) {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    s.handle.archive().track(agent, SESSION).await.unwrap();
    let content = random_bytes(4096);
    let task = begin_restore(&s, &mut p, agent).await;
    for part in restore_parts(agent, path, &content, 32).into_iter().rev() {
        p.send(part).await;
    }
    assert_eq!(task.await.unwrap(), RestoreResult::Restored);
    let target = home(&cfg, agent).join(path);
    assert_eq!(std::fs::read(&target).unwrap(), content);
    assert_mode(&target, 0o600);
    let mut parent = target.parent().unwrap();
    while parent != cfg.data_root.join("home") {
        assert_mode(parent, 0o700);
        parent = parent.parent().unwrap();
    }
    s.handle.archive().check().await;
    no_message(&mut p, "archive").await;
    assert_eq!(
        s.handle
            .archive()
            .restore_if_missing(agent, SESSION, Duration::from_secs(1))
            .await,
        RestoreResult::Present
    );
    no_message(&mut p, "need_restore").await;
    s.shutdown().await;
}

#[rstest::rstest]
#[case("sha", CLAUDE_PATH)]
#[case("path", "projects/../session.jsonl")]
#[case("path", "/tmp/fictional-archive-session.jsonl")]
#[case("path", "projects//session.jsonl")]
#[case("path", "projects/example/wrong-session.jsonl")]
#[case("gzip", CLAUDE_PATH)]
#[case("base64", CLAUDE_PATH)]
#[tokio::test]
async fn restore_refuses_invalid_content_or_path_without_writing(
    #[case] invalid: &str,
    #[case] path: &str,
) {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let task = begin_restore(&s, &mut p, "claude").await;
    let mut part =
        restore_parts("claude", path, b"fictional archived session", 768 * 1024).remove(0);
    match invalid {
        "sha" => part["sha256"] = digest(b"wrong bytes").into(),
        "gzip" => part["content_b64"] = STANDARD.encode(b"not gzip").into(),
        "base64" => part["content_b64"] = "!not base64!".into(),
        _ => {}
    }
    p.send(part).await;
    assert_eq!(task.await.unwrap(), RestoreResult::Failed);
    assert!(!home(&cfg, "claude").exists());
    s.shutdown().await;
}

#[rstest::rstest]
#[case("sha256")]
#[case("parts")]
#[case("path")]
#[tokio::test]
async fn restore_does_not_mix_inconsistent_parts(#[case] field: &str) {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let task = begin_restore(&s, &mut p, "claude").await;
    let mut parts = restore_parts("claude", CLAUDE_PATH, &random_bytes(1024), 128);
    p.send(parts.remove(0)).await;
    match field {
        "sha256" => parts[0][field] = digest(b"different archive").into(),
        "parts" => parts[0][field] = 500.into(),
        "path" => {
            parts[0][field] = CLAUDE_PATH
                .replace("-data-workspace-shop", "-elsewhere")
                .into();
        }
        _ => unreachable!(),
    }
    p.send(parts.remove(0)).await;
    assert_eq!(task.await.unwrap(), RestoreResult::Failed);
    assert!(!home(&cfg, "claude").exists());
    s.shutdown().await;
}

#[rstest::rstest]
#[case("none", RestoreResult::NotFound)]
#[case("failed", RestoreResult::Failed)]
#[tokio::test]
async fn restore_unavailable_is_a_typed_outcome(
    #[case] reason: &str,
    #[case] expected: RestoreResult,
) {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let task = begin_restore(&s, &mut p, "codex").await;
    p.send(json!({"t":"restore_unavailable","agent":"codex","session_id":SESSION,"reason":reason}))
        .await;
    assert_eq!(task.await.unwrap(), expected);
    s.shutdown().await;
}

#[tokio::test]
async fn no_restore_answer_expires_and_a_present_file_never_requests_restore() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let archive = s.handle.archive();
    let task = tokio::spawn(async move {
        archive
            .restore_if_missing("codex", SESSION, Duration::from_millis(150))
            .await
    });
    p.kind("need_restore").await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap(),
        RestoreResult::TimedOut
    );
    write_session(&cfg, "codex", CODEX_PATH, b"already present");
    assert_eq!(
        s.handle
            .archive()
            .restore_if_missing("codex", SESSION, Duration::from_secs(1))
            .await,
        RestoreResult::Present
    );
    no_message(&mut p, "need_restore").await;
    s.shutdown().await;
}

#[tokio::test]
async fn large_restore_ignores_other_sessions_accepts_duplicates_and_is_acknowledged_before_track()
{
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let content = random_bytes(2 * 1024 * 1024);
    let task = begin_restore(&s, &mut p, "codex").await;
    let parts = restore_parts("codex", CODEX_PATH, &content, 768 * 1024);
    assert!(parts.len() >= 3);
    let mut unrelated = parts[0].clone();
    unrelated["session_id"] = "another-session".into();
    p.send(unrelated).await;
    p.send(parts.last().unwrap().clone()).await;
    for part in parts.into_iter().rev() {
        p.send(part).await;
    }
    assert_eq!(task.await.unwrap(), RestoreResult::Restored);
    assert_eq!(
        std::fs::read(home(&cfg, "codex").join(CODEX_PATH)).unwrap(),
        content
    );
    s.handle.archive().track("codex", SESSION).await.unwrap();
    s.handle.archive().check().await;
    no_message(&mut p, "archive").await;
    s.shutdown().await;
}

#[tokio::test]
async fn restore_refuses_a_symlink_parent_without_writing_outside_the_home() {
    let dir = temp();
    let cfg = settings(dir.path());
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let projects = home(&cfg, "claude").join("projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::os::unix::fs::symlink(&outside, projects.join("-data-workspace-shop")).unwrap();
    let (s, mut p) = start(&cfg, Config::default()).await;
    let task = begin_restore(&s, &mut p, "claude").await;
    p.send(restore_parts("claude", CLAUDE_PATH, b"fictional session", 768 * 1024).remove(0))
        .await;
    assert_eq!(task.await.unwrap(), RestoreResult::Failed);
    assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
    s.shutdown().await;
}

#[tokio::test]
async fn incomplete_restore_times_out_without_publishing_a_partial_file() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    let archive = s.handle.archive();
    let task = tokio::spawn(async move {
        archive
            .restore_if_missing("claude", SESSION, Duration::from_millis(200))
            .await
    });
    p.kind("need_restore").await;
    let part = restore_parts("claude", CLAUDE_PATH, &random_bytes(2048), 128).remove(0);
    p.send(part).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(6), task)
            .await
            .unwrap()
            .unwrap(),
        RestoreResult::TimedOut
    );
    assert!(!home(&cfg, "claude").exists());
    s.shutdown().await;
}

#[tokio::test]
async fn oversized_restore_is_refused_before_writing() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(
        &cfg,
        Config {
            archive_max_bytes: 128,
            ..Config::default()
        },
    )
    .await;
    let task = begin_restore(&s, &mut p, "claude").await;
    p.send(restore_parts("claude", CLAUDE_PATH, &random_bytes(1024), 768 * 1024).remove(0))
        .await;
    assert_eq!(task.await.unwrap(), RestoreResult::Failed);
    assert!(!home(&cfg, "claude").exists());
    s.shutdown().await;
}
