//! G6b: real WebSockets, the G6a fake core and certificate-bound fake threadd.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::common;
use common::{browser::*, *};
use futures_util::{FutureExt, SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{Error, Message};
use wrapt_gateway::tunnel::Timings;
use wrapt_tunnel_api::{
    proto::{self, chunk, control_msg, open_stream},
    timing::*,
};

#[tokio::test]
async fn console_refuses_bad_handshakes_and_tickets_before_opening_streams() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let addr = f.running.public_addr;
    for (protocol, origin, status) in [
        (false, Some("http://app.wrapt.example"), 400),
        (true, Some("http://wrong.wrapt.example"), 403),
        (true, None, 403),
    ] {
        let result = connect(
            addr,
            "console",
            &signer.ticket("console", "interactive", "@maya"),
            protocol,
            origin,
        )
        .await;
        assert!(
            matches!(result, Err(Error::Http(ref r)) if r.status().as_u16()==status),
            "{result:?}"
        );
    }
    for (field, value) in [
        ("aud", json!("other")),
        ("knd", json!("ssh")),
        ("exp", json!(wrapt_gateway::now().as_second() - 10)),
    ] {
        let mut c = claims();
        c[field] = value;
        let result = connect(
            addr,
            "console",
            &sign(&signer.0, "current", &c),
            true,
            Some("http://app.wrapt.example"),
        )
        .await;
        assert!(matches!(result,Err(Error::Http(ref r)) if matches!(r.status().as_u16(),401|403)));
    }
    let (other, _) = key("other");
    let result = connect(
        addr,
        "console",
        &sign(&other, "current", &claims()),
        true,
        Some("http://app.wrapt.example"),
    )
    .await;
    assert!(matches!(result,Err(Error::Http(ref r)) if r.status().as_u16()==401));
    // A consumed ticket must fail even when its original connection has already closed.
    let replay_claims = claims();
    let replay = sign(&signer.0, "current", &replay_claims);
    f.core.state.used.lock().unwrap().insert(format!(
        "/api/internal/tickets/{}:consume",
        replay_claims["jti"].as_str().unwrap()
    ));
    let result = connect(
        addr,
        "console",
        &replay,
        true,
        Some("http://app.wrapt.example"),
    )
    .await;
    assert!(matches!(result,Err(Error::Http(ref r)) if matches!(r.status().as_u16(),401|403)));
    assert_eq!(f.core.requests("/access").len(), 0);
    assert!(peer.incoming.message().now_or_never().is_none());
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn console_forwards_input_output_controls_and_audits_dropped_read_only_bytes() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut writer = console(&f, &signer, "interactive", "@maya").await;
    let w = open(&mut peer).await;
    let Some(open_stream::Params::Pty(params)) = w.params else {
        panic!("not PTY")
    };
    assert_eq!(
        (
            params.window.as_str(),
            params.cols,
            params.rows,
            params.read_only,
            params.viewer.as_str()
        ),
        ("agent", 80, 24, false, "@maya")
    );
    let (tx, mut rx) = peer.data(w.stream_id, proto::StreamKind::Pty).await;
    assert_eq!(
        frame(&mut writer, "mode").await,
        json!({"t":"mode","readOnly":false})
    );
    writer
        .send(Message::Binary(b"echo hello\r".to_vec().into()))
        .await
        .unwrap();
    let input = tokio::time::timeout(Duration::from_secs(20), rx.message())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(input.msg, Some(chunk::Msg::Data(b"echo hello\r".to_vec())));
    json(&mut writer, |v| {
        v["t"] == "status" && v["sizedBy"] == "@maya"
    })
    .await;
    output(&tx, b"hello\r\n").await;
    assert_eq!(bytes(&mut writer).await, b"hello\r\n"[..]);
    send_json(&mut writer, json!({"t":"window","name":"shell"})).await;
    assert!(
        matches!(peer.next().await,control_msg::Msg::SelectWindow(s) if s.stream_id==w.stream_id && s.name=="shell")
    );
    send_json(&mut writer, json!({"t":"resize","cols":132,"rows":40})).await;
    assert!(
        matches!(peer.next().await,control_msg::Msg::Resize(r) if r.stream_id==w.stream_id && r.cols==132 && r.rows==40)
    );
    let mut reader = console(&f, &signer, "read-only", "@mo").await;
    let r = open(&mut peer).await;
    assert!(matches!(r.params,Some(open_stream::Params::Pty(p)) if p.read_only));
    let (_rtx, mut rrx) = peer.data(r.stream_id, proto::StreamKind::Pty).await;
    reader
        .send(Message::Binary(b"DROP".to_vec().into()))
        .await
        .unwrap();
    for value in [
        json!({"t":"unknown"}),
        json!({"t":"resize","cols":0,"rows":30}),
        json!({"t":"ping","extra":true}),
    ] {
        send_json(&mut reader, value).await;
    }
    reader.send(Message::Text("not-json".into())).await.unwrap();
    send_json(&mut reader, json!({"t":"resize","cols":50,"rows":10})).await;
    assert!(matches!(peer.next().await,control_msg::Msg::Resize(r) if r.cols==50));
    let status = json(&mut reader, |v| {
        v["t"] == "status" && v["viewers"].as_array().is_some_and(|a| a.len() == 2)
    })
    .await;
    assert_eq!(status["sizedBy"], "@maya");
    send_json(&mut reader, json!({"t":"ping"})).await;
    frame(&mut reader, "pong").await;
    // Force a fresh snapshot after the read-only resize, rather than inspecting an older
    // join snapshot that may already be in the client's receive buffer.
    peer.send(control_msg::Msg::Status(proto::Status {
        windows: vec!["shell".into()],
        driver: "console".into(),
        ..Default::default()
    }))
    .await;
    let current = json(&mut reader, |v| {
        v["t"] == "status" && v["driver"] == "console"
    })
    .await;
    assert_eq!(current["sizedBy"], "@maya");
    assert!(
        rrx.message().now_or_never().is_none(),
        "read-only and malformed frames must never reach threadd"
    );
    assert_eq!(
        f.running
            .state
            .protocol
            .dropped_input_bytes
            .load(std::sync::atomic::Ordering::Relaxed),
        4
    );
    assert_eq!(
        f.running
            .state
            .protocol
            .dropped_client_frames
            .load(std::sync::atomic::Ordering::Relaxed),
        4
    );
    writer.close(None).await.unwrap();
    reader.close(None).await.unwrap();
    poll(|| {
        f.core
            .requests("/sessions")
            .iter()
            .filter(|r| r.json["event"] == "closed")
            .count()
            == 2
    })
    .await;
    let audits = f.core.requests("/sessions");
    assert_eq!(
        audits
            .iter()
            .filter(|r| r.json["event"] == "opened")
            .count(),
        2
    );
    let counts: Vec<_> = audits
        .iter()
        .filter(|r| r.json["event"] == "closed")
        .map(|r| {
            (
                r.json["bytes_in"].as_u64().unwrap(),
                r.json["bytes_out"].as_u64().unwrap(),
            )
        })
        .collect();
    assert!(counts.contains(&(11, 7)));
    assert!(counts.contains(&(4, 0)));
    assert!(
        audits
            .iter()
            .filter(|r| r.json["event"] == "closed")
            .all(|r| r.json["ended_at"].is_string())
    );
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn status_reports_join_leave_windows_driver_and_latest_interactive_sizer() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut a = console(&f, &signer, "interactive", "@maya").await;
    let _ = open(&mut peer).await;
    let initial = frame(&mut a, "status").await;
    assert_eq!(initial["driver"], "none");
    assert_eq!(initial["viewers"][0]["user"], "@maya");
    let mut b = console(&f, &signer, "read-only", "@mo").await;
    let _ = open(&mut peer).await;
    json(&mut a, |v| {
        v["t"] == "status" && v["viewers"].as_array().is_some_and(|a| a.len() == 2)
    })
    .await;
    peer.send(control_msg::Msg::Status(proto::Status {
        windows: vec!["agent".into(), "shell".into()],
        driver: "console".into(),
        ..Default::default()
    }))
    .await;
    for ws in [&mut a, &mut b] {
        let s = json(ws, |v| v["t"] == "status" && v["driver"] == "console").await;
        assert_eq!(s["windows"], json!(["agent", "shell"]));
    }
    send_json(&mut b, json!({"t":"resize","cols":50,"rows":20})).await;
    let _ = peer.next().await;
    send_json(&mut a, json!({"t":"resize","cols":100,"rows":30})).await;
    let _ = peer.next().await;
    for ws in [&mut a, &mut b] {
        json(ws, |v| v["t"] == "status" && v["sizedBy"] == "@maya").await;
    }
    a.close(None).await.unwrap();
    let last = json(&mut b, |v| {
        v["t"] == "status" && v["viewers"].as_array().is_some_and(|a| a.len() == 1)
    })
    .await;
    assert_eq!(last["viewers"][0]["user"], "@mo");
    b.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn console_downgrade_reattaches_read_only_with_current_window_and_size() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    let first = open(&mut peer).await;
    let (_tx, mut rx) = peer.data(first.stream_id, proto::StreamKind::Pty).await;
    send_json(&mut ws, json!({"t":"window","name":"shell"})).await;
    let _ = peer.next().await;
    send_json(&mut ws, json!({"t":"resize","cols":120,"rows":35})).await;
    let _ = peer.next().await;
    frame(&mut ws, "mode").await;
    {
        let mut answer = f.core.state.access.lock().unwrap();
        answer["mode"] = json!("read-only");
        answer["role"] = json!("viewer");
    }
    step(ACCESS_RECHECK_INTERVAL).await;
    assert_eq!(frame(&mut ws, "mode").await["readOnly"], true);
    let second = open(&mut peer).await;
    assert_ne!(first.stream_id, second.stream_id);
    assert!(
        matches!(second.params,Some(open_stream::Params::Pty(p)) if p.read_only && p.window=="shell" && p.cols==120 && p.rows==35)
    );
    let (_tx2, mut rx2) = peer.data(second.stream_id, proto::StreamKind::Pty).await;
    ws.send(Message::Binary(b"drop".to_vec().into()))
        .await
        .unwrap();
    send_json(&mut ws, json!({"t":"ping"})).await;
    frame(&mut ws, "pong").await;
    assert!(rx2.message().now_or_never().is_none());
    // Old interactive stream is closed, including its pending input path.
    let old = tokio::time::timeout(Duration::from_secs(20), rx.message())
        .await
        .unwrap();
    assert!(!matches!(
        old,
        Ok(Some(proto::Chunk {
            msg: Some(chunk::Msg::Data(_))
        }))
    ));
    poll(|| {
        f.core
            .requests("/sessions")
            .iter()
            .any(|r| r.json["event"] == "mode_changed" && r.json["mode"] == "read-only")
    })
    .await;
    ws.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn console_access_removed_suspended_frozen_and_missing_tunnel_have_precise_errors() {
    for (change, expected) in [
        (json!({"allowed":false,"sandbox":null}), "forbidden"),
        (
            json!({"allowed":false,"sandbox":{"sandbox_id":"th-1","machine_id":"machine-1","state":"suspended"}}),
            "thread_suspended",
        ),
        (json!({"frozen":true}), "forbidden"),
    ] {
        let f = Fixture::with_timings(Timings {
            heartbeat_interval: Duration::from_secs(100),
            ..Timings::default()
        })
        .await;
        let signer = Signer::new(&f.core);
        let mut peer = f.connect().await;
        let mut ws = console(&f, &signer, "interactive", "@maya").await;
        let _ = open(&mut peer).await;
        let mut ssh = connect(
            f.running.public_addr,
            "ssh",
            &signer.ticket("ssh", "interactive", "@maya"),
            false,
            None,
        )
        .await
        .unwrap();
        let _ = open(&mut peer).await;
        for (k, v) in change.as_object().unwrap() {
            f.core.state.access.lock().unwrap()[k] = v.clone();
        }
        step(ACCESS_RECHECK_INTERVAL).await;
        assert_eq!(frame(&mut ws, "error").await["code"], expected);
        closed(&mut ws).await;
        closed(&mut ssh).await;
        drop(peer);
        f.running.shutdown().await;
    }
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    assert_eq!(frame(&mut ws, "error").await["code"], "unavailable");
    closed(&mut ws).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn ssh_copies_binary_requires_ssh_ticket_and_interactive_role_and_revokes() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let bad = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("console", "interactive", "@maya"),
        false,
        None,
    )
    .await;
    assert!(matches!(bad,Err(Error::Http(ref r)) if r.status().as_u16()==401));
    let bad = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("ssh", "interactive", "@maya"),
        false,
        Some("http://wrong.wrapt.example"),
    )
    .await;
    assert!(matches!(bad,Err(Error::Http(ref r)) if r.status().as_u16()==403));
    let mut ws = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("ssh", "interactive", "@maya"),
        false,
        None,
    )
    .await
    .unwrap();
    let stream = open(&mut peer).await;
    assert_eq!(stream.kind, i32::from(proto::StreamKind::Ssh));
    let (tx, mut rx) = peer.data(stream.stream_id, proto::StreamKind::Ssh).await;
    ws.send(Message::Binary(b"SSH-2.0-fictional\r\n".to_vec().into()))
        .await
        .unwrap();
    assert!(
        matches!(rx.message().await.unwrap().unwrap().msg,Some(chunk::Msg::Data(v)) if v==b"SSH-2.0-fictional\r\n")
    );
    ws.send(Message::Text("must be dropped".into()))
        .await
        .unwrap();
    output(&tx, b"SSH-2.0-peer\r\n").await;
    assert_eq!(bytes(&mut ws).await, b"SSH-2.0-peer\r\n"[..]);
    {
        let mut answer = f.core.state.access.lock().unwrap();
        answer["mode"] = json!("read-only");
        answer["role"] = json!("viewer");
    }
    step(ACCESS_RECHECK_INTERVAL).await;
    closed(&mut ws).await;
    let mut denied = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("ssh", "interactive", "@maya"),
        false,
        None,
    )
    .await
    .unwrap();
    closed(&mut denied).await;
    poll(|| {
        f.core.requests("/sessions").iter().any(|r| {
            r.json["kind"] == "ssh"
                && r.json["event"] == "closed"
                && r.json["bytes_in"] == 19
                && r.json["bytes_out"] == 14
        })
    })
    .await;
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn failed_or_hanging_batched_checks_expire_each_transport_at_45_seconds() {
    for hangs in [false, true] {
        let f = Fixture::with_timings(Timings {
            heartbeat_interval: Duration::from_secs(100),
            ..Timings::default()
        })
        .await;
        let signer = Signer::new(&f.core);
        let mut peer = f.connect().await;
        let mut console_ws = console(&f, &signer, "interactive", "@maya").await;
        let _ = open(&mut peer).await;
        let mut ssh = connect(
            f.running.public_addr,
            "ssh",
            &signer.ticket("ssh", "interactive", "@maya"),
            false,
            None,
        )
        .await
        .unwrap();
        let _ = open(&mut peer).await;
        if hangs {
            f.core.state.hangs.lock().unwrap().insert(ACCESS.into());
        } else {
            f.core.status(ACCESS, 503);
        }
        step(Duration::from_secs(20)).await;
        poll(|| {
            f.core
                .requests("/access")
                .iter()
                .any(|r| r.json["checks"].as_array().is_some_and(|a| a.len() == 2))
        })
        .await;
        step(Duration::from_secs(10)).await;
        step(Duration::from_secs(14)).await;
        send_json(&mut console_ws, json!({"t":"ping"})).await;
        frame(&mut console_ws, "pong").await;
        step(Duration::from_secs(1)).await;
        assert_eq!(frame(&mut console_ws, "error").await["code"], "unavailable");
        closed(&mut console_ws).await;
        closed(&mut ssh).await;
        drop(peer);
        f.running.shutdown().await;
    }
}

#[tokio::test]
async fn output_batches_at_16_ms_or_32_kib_and_exit_follows_output() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    let stream = open(&mut peer).await;
    let (tx, _rx) = peer.data(stream.stream_id, proto::StreamKind::Pty).await;
    frame(&mut ws, "status").await;
    tokio::time::pause();
    output(&tx, b"a").await;
    output(&tx, b"b").await;
    paused_poll(|| {
        (f.running
            .state
            .protocol
            .received_output_bytes
            .load(std::sync::atomic::Ordering::Relaxed)
            == 2)
            .then_some(())
    })
    .await;
    assert!(ws.next().now_or_never().is_none());
    tokio::time::advance(Duration::from_millis(15)).await;
    assert!(ws.next().now_or_never().is_none());
    // Tokio rounds timer deadlines up to its millisecond tick. Cross that tick without
    // resuming real time: no batch at 15 ms, then the configured 16 ms timer flushes.
    tokio::time::advance(Duration::from_millis(2)).await;
    let next = paused_poll(|| ws.next().now_or_never())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(next,Message::Binary(b) if b==b"ab"[..]));
    tokio::time::resume();
    tokio::time::pause();
    output(&tx, &vec![b'x'; OUTPUT_BATCH_BYTES]).await;
    let next = paused_poll(|| ws.next().now_or_never())
        .await
        .unwrap()
        .unwrap();
    tokio::time::resume();
    assert!(
        matches!(next,Message::Binary(ref b) if b.len()==OUTPUT_BATCH_BYTES),
        "32 KiB must flush without advancing time"
    );
    output(&tx, b"last").await;
    tx.send(proto::Chunk {
        msg: Some(chunk::Msg::End(proto::End { code: 7 })),
    })
    .await
    .unwrap();
    assert_eq!(bytes(&mut ws).await, b"last"[..]);
    assert_eq!(frame(&mut ws, "exit").await["code"], 7);
    closed(&mut ws).await;
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn stalled_viewer_overflow_reattaches_without_stalling_another_viewer() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut slow = console(&f, &signer, "interactive", "@maya").await;
    let first = open(&mut peer).await;
    let (tx, _rx) = peer.data(first.stream_id, proto::StreamKind::Pty).await;
    let mut fast = console(&f, &signer, "read-only", "@mo").await;
    let second = open(&mut peer).await;
    let (fast_tx, _rx2) = peer.data(second.stream_id, proto::StreamKind::Pty).await;
    let flood = tokio::spawn(async move {
        for _ in 0..4096 {
            if tx
                .send(proto::Chunk {
                    msg: Some(chunk::Msg::Data(vec![b'x'; 16 * 1024])),
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });
    output(&fast_tx, b"independent").await;
    assert_eq!(bytes(&mut fast).await, b"independent"[..]);
    let replacement = open(&mut peer).await;
    assert_ne!(replacement.stream_id, first.stream_id);
    output(&fast_tx, b"still-independent").await;
    assert_eq!(bytes(&mut fast).await, b"still-independent"[..]);
    assert_eq!(
        frame(&mut slow, "catching_up").await,
        json!({"t":"catching_up"})
    );
    let (new_tx, _rx3) = peer
        .data(replacement.stream_id, proto::StreamKind::Pty)
        .await;
    output(&new_tx, b"redrawn").await;
    assert_eq!(bytes(&mut slow).await, b"redrawn"[..]);
    flood.abort();
    let _ = flood.await;
    slow.close(None).await.unwrap();
    fast.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn shutdown_sends_gateway_restart_to_every_console_and_closes_ssh() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut a = console(&f, &signer, "interactive", "@maya").await;
    let _ = open(&mut peer).await;
    let mut b = console(&f, &signer, "read-only", "@mo").await;
    let _ = open(&mut peer).await;
    let mut ssh = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("ssh", "interactive", "@maya"),
        false,
        None,
    )
    .await
    .unwrap();
    let _ = open(&mut peer).await;
    let shutdown = tokio::spawn(f.running.shutdown());
    for ws in [&mut a, &mut b] {
        assert_eq!(frame(ws, "error").await["code"], "gateway_restart");
        closed(ws).await;
    }
    closed(&mut ssh).await;
    drop(peer);
    shutdown.await.unwrap();
}

#[tokio::test]
async fn console_uses_the_current_machine_ticket_window_and_stricter_mode() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut c = claims();
    c["sbx"] = json!("old-sandbox");
    c["mode"] = json!("read-only");
    c["win"] = json!("shell");
    let mut ws = connect(
        f.running.public_addr,
        "console",
        &sign(&signer.0, "current", &c),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap();
    let open = open(&mut peer).await;
    assert!(
        matches!(open.params,Some(open_stream::Params::Pty(p)) if p.read_only && p.window=="shell")
    );
    assert_eq!(frame(&mut ws, "mode").await["readOnly"], true);
    step(ACCESS_RECHECK_INTERVAL).await;
    send_json(&mut ws, json!({"t":"ping"})).await;
    frame(&mut ws, "pong").await;
    assert!(
        f.core
            .requests("/access")
            .iter()
            .all(|r| r.json["checks"][0]["need"] == "read-only")
    );
    ws.close(None).await.unwrap();
    // A current machine without a registered tunnel cannot use the old machine's tunnel.
    f.core.state.access.lock().unwrap()["sandbox"]["machine_id"] = json!("machine-resumed");
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    assert_eq!(frame(&mut ws, "error").await["code"], "unavailable");
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn websocket_keepalive_is_sent_at_30_seconds_and_audit_failures_do_not_block_sessions() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    f.core
        .state
        .hangs
        .lock()
        .unwrap()
        .insert("/api/internal/console/sessions".into());
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    let _ = open(&mut peer).await;
    frame(&mut ws, "status").await;
    poll(|| !f.core.requests("/sessions").is_empty()).await;
    step(Duration::from_secs(30)).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if matches!(ws.next().await.unwrap().unwrap(), Message::Ping(_)) {
                break;
            }
        }
    })
    .await
    .unwrap();
    ws.flush().await.unwrap();
    send_json(&mut ws, json!({"t":"ping"})).await;
    frame(&mut ws, "pong").await;
    f.core.state.hangs.lock().unwrap().clear();
    ws.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn ssh_output_backpressure_is_lossless_for_a_stalled_client() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut ws = connect(
        f.running.public_addr,
        "ssh",
        &signer.ticket("ssh", "interactive", "@maya"),
        false,
        None,
    )
    .await
    .unwrap();
    let stream = open(&mut peer).await;
    let (tx, _rx) = peer.data(stream.stream_id, proto::StreamKind::Ssh).await;
    let flood = tokio::spawn(async move {
        for _ in 0..4096 {
            if tx
                .send(proto::Chunk {
                    msg: Some(chunk::Msg::Data(vec![b'x'; 16 * 1024])),
                })
                .await
                .is_err()
            {
                return None;
            }
        }
        Some(tx)
    });
    // Hold off reading while the producer and gateway are polled; the eventual assertion
    // verifies every byte, regardless of where the OS applies socket backpressure.
    for _ in 0..512 {
        tokio::task::yield_now().await;
    }
    let mut count = 0;
    tokio::time::timeout(Duration::from_secs(20), async {
        while count < 64 * 1024 * 1024 {
            let data = bytes(&mut ws).await;
            assert!(data.iter().all(|b| *b == b'x'));
            count += data.len();
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let _held_open = flood.await.unwrap().unwrap();
    assert_eq!(count, 64 * 1024 * 1024);
    ws.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

#[tokio::test]
async fn console_ping_bursts_receive_a_pong_for_every_valid_frame() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    let _ = open(&mut peer).await;
    for _ in 0..128 {
        ws.feed(Message::Text("{\"t\":\"ping\"}".into()))
            .await
            .unwrap();
    }
    ws.flush().await.unwrap();
    for _ in 0..128 {
        frame(&mut ws, "pong").await;
    }
    ws.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

/// Console tabs (OS5c-3 D3): only an interactive owner opens or closes a tab. A read-only
/// viewer's `window_open` and `window_close` never reach threadd, as its terminal input does not.
#[tokio::test]
async fn window_open_and_close_reach_threadd_only_from_an_interactive_viewer() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut writer = console(&f, &signer, "interactive", "@maya").await;
    let w = open(&mut peer).await;
    frame(&mut writer, "mode").await;
    send_json(&mut writer, json!({"t":"window_open"})).await;
    assert!(
        matches!(peer.next().await, control_msg::Msg::OpenWindow(o) if o.stream_id == w.stream_id)
    );
    send_json(&mut writer, json!({"t":"window_close","name":"a:b"})).await;
    send_json(&mut writer, json!({"t":"window_close","name":"shell-2"})).await;
    assert!(
        matches!(peer.next().await, control_msg::Msg::CloseWindow(c) if c.stream_id == w.stream_id && c.name == "shell-2"),
        "an invalid name is dropped, the next close is forwarded"
    );
    let mut reader = console(&f, &signer, "read-only", "@mo").await;
    let r = open(&mut peer).await;
    frame(&mut reader, "mode").await;
    send_json(&mut reader, json!({"t":"window_open"})).await;
    send_json(&mut reader, json!({"t":"window_close","name":"shell"})).await;
    // A read-only viewer still selects and sizes its own view: the next control is this resize.
    send_json(&mut reader, json!({"t":"resize","cols":50,"rows":10})).await;
    assert!(
        matches!(peer.next().await, control_msg::Msg::Resize(x) if x.stream_id == r.stream_id && x.cols == 50),
        "read-only tab requests must never reach threadd"
    );
    assert_eq!(
        f.running
            .state
            .protocol
            .dropped_client_frames
            .load(std::sync::atomic::Ordering::Relaxed),
        3
    );
    writer.close(None).await.unwrap();
    reader.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

/// threadd tells one viewer which window it shows (`Selected`): only that browser gets
/// `{"t":"selected"}`, and a reattachment after a live downgrade reopens that window. A connection
/// downgraded while open no longer opens or closes tabs.
#[tokio::test]
async fn selected_reaches_only_its_viewer_and_a_downgraded_viewer_cannot_open_tabs() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut a = console(&f, &signer, "interactive", "@maya").await;
    let first = open(&mut peer).await;
    let (_tx, _rx) = peer.data(first.stream_id, proto::StreamKind::Pty).await;
    frame(&mut a, "mode").await;
    let mut b = console(&f, &signer, "read-only", "@mo").await;
    let other = open(&mut peer).await;
    frame(&mut b, "mode").await;
    peer.send(control_msg::Msg::Selected(proto::Selected {
        stream_id: first.stream_id,
        window: "shell-2".into(),
    }))
    .await;
    peer.send(control_msg::Msg::Selected(proto::Selected {
        stream_id: 1 << 40,
        window: "nobody".into(),
    }))
    .await;
    peer.send(control_msg::Msg::Selected(proto::Selected {
        stream_id: other.stream_id,
        window: "agent".into(),
    }))
    .await;
    assert_eq!(
        frame(&mut a, "selected").await,
        json!({"t":"selected","window":"shell-2"})
    );
    assert_eq!(
        frame(&mut b, "selected").await,
        json!({"t":"selected","window":"agent"}),
        "the other viewer's selection and an unknown stream's never reach this browser"
    );
    {
        let mut answer = f.core.state.access.lock().unwrap();
        answer["mode"] = json!("read-only");
        answer["role"] = json!("viewer");
    }
    step(ACCESS_RECHECK_INTERVAL).await;
    assert_eq!(frame(&mut a, "mode").await["readOnly"], true);
    let second = loop {
        let next = open(&mut peer).await;
        if next.stream_id != other.stream_id {
            break next;
        }
    };
    assert!(
        matches!(second.params, Some(open_stream::Params::Pty(p)) if p.read_only && p.window == "shell-2"),
        "the reattachment opens the window threadd selected"
    );
    send_json(&mut a, json!({"t":"window_open"})).await;
    send_json(&mut a, json!({"t":"window_close","name":"shell-2"})).await;
    send_json(&mut a, json!({"t":"resize","cols":60,"rows":20})).await;
    loop {
        match peer.next().await {
            control_msg::Msg::Resize(x) if x.stream_id == second.stream_id => break,
            control_msg::Msg::OpenWindow(_) | control_msg::Msg::CloseWindow(_) => {
                panic!("a downgraded connection opened or closed a tab")
            }
            _ => {}
        }
    }
    a.close(None).await.unwrap();
    b.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}

/// The status frame carries threadd's `tabs` and `setup`, and leaves them out when empty, as an
/// older threadd sends them (OS5c-3 D3).
#[tokio::test]
async fn status_passes_tabs_and_setup_through_and_omits_them_when_empty() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let mut peer = f.connect().await;
    let mut ws = console(&f, &signer, "interactive", "@maya").await;
    let _ = open(&mut peer).await;
    let initial = frame(&mut ws, "status").await;
    assert!(initial.get("tabs").is_none() && initial.get("setup").is_none());
    for (tabs, setup, driver, expected_setup) in [
        (true, "failed", "chat", Some("failed")),
        (true, "running", "console", Some("running")),
        (true, "", "none", None),
        (true, "unknown", "chat", None),
        (false, "", "console", None),
    ] {
        peer.send(control_msg::Msg::Status(proto::Status {
            windows: vec!["agent".into(), "setup".into()],
            driver: driver.into(),
            tabs,
            setup: setup.into(),
        }))
        .await;
        let status = json(&mut ws, |v| {
            v["t"] == "status"
                && v["driver"] == driver
                && v.get("tabs").is_some() == tabs
                && v.get("setup").and_then(Value::as_str) == expected_setup
        })
        .await;
        assert_eq!(status["windows"], json!(["agent", "setup"]));
        if tabs {
            assert_eq!(status["tabs"], true);
        }
    }
    ws.close(None).await.unwrap();
    drop(peer);
    f.running.shutdown().await;
}
