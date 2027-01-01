//! The console gateway the server runs itself (`[console] managed`): who it is, when a ticket is
//! given and what a person reads when there is none.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use support::*;
use wrapt_console::{ConsoleError, ConsoleService, LiveGateway, ManagedGateway, TerminalLimits};
use wrapt_console_api::{TicketKind, dto::*};
use wrapt_core::Timestamp;
use wrapt_core::time::Clock;

const URL: &str = "wss://wrapt.example/api/v1/terminal";

/// A service as an installation has it: no gateway and no preview domain of its own, and the
/// gateway the server runs.
fn installation(w: &World) -> (ConsoleService, Arc<ManagedGateway>) {
    let mut deps = w.deps.clone();
    let config = Arc::make_mut(&mut deps.config);
    config.gateway_url = None;
    config.preview_domain = None;
    config.gateway_accounts = vec![];
    let gateway = Arc::new(ManagedGateway::new(
        URL,
        TerminalLimits {
            per_person: 2,
            total: 9,
        },
    ));
    let svc = ConsoleService::new(deps)
        .unwrap()
        .with_managed(Some(gateway.clone()));
    (svc, gateway)
}

fn start(w: &World, gateway: &ManagedGateway) {
    start_with(w, gateway, w.clock.now());
}

fn start_with(w: &World, gateway: &ManagedGateway, authority_since: Timestamp) {
    gateway.set_account(Some(ACCOUNT));
    gateway.set_live(Some(LiveGateway {
        browser: "127.0.0.1:45671".parse().unwrap(),
        tunnel: "127.0.0.1:45672".parse().unwrap(),
        since: w.clock.now(),
        authority_since,
    }));
}

async fn ticket(
    w: &World,
    svc: &ConsoleService,
    key: &str,
    kind: TicketKind,
) -> Result<ConsoleTicketResponse, ConsoleError> {
    let request = ConsoleTicketRequest {
        kind,
        ..Default::default()
    };
    svc.ticket(&w.cx(), key, request).await
}

async fn register(w: &World, svc: &ConsoleService) {
    let gate = {
        use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
        let p = Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount)
            .with_scopes(["sandbox:admin".parse().unwrap()].into_iter().collect());
        svc.gateway_context(&w.principal(p), ACCOUNT).unwrap()
    };
    svc.register_tunnel(
        &gate,
        TunnelRegisterRequest {
            sandbox_id: "th-1".into(),
            thread_key: "TH-1".into(),
            machine_id: "machine-1".into(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_ticket_names_wrapts_own_address_while_the_gateway_answers() {
    let w = World::new().await;
    let (svc, gateway) = installation(&w);
    let down = ticket(&w, &svc, "TH-1", TicketKind::Console)
        .await
        .unwrap_err();
    assert_eq!((down.status(), down.code()), (503, "console_unavailable"));

    start(&w, &gateway);
    let reply = ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();
    assert_eq!(reply.url, format!("{URL}/console"));

    // A gateway of one's own stays the gateway.
    let mut deps = w.deps.clone();
    Arc::make_mut(&mut deps.config).gateway_url = Some("wss://sandbox.wrapt.example".into());
    let own = ConsoleService::new(deps).unwrap().with_managed(None);
    let reply = ticket(&w, &own, "TH-1", TicketKind::Console).await.unwrap();
    assert_eq!(reply.url, "wss://sandbox.wrapt.example/console");
}

#[tokio::test]
async fn only_the_running_gateways_account_is_a_gateway() {
    let w = World::new().await;
    let (svc, gateway) = installation(&w);
    assert!(!svc.is_gateway_account(ACCOUNT));
    gateway.set_account(Some(ACCOUNT));
    assert!(svc.is_gateway_account(ACCOUNT));
    assert!(!svc.is_gateway_account(LOCAL_ACCOUNT));
    gateway.set_account(None);
    assert!(!svc.is_gateway_account(ACCOUNT));
}

/// A machine that started before the installation could give it a certificate has no terminal
/// until its next start. The page says so instead of trying for ever.
#[tokio::test]
async fn a_machine_that_never_connected_waits_for_its_next_start() {
    let w = World::new().await;
    let (svc, gateway) = installation(&w);
    *w.access.running_since.write().unwrap() = Some(w.clock.now().as_jiff());
    w.advance(3600);
    let authority_since = w.clock.now();
    start(&w, &gateway);

    // Right after the gateway's start the machines are still on their way.
    w.advance(30);
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();

    w.advance(60);
    let error = ticket(&w, &svc, "TH-1", TicketKind::Console)
        .await
        .unwrap_err();
    assert_eq!(
        (error.status(), error.code()),
        (409, "terminal_after_restart")
    );
    assert!(
        error
            .to_string()
            .contains("Suspend the thread and resume it"),
        "{error}"
    );

    // A machine that has just started gets the same patience.
    *w.access.running_since.write().unwrap() = Some(w.clock.now().as_jiff());
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();
    w.advance(61);
    assert!(ticket(&w, &svc, "TH-1", TicketKind::Console).await.is_err());

    // Once it has connected, a lost connection is only a lost connection.
    register(&w, &svc).await;
    w.advance(3600);
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();

    // A server that started again says nothing about the machine: it has the same certificate and
    // is back when its runner is.
    start_with(&w, &gateway, authority_since);
    w.advance(61);
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();

    // With another authority, as after a move to another server, that certificate is no good.
    w.advance(10);
    start(&w, &gateway);
    w.advance(61);
    assert_eq!(
        ticket(&w, &svc, "TH-1", TicketKind::Console)
            .await
            .unwrap_err()
            .code(),
        "terminal_after_restart"
    );
}

#[tokio::test]
async fn a_person_with_too_many_terminals_reads_the_limit() {
    let w = World::new().await;
    let (svc, gateway) = installation(&w);
    start(&w, &gateway);
    let _one = gateway.enter(USER).unwrap();
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();
    let two = gateway.enter(USER).unwrap();
    let error = ticket(&w, &svc, "TH-1", TicketKind::Console)
        .await
        .unwrap_err();
    assert_eq!((error.status(), error.code()), (409, "too_many_terminals"));
    assert!(error.to_string().contains("2 terminals"), "{error}");
    drop(two);
    ticket(&w, &svc, "TH-1", TicketKind::Console).await.unwrap();
}

/// No SSH and no previews through the server's own gateway.
#[tokio::test]
async fn ssh_needs_a_gateway_of_ones_own_and_ports_are_not_kept() {
    let w = World::new().await;
    let (svc, gateway) = installation(&w);
    start(&w, &gateway);
    let public_key =
        ssh_key::PrivateKey::from_openssh(&wrapt_console::generate_ssh_ca().unwrap().private_key)
            .unwrap()
            .public_key()
            .to_openssh()
            .unwrap();
    let errors = [
        ticket(&w, &svc, "TH-1", TicketKind::Ssh).await.unwrap_err(),
        svc.ssh_cert(&w.cx(), "TH-1", SshCertRequest { public_key })
            .await
            .unwrap_err(),
    ];
    for error in errors {
        assert_eq!(error.code(), "ssh_unavailable");
        assert!(
            error.to_string().contains("console gateway of your own"),
            "{error}"
        );
    }

    // The gateway reports the ports programs listen on. Without previews that is no error, and
    // nothing is kept.
    register(&w, &svc).await;
    let gate = {
        use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
        let p = Principal::new(SYSTEM_USER_ID, Role::Member, PrincipalKind::ServiceAccount)
            .with_scopes(["sandbox:admin".parse().unwrap()].into_iter().collect());
        svc.gateway_context(&w.principal(p), ACCOUNT).unwrap()
    };
    svc.report_ports(
        &gate,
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
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM console.preview")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(kept, 0);
}
