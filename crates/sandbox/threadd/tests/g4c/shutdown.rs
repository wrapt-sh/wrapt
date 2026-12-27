use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct StopHook {
    session: PathBuf,
    auth: PathBuf,
    calls: AtomicUsize,
}
impl wrapt_threadd::seat::StopHook for StopHook {
    fn stop(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::fs::write(&self.session, b"final session from stopped driver").unwrap();
            std::fs::write(&self.auth, r#"{"token":"fictional-final"}"#).unwrap();
        })
    }
}

async fn prepare(s: &Service, p: &mut Peer, cfg: &Settings) -> Arc<StopHook> {
    let mut binding = fixture("thread_binding");
    binding["agent"] = "codex".into();
    binding["seat"]["credential_type"] = "codex_auth_json".into();
    p.send(json!({"t":"binding","binding":binding})).await;
    barrier(p).await;
    let seats = s.handle.seats();
    let task = tokio::spawn(async move { seats.acquire(Duration::from_secs(3)).await });
    p.kind("need_seat").await;
    let mut delivery = fixture("seat_delivery");
    delivery["secret"] = r#"{"token":"fictional-original"}"#.into();
    p.send(json!({"t":"seat","delivery":delivery})).await;
    task.await.unwrap().unwrap();
    let hook = Arc::new(StopHook {
        session: write_session(cfg, "codex", CODEX_PATH, b"before stop"),
        auth: cfg.codex_auth_path.clone(),
        calls: AtomicUsize::new(0),
    });
    s.handle.seats().set_stop_hook(hook.clone());
    hook
}

#[rstest::rstest]
#[case(true)]
#[case(false)]
#[tokio::test]
async fn shutdown_stops_then_archives_then_scrubs_even_when_archive_ack_never_arrives(
    #[case] acknowledge: bool,
) {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(
        &cfg,
        Config {
            write_back_interval: Duration::from_millis(40),
            ..Config::default()
        },
    )
    .await;
    let hook = prepare(&s, &mut p, &cfg).await;
    p.send(json!({"t":"shutdown","deadline_ms":2000})).await;
    let parts = collect_archive(&mut p).await;
    verify_archive(
        &parts,
        "codex",
        CODEX_PATH,
        b"final session from stopped driver",
    );
    assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
    assert!(cfg.codex_auth_path.exists());
    no_message(&mut p, "write_back").await;
    if acknowledge {
        ack(&mut p, &parts[0], "stored").await;
    }
    // If the archive is never acknowledged, the reserved scrub budget still sends write_back.
    let wb = tokio::time::timeout(Duration::from_secs(6), p.kind("write_back"))
        .await
        .unwrap();
    assert_eq!(wb["content"], r#"{"token":"fictional-final"}"#);
    assert!(cfg.codex_auth_path.exists());
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
        .await;
    let stopped = tokio::time::timeout(Duration::from_secs(6), p.kind("stopped"))
        .await
        .unwrap();
    assert_eq!(stopped["write_back_confirmed"], true);
    assert!(!cfg.codex_auth_path.exists());
    assert_eq!(hook.calls.load(Ordering::SeqCst), 1);
    if !acknowledge {
        ack(&mut p, &parts[0], "stored").await;
    }
    s.handle.seats().set_stop_hook(Arc::new(Noop));
    s.shutdown().await;
}

struct Noop;
impl wrapt_threadd::seat::StopHook for Noop {
    fn stop(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

#[tokio::test]
async fn service_shutdown_uses_the_same_archive_then_scrub_barrier() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    prepare(&s, &mut p, &cfg).await;
    let task = tokio::spawn(s.shutdown());
    let parts = collect_archive(&mut p).await;
    assert!(cfg.codex_auth_path.exists());
    ack(&mut p, &parts[0], "stored").await;
    let wb = p.kind("write_back").await;
    p.send(json!({"t":"write_back_ack","id":wb["id"],"result":"stored"}))
        .await;
    tokio::time::timeout(Duration::from_secs(6), task)
        .await
        .unwrap()
        .unwrap();
    assert!(!cfg.codex_auth_path.exists());
}

#[tokio::test]
async fn shutdown_without_either_ack_still_removes_credentials_and_reports_stopped() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg, Config::default()).await;
    prepare(&s, &mut p, &cfg).await;
    p.send(json!({"t":"shutdown","deadline_ms":600})).await;
    let parts = collect_archive(&mut p).await;
    let wb = tokio::time::timeout(Duration::from_secs(6), p.kind("write_back"))
        .await
        .unwrap();
    assert_eq!(wb["content"], r#"{"token":"fictional-final"}"#);
    let stopped = tokio::time::timeout(Duration::from_secs(6), p.kind("stopped"))
        .await
        .unwrap();
    assert_eq!(stopped["write_back_confirmed"], false);
    assert!(!cfg.codex_auth_path.exists());
    ack(&mut p, &parts[0], "stored").await;
    s.handle.seats().set_stop_hook(Arc::new(Noop));
    s.shutdown().await;
}
