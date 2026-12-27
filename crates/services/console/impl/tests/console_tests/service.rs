//! Console service authorization and gateway contracts (AG4 G3), test-first.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;
use std::sync::Arc;
use support::*;
use wrapt_console::ConsoleService;
use wrapt_console_api::{Mode, TicketKind, access::ThreadRole, dto::*};
use wrapt_core::{
    principal::{Principal, PrincipalKind, Role},
    time::Clock,
};

#[tokio::test]
async fn ticket_roles_scopes_claims_and_denials() {
    let w = World::new().await;
    for (key, requested, expected) in [
        ("TH-1", None, Mode::Interactive),
        ("TH-2", None, Mode::ReadOnly), // collaborator: read-only (F2-2)
        ("TH-1", Some(Mode::ReadOnly), Mode::ReadOnly),
        ("TH-3", Some(Mode::Interactive), Mode::ReadOnly),
    ] {
        let reply = w
            .svc
            .ticket(
                &w.cx(),
                key,
                ConsoleTicketRequest {
                    mode: requested,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(reply.mode, expected);
        assert_eq!(reply.url, "ws://localhost:8090/console");
        assert_eq!(reply.expires_in, 60);
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(reply.ticket.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["hdl"], "@maya");
        assert_eq!(claims["thr"], key);
        assert_eq!(claims["aud"], "console-gateway");
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            60
        );
    }
    for (key, kind, code) in [
        ("TH-999", TicketKind::Console, "not_found"),
        ("TH-3", TicketKind::Ssh, "forbidden"),
        ("TH-4", TicketKind::Console, "thread_not_running"),
        ("TH-5", TicketKind::Console, "forbidden"),
    ] {
        let err = w
            .svc
            .ticket(
                &w.cx(),
                key,
                ConsoleTicketRequest {
                    kind,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), code);
        if key == "TH-4" {
            assert!(err.to_string().contains("suspended"));
            assert_eq!(err.status(), 409);
        }
    }
    let other = w.principal(Principal::new(
        wrapt_core::id::UserId::new(),
        Role::Member,
        PrincipalKind::Session,
    ));
    assert_eq!(
        w.svc
            .ticket(&other, "TH-1", Default::default())
            .await
            .unwrap_err()
            .code(),
        "not_found"
    );
    let agent = w.principal(Principal::new(USER, Role::Member, PrincipalKind::Agent));
    assert_eq!(
        w.svc
            .ticket(&agent, "TH-1", Default::default())
            .await
            .unwrap_err()
            .code(),
        "forbidden"
    );
    let pat = w.principal(
        Principal::new(USER, Role::Member, PrincipalKind::Pat)
            .with_scopes(["threads:read".parse().unwrap()].into_iter().collect()),
    );
    assert_eq!(
        w.svc
            .ticket(&pat, "TH-1", Default::default())
            .await
            .unwrap()
            .mode,
        Mode::ReadOnly
    );
    assert_eq!(
        w.svc
            .ticket(
                &pat,
                "TH-1",
                ConsoleTicketRequest {
                    kind: TicketKind::Ssh,
                    ..Default::default()
                }
            )
            .await
            .unwrap_err()
            .code(),
        "forbidden"
    );
    let mut deps = w.deps.clone();
    Arc::make_mut(&mut deps.config).gateway_url = None;
    assert_eq!(
        ConsoleService::new(deps)
            .unwrap()
            .ticket(&w.cx(), "TH-1", Default::default())
            .await
            .unwrap_err()
            .code(),
        "console_unavailable"
    );
}

#[tokio::test]
async fn ssh_certificate_signature_restrictions_validity_and_content_free_audit() {
    let w = World::new().await;
    let private = wrapt_console::generate_ssh_ca().unwrap();
    let ca = ssh_key::PrivateKey::from_openssh(&private.private_key).unwrap();
    let user =
        ssh_key::PrivateKey::from_openssh(&wrapt_console::generate_ssh_ca().unwrap().private_key)
            .unwrap();
    let public_key = user.public_key().to_openssh().unwrap();
    let mut deps = w.deps.clone();
    Arc::make_mut(&mut deps.config).ssh.ca_key =
        Some(wrapt_config::Secret::new(private.private_key));
    let svc = ConsoleService::new(deps).unwrap();
    let reply = svc
        .ssh_cert(
            &w.cx(),
            "TH-1",
            SshCertRequest {
                public_key: public_key.clone(),
            },
        )
        .await
        .unwrap();
    let cert = ssh_key::Certificate::from_openssh(&reply.certificate).unwrap();
    cert.validate_at(
        w.clock.now().as_jiff().as_second().try_into().unwrap(),
        &[ca.fingerprint(ssh_key::HashAlg::Sha256)],
    )
    .unwrap();
    assert_eq!(cert.valid_principals(), &["dev"]);
    assert_eq!(cert.key_id(), "@maya/TH-1");
    assert_eq!(reply.key_id, "@maya/TH-1");
    assert_eq!(reply.principal, "dev");
    assert_eq!(
        cert.valid_before(),
        u64::try_from(w.clock.now().as_jiff().as_second()).unwrap() + 900
    );
    assert_eq!(
        cert.valid_after(),
        u64::try_from(w.clock.now().as_jiff().as_second()).unwrap() - 60
    );
    assert!(cert.critical_options().is_empty());
    assert_eq!(
        cert.extensions()
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect::<Vec<_>>(),
        [("permit-port-forwarding", ""), ("permit-pty", "")]
    );
    let rows = w.audits("console.ssh_cert.issued").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["key_id"], "@maya/TH-1");
    assert_eq!(
        rows[0]["fingerprint"],
        user.fingerprint(ssh_key::HashAlg::Sha256).to_string()
    );
    assert!(
        rows[0]["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:")
    );
    assert!(!rows[0].to_string().contains(&public_key));
    assert!(!rows[0].to_string().contains("ssh-ed25519"));
    assert!(!rows[0].to_string().contains(&reply.certificate));
    let mut rsa_wire = Vec::new();
    for part in [
        b"ssh-rsa".to_vec(),
        vec![1, 0, 1],
        std::iter::once(0)
            .chain(std::iter::repeat_n(0xab, 256))
            .collect(),
    ] {
        rsa_wire.extend(u32::try_from(part.len()).unwrap().to_be_bytes());
        rsa_wire.extend(part);
    }
    let rsa = format!(
        "ssh-rsa {}",
        base64::engine::general_purpose::STANDARD.encode(rsa_wire)
    );
    assert_eq!(
        ssh_key::PublicKey::from_openssh(&rsa).unwrap().algorithm(),
        ssh_key::Algorithm::Rsa { hash: None }
    );
    for key in ["invalid", rsa.as_str()] {
        assert_eq!(
            svc.ssh_cert(
                &w.cx(),
                "TH-1",
                SshCertRequest {
                    public_key: key.into()
                }
            )
            .await
            .unwrap_err()
            .code(),
            "invalid_public_key"
        );
    }
    assert_eq!(
        svc.ssh_cert(
            &w.cx(),
            "TH-3",
            SshCertRequest {
                public_key: public_key.clone()
            }
        )
        .await
        .unwrap_err()
        .code(),
        "forbidden"
    );
    assert_eq!(
        w.svc
            .ssh_cert(&w.cx(), "TH-1", SshCertRequest { public_key })
            .await
            .unwrap_err()
            .code(),
        "ssh_unavailable"
    );
    assert_eq!(
        svc.ssh_ca_public_key(&w.gateway()).unwrap().public_key,
        private.public_key
    );
    assert_eq!(
        w.svc.ssh_ca_public_key(&w.gateway()).unwrap_err().code(),
        "ssh_unavailable"
    );
}

#[tokio::test]
async fn preview_open_is_session_only_visible_and_sanitizes_redirect() {
    let w = World::new().await;
    for (next, tail) in [("/app?a=b", "%2Fapp%3Fa%3Db"), ("//evil.example", "%2F")] {
        let url = w
            .svc
            .preview_open(&w.cx(), "TH-3", 3000, next)
            .await
            .unwrap();
        assert!(url.starts_with("http://3000--th-3.preview.localhost:8090/__wrapt/auth?ticket="));
        assert!(url.ends_with(&format!("&next={tail}")), "{url}");
    }
    assert_eq!(
        w.svc
            .preview_open(&w.cx(), "TH-999", 3000, "/")
            .await
            .unwrap_err()
            .code(),
        "not_found"
    );
    let pat = w.principal(Principal::new(USER, Role::Member, PrincipalKind::Pat));
    assert_eq!(
        w.svc
            .preview_open(&pat, "TH-1", 3000, "/")
            .await
            .unwrap_err()
            .code(),
        "forbidden"
    );
    assert_eq!(
        w.svc
            .preview_open(&w.cx(), "TH-1", 22, "/")
            .await
            .unwrap_err()
            .status(),
        400
    );
}

#[tokio::test]
async fn preview_list_returns_the_current_machine_ports_sorted_with_urls() {
    let w = World::new().await;
    w.tunnel().await;
    let mut report = PortsReport {
        thread_key: "TH-1".into(),
        sandbox_id: "th-1".into(),
        machine_id: "machine-1".into(),
        ports: vec![
            Port {
                port: 3000,
                process: "old-vite".into(),
            },
            Port {
                port: 8080,
                process: "old-server".into(),
            },
        ],
    };
    w.svc
        .report_ports(&w.gateway(), report.clone())
        .await
        .unwrap();
    w.advance(5);
    *w.access.machine.write().unwrap() = "machine-2".into();
    report.machine_id = "machine-2".into();
    w.svc
        .register_tunnel(
            &w.gateway(),
            TunnelRegisterRequest {
                thread_key: report.thread_key.clone(),
                sandbox_id: report.sandbox_id.clone(),
                machine_id: report.machine_id.clone(),
            },
        )
        .await
        .unwrap();
    report.ports = vec![
        Port {
            port: 5173,
            process: String::new(),
        },
        Port {
            port: 3000,
            process: "node".into(),
        },
    ];
    let first_seen = w.clock.now().as_jiff();
    w.svc
        .report_ports(&w.gateway(), report.clone())
        .await
        .unwrap();
    w.advance(10);
    report.ports = vec![Port {
        port: 3000,
        process: "vite".into(),
    }];
    w.svc.report_ports(&w.gateway(), report).await.unwrap();
    let last_seen = w.clock.now().as_jiff();
    // Neither another thread nor another sandbox on the same machine belongs in the list.
    sqlx::query("INSERT INTO console.preview (thread_id, thread_key, sandbox_id, machine_id, port, process, first_seen_at, last_seen_at) VALUES ($1,'TH-2','th-1','machine-2',9000,'other thread',$2,$2),($3,'TH-1','other-sandbox','machine-2',9001,'other sandbox',$2,$2)")
        .bind(uuid::Uuid::from_u128(102)).bind(w.clock.now()).bind(THREAD)
        .execute(w.test.admin()).await.unwrap();
    let list = w.svc.preview_list(&w.cx(), "TH-1").await.unwrap();
    assert_eq!(
        serde_json::to_value(list).unwrap(),
        serde_json::json!({"items": [
            {"port": 3000, "process": "vite", "url": "http://3000--th-1.preview.localhost:8090/", "first_seen_at": first_seen, "last_seen_at": last_seen},
            {"port": 5173, "process": null, "url": "http://5173--th-1.preview.localhost:8090/", "first_seen_at": first_seen, "last_seen_at": first_seen}
        ]})
    );
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM console.preview WHERE thread_id=$1 AND sandbox_id='th-1'",
    )
    .bind(THREAD)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(
        count, 4,
        "historical machine rows are retained but never listed"
    );
}

#[tokio::test]
async fn preview_list_visibility_scope_and_empty_cases() {
    let w = World::new().await;
    assert!(
        w.svc
            .preview_list(&w.cx(), "TH-1")
            .await
            .unwrap()
            .items
            .is_empty()
    );
    w.tunnel().await;
    w.svc
        .report_ports(
            &w.gateway(),
            PortsReport {
                thread_key: "TH-1".into(),
                sandbox_id: "th-1".into(),
                machine_id: "machine-1".into(),
                ports: vec![Port {
                    port: 3000,
                    process: "vite".into(),
                }],
            },
        )
        .await
        .unwrap();
    // Owner, collaborator, viewer, suspended and frozen all retain read visibility.
    for key in ["TH-1", "TH-2", "TH-3", "TH-4", "TH-5"] {
        let list = w.svc.preview_list(&w.cx(), key).await.unwrap();
        assert_eq!(list.items.len(), 1, "{key}");
        assert_eq!(list.items[0].port, 3000);
    }
    let other = w.principal(Principal::new(
        wrapt_core::id::UserId::new(),
        Role::Member,
        PrincipalKind::Session,
    ));
    for (cx, key) in [(&other, "TH-1"), (&w.cx(), "TH-999")] {
        let err = w.svc.preview_list(cx, key).await.unwrap_err();
        assert_eq!(err.status(), 404);
        assert_eq!(err.code(), "not_found");
    }
    let pat = w.principal(
        Principal::new(USER, Role::Member, PrincipalKind::Pat)
            .with_scopes(["threads:read".parse().unwrap()].into_iter().collect()),
    );
    assert_eq!(
        w.svc.preview_list(&pat, "TH-1").await.unwrap().items.len(),
        1
    );
    let no_scope = w.principal(
        Principal::new(USER, Role::Member, PrincipalKind::Pat)
            .with_scopes(["tasks:read".parse().unwrap()].into_iter().collect()),
    );
    let err = w.svc.preview_list(&no_scope, "TH-1").await.unwrap_err();
    assert_eq!(err.status(), 404);
    assert_eq!(err.code(), "not_found");
    for kind in [PrincipalKind::Agent, PrincipalKind::ServiceAccount] {
        let cx = w.principal(Principal::new(USER, Role::Member, kind));
        let err = w.svc.preview_list(&cx, "TH-1").await.unwrap_err();
        assert_eq!(err.status(), 403);
        assert_eq!(err.code(), "forbidden");
    }
    assert!(
        w.svc
            .preview_list(&w.cx(), "TH-6")
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let mut deps = w.deps.clone();
    Arc::make_mut(&mut deps.config).preview_domain = None;
    let unconfigured = ConsoleService::new(deps).unwrap();
    assert!(
        unconfigured
            .preview_list(&w.cx(), "TH-1")
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        unconfigured
            .preview_list(&no_scope, "TH-1")
            .await
            .unwrap_err()
            .status(),
        404
    );
    assert_eq!(
        unconfigured
            .preview_list(&other, "TH-1")
            .await
            .unwrap_err()
            .status(),
        404
    );
    let tickets: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.ticket")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(tickets, 0, "listing previews never issues a ticket");
}

#[tokio::test]
async fn access_batch_reflects_missing_frozen_suspended_and_downgraded_roles() {
    let w = World::new().await;
    let checks = ["TH-1", "TH-3", "TH-4", "TH-5", "TH-999"].map(|key| AccessCheck {
        id: key.into(),
        thread_key: key.into(),
        user_id: USER,
        need: Need::Interactive,
    });
    let result = w
        .svc
        .check_access(
            &w.gateway(),
            AccessCheckRequest {
                checks: checks.into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        result.results.iter().map(|r| r.allowed).collect::<Vec<_>>(),
        [true, true, false, false, false]
    );
    assert_eq!(result.results[1].mode, Some(Mode::ReadOnly));
    assert_eq!(result.results[1].role, Some(ThreadRole::Viewer));
    assert!(result.results[3].frozen);
    *w.access.role.write().unwrap() = ThreadRole::Viewer;
    let result = w
        .svc
        .check_access(
            &w.gateway(),
            AccessCheckRequest {
                checks: vec![AccessCheck {
                    id: "a".into(),
                    thread_key: "TH-1".into(),
                    user_id: USER,
                    need: Need::Interactive,
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(result.results[0].mode, Some(Mode::ReadOnly));
    assert_eq!(result.results[0].handle.as_deref(), Some("@maya"));
    assert!(w.svc.gateway_context(&w.cx(), ACCOUNT).is_err());
}

/// LC1: a thread on this computer's managed runner gets the local gateway's URL, every other
/// thread the instance's gateway; SSH is refused for it before a ticket is minted.
#[tokio::test]
async fn a_local_thread_is_sent_to_the_local_gateway_and_has_no_ssh() {
    let w = World::new().await;
    let mut deps = w.deps.clone();
    Arc::make_mut(&mut deps.config).local_gateway_url = Some("ws://127.0.0.1:7305".into());
    let svc = ConsoleService::new(deps).unwrap();
    let ticket = |key: &'static str, kind: TicketKind, svc: &ConsoleService| {
        let svc = svc.clone();
        let cx = w.cx();
        async move {
            svc.ticket(
                &cx,
                key,
                ConsoleTicketRequest {
                    kind,
                    ..Default::default()
                },
            )
            .await
        }
    };
    assert_eq!(
        ticket("TH-7", TicketKind::Console, &svc).await.unwrap().url,
        "ws://127.0.0.1:7305/console"
    );
    assert_eq!(
        ticket("TH-1", TicketKind::Console, &svc).await.unwrap().url,
        "ws://localhost:8090/console"
    );
    let err = ticket("TH-7", TicketKind::Ssh, &svc).await.unwrap_err();
    assert_eq!((err.status(), err.code()), (409, "ssh_unavailable"));
    assert!(err.to_string().contains("Console tab"));
    // Without a local gateway a local thread has no console; the instance's is never used.
    let err = ticket("TH-7", TicketKind::Console, &w.svc)
        .await
        .unwrap_err();
    assert_eq!((err.status(), err.code()), (503, "console_unavailable"));
}

/// PR review M1: a thread on this computer has no previews (its tunnel serves terminals only):
/// its list is empty and a preview ticket is refused, even with a preview domain configured and
/// ports on record for its machine.
#[tokio::test]
async fn a_local_thread_has_no_previews() {
    let w = World::new().await;
    w.tunnel().await;
    w.svc
        .report_ports(
            &w.gateway(),
            PortsReport {
                thread_key: "TH-1".into(),
                sandbox_id: "th-1".into(),
                machine_id: "machine-1".into(),
                ports: vec![Port {
                    port: 3000,
                    process: "vite".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(
        w.svc
            .preview_list(&w.cx(), "TH-1")
            .await
            .unwrap()
            .items
            .len(),
        1
    );
    assert!(
        w.svc
            .preview_list(&w.cx(), "TH-7")
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let err = w
        .svc
        .preview_open(&w.cx(), "TH-7", 3000, "/")
        .await
        .unwrap_err();
    assert_eq!((err.status(), err.code()), (409, "preview_unavailable"));
    assert!(w.svc.preview_open(&w.cx(), "TH-1", 3000, "/").await.is_ok());
}

/// LC1: an account the configuration does not list is a gateway account while the access seam
/// says so (the managed console's account while the local runner is on), and only then.
#[tokio::test]
async fn the_access_seam_can_name_a_gateway_account() {
    let w = World::new().await;
    let gateway = w.principal(
        Principal::new(
            wrapt_core::principal::SYSTEM_USER_ID,
            Role::Member,
            PrincipalKind::ServiceAccount,
        )
        .with_scopes(["sandbox:admin".parse().unwrap()].into_iter().collect()),
    );
    assert!(!w.svc.is_gateway_account(LOCAL_ACCOUNT));
    assert!(w.svc.gateway_context(&gateway, LOCAL_ACCOUNT).is_err());
    *w.access.gateway.write().unwrap() = Some(LOCAL_ACCOUNT);
    assert!(w.svc.is_gateway_account(LOCAL_ACCOUNT));
    assert!(w.svc.gateway_context(&gateway, LOCAL_ACCOUNT).is_ok());
    assert!(w.svc.is_gateway_account(ACCOUNT), "the listed one still is");
    // The kind and the scope still apply.
    assert!(w.svc.gateway_context(&w.cx(), LOCAL_ACCOUNT).is_err());
}

#[tokio::test]
async fn tunnels_fence_machine_and_refresh_last_seen() {
    let w = World::new().await;
    let mut req = TunnelRegisterRequest {
        sandbox_id: "th-1".into(),
        thread_key: "TH-1".into(),
        machine_id: "old".into(),
    };
    assert_eq!(
        w.svc
            .register_tunnel(&w.gateway(), req.clone())
            .await
            .unwrap_err()
            .code(),
        "stale_machine"
    );
    req.sandbox_id = "unknown".into();
    assert_eq!(
        w.svc
            .register_tunnel(&w.gateway(), req.clone())
            .await
            .unwrap_err()
            .code(),
        "not_found"
    );
    w.tunnel().await;
    w.advance(20);
    req.sandbox_id = "th-1".into();
    req.machine_id = "machine-1".into();
    assert!(
        w.svc
            .register_tunnel(&w.gateway(), req)
            .await
            .unwrap()
            .current
    );
    let seen: wrapt_core::Timestamp = sqlx::query_scalar("SELECT last_seen_at FROM console.tunnel")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(seen, w.clock.now());
}

#[tokio::test]
async fn sessions_audit_the_user_and_transport_without_secrets() {
    let w = World::new().await;
    for (kind, transitions) in [
        (
            SessionKind::Console,
            vec![
                SessionEventType::Opened,
                SessionEventType::Closed,
                SessionEventType::ModeChanged,
            ],
        ),
        (
            SessionKind::Ssh,
            vec![SessionEventType::Opened, SessionEventType::Closed],
        ),
    ] {
        for event in transitions {
            w.svc
                .session_event(
                    &w.gateway(),
                    SessionEvent {
                        kind,
                        event,
                        thread_key: "TH-1".into(),
                        user_id: USER,
                        mode: Some(Mode::ReadOnly),
                        window: Some("shell".into()),
                        started_at: w.clock.now().as_jiff(),
                        ended_at: None,
                        bytes_in: Some(3),
                        bytes_out: Some(5),
                    },
                )
                .await
                .unwrap();
        }
    }
    let rows: Vec<(String, Value)> =
        sqlx::query_as("SELECT action, actor FROM audit.entry WHERE action LIKE 'console.%'")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), 5);
    for (_, actor) in rows {
        assert_eq!(actor["user_id"], USER.to_string());
    }
}

#[tokio::test]
async fn the_preview_event_of_a_two_class_thread_carries_both_classes() {
    let w = World::new().await;
    w.tunnel().await;
    w.access.acl.write().unwrap().data_classes =
        vec!["recordings.private".into(), "revenue".into()];
    w.svc
        .report_ports(
            &w.gateway(),
            PortsReport {
                thread_key: "TH-1".into(),
                sandbox_id: "th-1".into(),
                machine_id: "machine-1".into(),
                ports: vec![Port {
                    port: 3000,
                    process: "vite".into(),
                }],
            },
        )
        .await
        .unwrap();
    let snapshot: Value =
        sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type = 'console.preview.opened'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        snapshot["data_classes"],
        serde_json::json!(["recordings.private", "revenue"]),
        "{snapshot}"
    );
}

#[tokio::test]
async fn previews_upsert_emit_once_per_machine_with_thread_acl_and_touch() {
    let w = World::new().await;
    w.tunnel().await;
    let mut report = PortsReport {
        thread_key: "TH-1".into(),
        sandbox_id: "th-1".into(),
        machine_id: "machine-1".into(),
        ports: vec![Port {
            port: 3000,
            process: "vite".into(),
        }],
    };
    w.svc
        .report_ports(&w.gateway(), report.clone())
        .await
        .unwrap();
    w.svc
        .report_ports(&w.gateway(), report.clone())
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type = 'console.preview.opened'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 1);
    *w.access.machine.write().unwrap() = "machine-2".into();
    report.machine_id = "machine-2".into();
    w.svc
        .register_tunnel(
            &w.gateway(),
            TunnelRegisterRequest {
                thread_key: report.thread_key.clone(),
                sandbox_id: report.sandbox_id.clone(),
                machine_id: report.machine_id.clone(),
            },
        )
        .await
        .unwrap();
    w.svc.report_ports(&w.gateway(), report).await.unwrap();
    let rows: Vec<(Value, Value, String)> = sqlx::query_as(
        "SELECT payload, acl, subject_ref FROM events.outbox WHERE type = 'console.preview.opened'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for (payload, got_acl, subject_ref) in rows {
        assert_eq!(subject_ref, "TH-1");
        assert_eq!(got_acl, serde_json::to_value(acl()).unwrap());
        assert_eq!(payload["thread_key"], "TH-1");
        assert_eq!(payload["port"], 3000);
    }
    w.svc
        .touch_previews(
            &w.gateway(),
            vec![wrapt_console::PreviewTouch {
                thread_key: "TH-1".into(),
                machine_id: "machine-2".into(),
                port: 3000,
            }],
        )
        .await
        .unwrap();
    let touched: wrapt_core::Timestamp = sqlx::query_scalar(
        "SELECT last_access_at FROM console.preview WHERE machine_id = 'machine-2'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(touched, w.clock.now());
}

#[tokio::test]
async fn no_console_access_default_hides_every_thread() {
    let w = World::new().await;
    let mut deps = w.deps.clone();
    deps.access = Arc::new(wrapt_console_api::NoConsoleAccess);
    assert_eq!(
        ConsoleService::new(deps)
            .unwrap()
            .ticket(&w.cx(), "TH-1", Default::default())
            .await
            .unwrap_err()
            .code(),
        "not_found"
    );
}

#[test]
fn console_config_enforces_preview_https_outside_development_and_redacts_ca() {
    let mut config = wrapt_console::ConsoleConfig {
        preview_scheme: "http".into(),
        ..Default::default()
    };
    assert!(config.check(false).is_err());
    assert!(config.check(true).is_ok());
    config.ssh.ca_key = Some(wrapt_config::Secret::new("private-material"));
    assert!(!format!("{config:?}").contains("private-material"));
    assert!(
        !serde_json::to_string(&config)
            .unwrap()
            .contains("private-material")
    );
    assert_eq!(config.recordings_retention_days, 365);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `console` table.
#[tokio::test]
async fn console_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 2] = [
        (
            "console.tunnel",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "console.preview",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
