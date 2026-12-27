use super::*;
use secrecy::ExposeSecret;
use tokio::time::Instant;
use wrapt_threadd::{
    protocol::{SeatDelivery, SeatUnavailableReason},
    seat::AcquireError,
};

#[test]
fn seat_fixture_and_secret_debug() {
    let seat: SeatDelivery = serde_json::from_value(fixture("seat_delivery")).unwrap();
    assert_eq!(seat.fence, 41);
    assert!(!format!("{seat:?}").contains("fictional-secret-value"));
}

#[tokio::test]
async fn claude_stays_in_memory_and_scrub_removes_it() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let a = acquire(&s, &mut p, "claude_oauth_token", 3, 3).await;
    let env = s.handle.seats().environment(&a).await.unwrap();
    assert_eq!(
        env["CLAUDE_CODE_OAUTH_TOKEN"].expose_secret(),
        "fictional-claude-only-memory"
    );
    assert!(!format!("{env:?}").contains("fictional-claude-only-memory"));
    assert!(!files_contain(dir.path(), "fictional-claude-only-memory"));
    assert!(!cfg.codex_auth_path.exists());
    let r = s.handle.seats().scrub(Duration::from_secs(1)).await;
    assert!(r.write_back_confirmed);
    assert!(r.error.is_none());
    assert!(s.handle.seats().environment(&a).await.is_none());
    s.shutdown().await;
}

#[tokio::test]
async fn an_opencode_api_key_reaches_only_the_driver_environment_and_scrub_removes_it() {
    // ADR-0118 OS5c-1: each vendor's key under the variable OpenCode reads, in memory only.
    for (kind, variable) in [
        ("anthropic_api_key", "ANTHROPIC_API_KEY"),
        ("openai_api_key", "OPENAI_API_KEY"),
    ] {
        let dir = temp();
        let cfg = settings(dir.path());
        let (s, mut p) = start(&cfg).await;
        let a = acquire(&s, &mut p, kind, 3, 3).await;
        let env = s.handle.seats().environment(&a).await.unwrap();
        assert_eq!(env.len(), 1, "{kind}");
        assert_eq!(
            env[variable].expose_secret(),
            "fictional-claude-only-memory",
            "{kind}"
        );
        assert!(!format!("{env:?}").contains("fictional-claude-only-memory"));
        assert!(!files_contain(dir.path(), "fictional-claude-only-memory"));
        assert!(!cfg.codex_auth_path.exists());
        let r = s.handle.seats().scrub(Duration::from_secs(1)).await;
        assert!(r.write_back_confirmed);
        assert!(s.handle.seats().environment(&a).await.is_none());
        s.shutdown().await;
    }
}

#[tokio::test]
async fn unavailable_timeout_and_stale_seat_are_typed() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(1)).await });
    p.kind("need_seat").await;
    p.send(json!({"t":"seat_unavailable","reason":"lease_moved"}))
        .await;
    assert!(matches!(
        task.await.unwrap(),
        Err(AcquireError::Unavailable(SeatUnavailableReason::LeaseMoved))
    ));
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.acquire(Duration::from_millis(100)).await });
    p.kind("need_seat").await;
    p.send(json!({"t":"seat","delivery":fixture("seat_delivery")}))
        .await;
    assert!(matches!(task.await.unwrap(), Err(AcquireError::Timeout)));
    assert!(!cfg.codex_auth_path.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn codex_atomic_permissions_change_detection_and_original_fences() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let a = acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    assert_mode(&cfg.codex_auth_path, 0o600);
    assert_mode(cfg.codex_auth_path.parent().unwrap(), 0o700);
    s.handle.seats().check_write_back().await;
    no_message(&mut p, "write_back", Duration::from_millis(30)).await;
    std::fs::write(&cfg.codex_auth_path, "not json").unwrap();
    s.handle.seats().check_write_back().await;
    no_message(&mut p, "write_back", Duration::from_millis(30)).await;
    bind(&mut p, 4, 4, "codex_auth_json").await;
    let changed = r#"{"token":"fictional-codex-rotated"}"#;
    std::fs::write(&cfg.codex_auth_path, changed).unwrap();
    s.handle.seats().check_write_back().await;
    let wb = p.kind("write_back").await;
    assert_eq!(
        wb["credential_id"],
        fixture("seat_delivery")["credential_id"]
    );
    assert_eq!(wb["generation"], 3);
    assert_eq!(wb["fence"], 3);
    assert_eq!(wb["content"], changed);
    assert!(uuid::Uuid::parse_str(wb["id"].as_str().unwrap()).is_ok());
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
        .await;
    barrier(&mut p).await;
    s.handle.seats().check_write_back().await;
    no_message(&mut p, "write_back", Duration::from_millis(30)).await;
    a.report_limit(
        &s.handle,
        wrapt_threadd::seat::Limit {
            signal: "limit_hit".into(),
            resets_at: None,
            five_hour_pct: Some(99.0),
            weekly_pct: None,
        },
    )
    .unwrap();
    let limit = p.kind("limit").await;
    assert_eq!(limit["generation"], 3);
    assert_eq!(limit["lease_fence"], 3);
    let r = s.handle.seats().scrub(Duration::from_secs(1)).await;
    assert!(r.write_back_confirmed);
    assert!(r.error.is_none());
    assert!(!cfg.codex_auth_path.exists());
    assert!(!files_contain(dir.path(), "fictional-codex-rotated"));
    s.shutdown().await;
}

#[tokio::test]
async fn write_back_reconnect_failed_ack_and_scrub_barrier() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = wrapt_threadd::agent::Config {
        write_back_interval: Duration::from_millis(70),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    std::fs::write(&cfg.codex_auth_path, r#"{"token":"fictional-refreshed"}"#).unwrap();
    let wb = p.kind("write_back").await;
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"failed"}))
        .await;
    assert_eq!(p.kind("write_back").await, wb);
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.scrub(Duration::from_secs(2)).await });
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    assert_eq!(p.kind("write_back").await, wb);
    assert!(!task.is_finished());
    assert!(cfg.codex_auth_path.exists());
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"unchanged"}))
        .await;
    let r = task.await.unwrap();
    assert!(r.write_back_confirmed);
    assert!(r.error.is_none());
    assert!(!cfg.codex_auth_path.exists());
    s.shutdown().await;
}

struct StopHook(std::path::PathBuf);
impl wrapt_threadd::seat::StopHook for StopHook {
    fn stop(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            std::fs::write(&self.0, r#"{"token":"fictional-hook-final"}"#).unwrap();
        })
    }
}

#[tokio::test]
async fn shutdown_reads_ack_on_same_relay_and_stops_driver_before_final_check() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    p.send(credential("fictional-wrapt-token", true)).await;
    barrier(&mut p).await;
    s.handle
        .seats()
        .set_stop_hook(std::sync::Arc::new(StopHook(cfg.codex_auth_path.clone())));
    p.send(json!({"t":"shutdown","deadline_ms":1500})).await;
    let wb = p.kind("write_back").await;
    assert_eq!(wb["content"], r#"{"token":"fictional-hook-final"}"#);
    no_message(&mut p, "stopped", Duration::from_millis(50)).await;
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
        .await;
    assert_eq!(
        p.kind("stopped").await,
        // This credential-only fixture never clones its bound repository: a repository
        // directory that does not exist holds no work, so the workspace is clean.
        json!({"t":"stopped","dirty":false,"write_back_confirmed":true})
    );
    assert!(!cfg.codex_auth_path.exists());
    assert!(!cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn shutdown_deadline_scrubs_even_without_write_back_ack() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    p.send(credential("fictional-wrapt-token", true)).await;
    barrier(&mut p).await;
    std::fs::write(&cfg.codex_auth_path, r#"{"token":"fictional-last"}"#).unwrap();
    let began = Instant::now();
    p.send(json!({"t":"shutdown","deadline_ms":80})).await;
    p.kind("write_back").await;
    assert_eq!(p.kind("stopped").await["write_back_confirmed"], false);
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(!cfg.codex_auth_path.exists());
    assert!(!cfg.credentials_file.exists());
    s.shutdown().await;
}

#[tokio::test]
async fn commands_scrub_stop_and_unsupported_results() {
    for kind in ["scrub_credentials", "stop"] {
        let dir = temp();
        let cfg = settings(dir.path());
        let (s, mut p) = start(&cfg).await;
        acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
        p.send(credential("fictional-wrapt-token", true)).await;
        barrier(&mut p).await;
        p.send(json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":kind}]}))
            .await;
        assert_eq!(
            p.kind("ack").await,
            json!({"t":"ack","seq":1,"outcome":"ok"})
        );
        assert!(!cfg.codex_auth_path.exists());
        assert!(!cfg.credentials_file.exists());
        p.send(json!({"t":"commands","commands":[{"seq":2,"generation":3,"kind":"interrupt"}]}))
            .await;
        assert_eq!(
            p.kind("ack").await,
            json!({"t":"ack","seq":2,"outcome":"failed","detail":"driver not available"})
        );
        s.shutdown().await;
    }
}

#[tokio::test]
async fn latest_write_back_replaces_unacknowledged_content_and_lease_moved_finishes_it() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    let mut previous = Value::Null;
    for content in [
        r#"{"token":"fictional-first-refresh"}"#,
        r#"{"token":"fictional-second-refresh"}"#,
    ] {
        std::fs::write(&cfg.codex_auth_path, content).unwrap();
        s.handle.seats().check_write_back().await;
        let message = p.kind("write_back").await;
        assert_eq!(message["content"], content);
        assert_ne!(message["id"], previous["id"]);
        previous = message;
    }
    let last = previous;
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    assert_eq!(p.kind("write_back").await, last);
    p.send(json!({"t":"write_back_ack","id":uuid::Uuid::new_v4(),"result":"stored"}))
        .await;
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.scrub(Duration::from_secs(1)).await });
    no_message(&mut p, "stopped", Duration::from_millis(40)).await;
    assert!(!task.is_finished());
    p.send(json!({"t":"write_back_ack","id":last["id"],"result":"lease_moved"}))
        .await;
    assert!(task.await.unwrap().write_back_confirmed);
    s.shutdown().await;
}

struct SlowHook;
impl wrapt_threadd::seat::StopHook for SlowHook {
    fn stop(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn scrub_deadline_still_removes_credentials_if_stop_hook_never_finishes() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    p.send(credential("fictional-current-token", false)).await;
    barrier(&mut p).await;
    std::fs::write(
        &cfg.codex_auth_path,
        r#"{"token":"fictional-final-refresh"}"#,
    )
    .unwrap();
    s.handle
        .seats()
        .set_stop_hook(std::sync::Arc::new(SlowHook));
    let result = s.handle.seats().scrub(Duration::from_millis(50)).await;
    assert!(!result.write_back_confirmed);
    assert!(result.error.is_none());
    assert!(!cfg.codex_auth_path.exists());
    assert!(!cfg.credentials_file.exists());
    s.handle
        .seats()
        .set_stop_hook(std::sync::Arc::new(StopHook(cfg.codex_auth_path.clone())));
    s.shutdown().await;
}

#[tokio::test]
async fn command_reports_file_removal_failure_but_still_scrubs_agent_token() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    p.send(credential("fictional-current-token", false)).await;
    barrier(&mut p).await;
    std::fs::remove_file(&cfg.codex_auth_path).unwrap();
    std::fs::create_dir(&cfg.codex_auth_path).unwrap();
    p.send(
        json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"scrub_credentials"}]}),
    )
    .await;
    assert_eq!(
        p.kind("ack").await,
        json!({"t":"ack","seq":1,"outcome":"failed","detail":"Codex credential file could not be removed"})
    );
    assert!(!cfg.credentials_file.exists());
    assert!(s.handle.credentials().environment().await.is_none());
    std::fs::remove_dir(&cfg.codex_auth_path).unwrap();
    s.shutdown().await;
}

#[tokio::test]
async fn shutdown_scrub_survives_relay_disconnect() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    acquire(&s, &mut p, "codex_auth_json", 3, 3).await;
    std::fs::write(
        &cfg.codex_auth_path,
        r#"{"token":"fictional-final-refresh"}"#,
    )
    .unwrap();
    p.send(json!({"t":"shutdown","deadline_ms":1500})).await;
    let wb = p.kind("write_back").await;
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    assert_eq!(p.kind("write_back").await, wb);
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
        .await;
    assert_eq!(p.kind("stopped").await["write_back_confirmed"], true);
    assert!(!cfg.codex_auth_path.exists());
    s.shutdown().await;
}

// ---- One Codex login shared by the threads of a host runner (ADR-0054, 2026-12-09) ----

mod shared {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;

    const CREDENTIAL: &str = "0190a1b2-0000-7000-8000-00000000000d";

    /// A fictional ChatGPT `auth.json` of `account` whose access token expires at `exp`.
    fn doc(account: &str, exp: i64, refresh: &str) -> String {
        use base64::Engine as _;
        let part =
            |v: Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
        let access = format!(
            "{}.{}.sig",
            part(json!({"alg": "none"})),
            part(json!({"exp": exp}))
        );
        json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": null, "tokens": {"account_id": account,
            "access_token": access, "refresh_token": refresh}})
        .to_string()
    }

    struct Runner {
        root: tempfile::TempDir,
    }

    impl Runner {
        fn new() -> Self {
            let root = temp();
            let shared = root.path().join("codex.logins");
            std::fs::create_dir(&shared).unwrap();
            Self { root }
        }
        fn shared(&self) -> PathBuf {
            self.root.path().join("codex.logins")
        }
        fn login(&self, revision: u64) -> PathBuf {
            wrapt_threadd::codex_login::login_dir(&self.shared(), CREDENTIAL, revision)
                .join("auth.json")
        }
        /// One thread's threadd on this runner.
        async fn thread(&self, dir: &tempfile::TempDir) -> (Settings, Service, Peer) {
            let mut cfg = settings(dir.path());
            cfg.codex_auth_shared_dir = Some(self.shared());
            let (s, p) = start(&cfg).await;
            (cfg, s, p)
        }
    }

    /// Shuts a thread's threadd down, acknowledging the write-backs its release barrier flushes
    /// (the shared file differs from what was delivered once a holder refreshed it).
    async fn stop(s: Service, mut p: Peer) {
        use tokio::io::AsyncWriteExt;
        let acker = tokio::spawn(async move {
            while let Ok(Ok(Some(line))) =
                tokio::time::timeout(Duration::from_secs(5), p.read.next_line()).await
            {
                let v: Value = serde_json::from_slice(&line).unwrap_or_default();
                if v["t"] == "write_back" {
                    let ack = json!({"t":"write_back_ack","id":v["id"],"result":"unchanged"});
                    let _ = p.write.write_all(format!("{ack}\n").as_bytes()).await;
                }
            }
        });
        s.shutdown().await;
        acker.abort();
    }

    fn inode(path: &Path) -> u64 {
        std::fs::metadata(path).unwrap().ino()
    }

    #[tokio::test]
    async fn the_first_delivery_creates_the_login_file_and_links_the_thread_to_it() {
        let runner = Runner::new();
        let dir = temp();
        let (cfg, s, mut p) = runner.thread(&dir).await;
        let first = doc("acct-a", 1_900_000_000, "rt-1");
        let a = acquire_doc(&s, &mut p, 3, 3, &first, 1).await.unwrap();
        assert_eq!(a.login_revision, 1);
        let file = runner.login(1);
        assert_eq!(std::fs::read_link(&cfg.codex_auth_path).unwrap(), file);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), first);
        assert_mode(&file, 0o600);
        assert_mode(file.parent().unwrap(), 0o700);
        // Codex refreshes through the link; the write-back names the login revision.
        let refreshed = doc("acct-a", 1_900_003_600, "rt-2");
        std::fs::write(&cfg.codex_auth_path, &refreshed).unwrap();
        s.handle.seats().check_write_back().await;
        let wb = p.kind("write_back").await;
        assert_eq!(wb["content"], refreshed);
        assert_eq!(wb["login_revision"], 1);
        p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
            .await;
        stop(s, p).await;
    }

    /// How the holder's Codex changed the file before the second thread's delivery arrived.
    #[derive(Clone, Copy, Debug)]
    enum Change {
        /// Codex 0.163: truncate and write in place.
        InPlace,
        /// Codex 0.175: a temp file renamed over it.
        Renamed,
        /// Caught mid-write: not JSON.
        HalfWritten,
        /// Nothing: the delivery is even newer than the file.
        NewerDelivery,
    }

    #[tokio::test]
    async fn a_second_thread_joins_a_held_login_and_never_writes_it() {
        for change in [
            Change::InPlace,
            Change::Renamed,
            Change::HalfWritten,
            Change::NewerDelivery,
        ] {
            let runner = Runner::new();
            let (da, db) = (temp(), temp());
            let (cfg_a, sa, mut pa) = runner.thread(&da).await;
            let (cfg_b, sb, mut pb) = runner.thread(&db).await;
            let pool = doc("acct-a", 1_900_000_000, "rt-1");
            acquire_doc(&sa, &mut pa, 3, 3, &pool, 1).await.unwrap();
            let file = runner.login(1);
            let refreshed = doc("acct-a", 1_900_003_600, "rt-2");
            match change {
                Change::InPlace => std::fs::write(&cfg_a.codex_auth_path, &refreshed).unwrap(),
                Change::Renamed => {
                    let tmp = file.with_file_name(".auth-fictional");
                    std::fs::write(&tmp, &refreshed).unwrap();
                    std::fs::rename(&tmp, &file).unwrap();
                }
                Change::HalfWritten => std::fs::write(&file, "{\"auth_mode\": \"chat").unwrap(),
                Change::NewerDelivery => {}
            }
            let before = (std::fs::read(&file).unwrap(), inode(&file));
            let delivery = match change {
                Change::NewerDelivery => doc("acct-a", 1_900_007_200, "rt-9"),
                _ => pool.clone(),
            };
            acquire_doc(&sb, &mut pb, 5, 5, &delivery, 1).await.unwrap();
            assert_eq!(
                std::fs::read_link(&cfg_b.codex_auth_path).unwrap(),
                file,
                "{change:?}"
            );
            assert_eq!(
                (std::fs::read(&file).unwrap(), inode(&file)),
                before,
                "{change:?}"
            );
            if matches!(change, Change::InPlace | Change::Renamed) {
                // The joined content is newer than the pool's: it is written back.
                sb.handle.seats().check_write_back().await;
                let wb = pb.kind("write_back").await;
                assert_eq!(wb["content"], refreshed, "{change:?}");
                pb.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
                    .await;
            }
            stop(sa, pa).await;
            stop(sb, pb).await;
        }
    }

    #[tokio::test]
    async fn with_no_live_holder_a_leftover_file_is_kept_only_when_at_least_as_new() {
        let delivery = doc("acct-a", 1_900_003_600, "rt-2");
        for (leftover, kept) in [
            (doc("acct-a", 1_900_007_200, "rt-3"), true),
            (doc("acct-a", 1_900_000_000, "rt-1"), false),
            ("{\"auth_mode\": \"chat".to_owned(), false),
            (doc("acct-b", 1_900_007_200, "rt-b"), false),
        ] {
            let runner = Runner::new();
            let file = runner.login(1);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, &leftover).unwrap();
            let dir = temp();
            let (_, s, mut p) = runner.thread(&dir).await;
            acquire_doc(&s, &mut p, 3, 3, &delivery, 1).await.unwrap();
            let want = if kept { &leftover } else { &delivery };
            assert_eq!(&std::fs::read_to_string(&file).unwrap(), want, "{leftover}");
            stop(s, p).await;
        }
    }

    #[tokio::test]
    async fn a_late_delivery_of_an_earlier_login_never_touches_the_newer_one() {
        let runner = Runner::new();
        let (da, db) = (temp(), temp());
        let (cfg_a, sa, mut pa) = runner.thread(&da).await;
        let (cfg_b, sb, mut pb) = runner.thread(&db).await;
        // The administrator's new login (revision 2, account B) is published and held.
        let login_b = doc("acct-b", 1_900_000_000, "rt-b");
        acquire_doc(&sa, &mut pa, 3, 3, &login_b, 2).await.unwrap();
        let file_b = runner.login(2);
        let before = (std::fs::read(&file_b).unwrap(), inode(&file_b));
        // A delivery of the previous login (revision 1, account A, newer tokens) arrives late.
        let login_a = doc("acct-a", 1_900_009_000, "rt-a");
        acquire_doc(&sb, &mut pb, 5, 5, &login_a, 1).await.unwrap();
        assert_eq!(
            std::fs::read_link(&cfg_b.codex_auth_path).unwrap(),
            runner.login(1)
        );
        assert_eq!((std::fs::read(&file_b).unwrap(), inode(&file_b)), before);
        assert_eq!(std::fs::read_link(&cfg_a.codex_auth_path).unwrap(), file_b);
        stop(sa, pa).await;
        stop(sb, pb).await;
    }

    #[tokio::test]
    async fn the_last_holder_removes_the_login_and_a_dead_holder_does_not_keep_it() {
        let runner = Runner::new();
        let (da, db, dc, dd) = (temp(), temp(), temp(), temp());
        let (cfg_a, sa, mut pa) = runner.thread(&da).await;
        let (cfg_b, sb, mut pb) = runner.thread(&db).await;
        let login = doc("acct-a", 1_900_000_000, "rt-1");
        acquire_doc(&sa, &mut pa, 3, 3, &login, 1).await.unwrap();
        acquire_doc(&sb, &mut pb, 3, 3, &login, 1).await.unwrap();
        let file = runner.login(1);
        let r = sa.handle.seats().scrub(Duration::from_secs(2)).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(std::fs::symlink_metadata(&cfg_a.codex_auth_path).is_err());
        assert!(file.exists(), "the second thread still holds it");
        let r = sb.handle.seats().scrub(Duration::from_secs(2)).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(std::fs::symlink_metadata(&cfg_b.codex_auth_path).is_err());
        assert!(!file.exists(), "the last holder removed it");
        assert!(!files_contain(&runner.shared(), "rt-1"));
        // A holder whose link vanished (its memory volume was unmounted) is dead.
        let (cfg_c, sc, mut pc) = runner.thread(&dc).await;
        acquire_doc(&sc, &mut pc, 3, 3, &login, 1).await.unwrap();
        std::fs::remove_file(&cfg_c.codex_auth_path).unwrap();
        let (_, sd, mut pd) = runner.thread(&dd).await;
        acquire_doc(&sd, &mut pd, 5, 5, &login, 1).await.unwrap();
        let r = sd.handle.seats().scrub(Duration::from_secs(2)).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(!file.exists(), "a dead holder does not keep the login");
        for (s, p) in [(sa, pa), (sb, pb), (sc, pc), (sd, pd)] {
            stop(s, p).await;
        }
    }

    #[tokio::test]
    async fn a_missing_shared_directory_fails_the_seat_and_creates_nothing() {
        let runner = Runner::new();
        std::fs::remove_dir(runner.shared()).unwrap();
        let dir = temp();
        let (cfg, s, mut p) = runner.thread(&dir).await;
        let login = doc("acct-a", 1_900_000_000, "rt-1");
        assert!(matches!(
            acquire_doc(&s, &mut p, 3, 3, &login, 1).await,
            Err(AcquireError::Storage)
        ));
        assert!(!runner.shared().exists());
        assert!(std::fs::symlink_metadata(&cfg.codex_auth_path).is_err());
        assert!(!files_contain(dir.path(), "rt-1"));
        stop(s, p).await;
    }

    /// PR review M1: a delivery that left the core before the last holder refreshed and released
    /// must not bring back the older pair once the file is gone; threadd asks the core again.
    #[tokio::test]
    async fn a_late_delivery_after_the_last_holder_left_does_not_restore_an_older_pair() {
        let runner = Runner::new();
        let (da, db) = (temp(), temp());
        let (cfg_a, sa, mut pa) = runner.thread(&da).await;
        let (_, sb, mut pb) = runner.thread(&db).await;
        let t1 = doc("acct-a", 1_900_000_000, "rt-1");
        acquire_doc(&sa, &mut pa, 3, 3, &t1, 1).await.unwrap();
        // A's Codex refreshes; A's lease ends: its scrub flushes the write-back, then removes the
        // file (the last holder).
        let t2 = doc("acct-a", 1_900_003_600, "rt-2");
        std::fs::write(&cfg_a.codex_auth_path, &t2).unwrap();
        let seats = sa.handle.seats();
        let (r, ()) = tokio::join!(seats.scrub(Duration::from_secs(5)), async {
            let wb = pa.kind("write_back").await;
            pa.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
                .await;
        });
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(!runner.login(1).exists());
        // B's delivery of T1 arrives late: threadd asks again and seeds what the core holds now.
        bind(&mut pb, 5, 5, "codex_auth_json").await;
        let seats = sb.handle.seats();
        let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(5)).await });
        let seat = |secret: &str| {
            let mut d = fixture("seat_delivery");
            d["fence"] = 5.into();
            d["credential_type"] = "codex_auth_json".into();
            d["secret"] = secret.into();
            d["login_revision"] = 1.into();
            json!({"t":"seat","delivery":d})
        };
        pb.kind("need_seat").await;
        pb.send(seat(&t1)).await;
        pb.kind("need_seat").await;
        pb.send(seat(&t2)).await;
        task.await.unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(runner.login(1)).unwrap(), t2);
        stop(sa, pa).await;
        stop(sb, pb).await;
    }

    /// The core keeps answering the older pair (its write-back was lost): after three asks the
    /// delivery is used, so a thread is never stuck.
    #[tokio::test]
    async fn an_older_pair_is_used_after_the_core_answers_it_three_more_times() {
        let runner = Runner::new();
        let dir = runner.login(1).parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        // What a last holder leaves: the newest pair's stamp, no credential.
        let t2 = doc("acct-a", 1_900_003_600, "rt-2");
        let t1 = doc("acct-a", 1_900_000_000, "rt-1");
        let (da, db) = (temp(), temp());
        let (cfg_a, sa, mut pa) = runner.thread(&da).await;
        acquire_doc(&sa, &mut pa, 3, 3, &t2, 1).await.unwrap();
        let _ = cfg_a;
        let seats = sa.handle.seats();
        let r = seats.scrub(Duration::from_secs(5)).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(!runner.login(1).exists());
        let (_, sb, mut pb) = runner.thread(&db).await;
        bind(&mut pb, 5, 5, "codex_auth_json").await;
        let seats = sb.handle.seats();
        let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(5)).await });
        for _ in 0..4 {
            pb.kind("need_seat").await;
            let mut d = fixture("seat_delivery");
            d["fence"] = 5.into();
            d["credential_type"] = "codex_auth_json".into();
            d["secret"] = t1.clone().into();
            d["login_revision"] = 1.into();
            pb.send(json!({"t":"seat","delivery":d})).await;
        }
        task.await.unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(runner.login(1)).unwrap(), t1);
        stop(sa, pa).await;
        stop(sb, pb).await;
    }

    /// PR review M2: a scrub whose shared cleanup failed is retried by the next scrub, which
    /// succeeds only once the file is gone.
    #[tokio::test]
    async fn a_failed_shared_cleanup_is_retried_and_only_success_acknowledges_it() {
        use std::fs::OpenOptions;
        let runner = Runner::new();
        let dir = temp();
        let (_, s, mut p) = runner.thread(&dir).await;
        let login = doc("acct-a", 1_900_000_000, "rt-1");
        acquire_doc(&s, &mut p, 3, 3, &login, 1).await.unwrap();
        let file = runner.login(1);
        // Another process holds the login's lock: the release cannot run.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(file.with_file_name("auth.lock"))
            .unwrap();
        lock.lock().unwrap();
        let r = s.handle.seats().scrub(Duration::from_secs(5)).await;
        assert!(r.error.is_some(), "the cleanup failed");
        assert!(file.exists());
        // A second scrub while it still cannot run fails too.
        let r = s.handle.seats().scrub(Duration::from_secs(5)).await;
        assert!(r.error.is_some(), "still outstanding");
        drop(lock);
        let r = s.handle.seats().scrub(Duration::from_secs(5)).await;
        assert!(r.error.is_none(), "{:?}", r.error);
        assert!(!file.exists(), "the retried cleanup removed the login");
        stop(s, p).await;
    }
}
