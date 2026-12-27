//! OV4g tasks 3 and 4: Wrapt's side of telling runners that Wrapt moved. The
//! machine ends are in-process, on loopback, with real keys; the machine side of the link is the
//! link crate's `runner_start_or_moved`.
//!
//! Every wait is a bounded loop; nothing asserts a duration. The notifier runs with millisecond
//! back-off (`fast_timing`), so no test waits real minutes.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::{CONNECTION, UPGRADE};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_runner_link::moved::{MovedDirection, MovedNotice, RunnerStarted, runner_start_or_moved};
use wrapt_runner_link::{
    EndedState, HANDSHAKE_TIMEOUT, LinkError, PeerKey, Preface, Refusal, client_config,
    server_config_pinned, tls_accept, tls_connect, upgrade_dial,
};
use wrapt_runner_pairing::MachineKey;
use wrapt_threads::runner::link::moved::{
    MovedAcceptor, MovedEnv, MovedFacts, MovedHandle, MovedNotifier, MovedTiming,
    outstanding_handoffs,
};

use super::runner_link_hub::{claimed, dials_api, link_key_of, until, wrapt_peer};
use super::runner_pairing_guard::{Pairing, confirmed, paired};
use super::support::http::Api;
use super::support::*;

// --- helpers -----------------------------------------------------------------------------------

pub(super) const NEW_ORIGIN: &str = "https://new.example";

pub(super) fn facts(direction: MovedDirection) -> MovedFacts {
    MovedFacts {
        to: NEW_ORIGIN.to_owned(),
        direction,
        local_certificate: false,
    }
}

fn fast_timing() -> MovedTiming {
    MovedTiming {
        base: Duration::from_millis(20),
        cap: Duration::from_millis(100),
        scan: Duration::from_millis(20),
    }
}

fn env(fx: &Fx) -> MovedEnv {
    MovedEnv {
        db: fx.deps.db.clone(),
        seats: fx.deps.seats.clone(),
        clock: fx.deps.clock.clone(),
    }
}

async fn notifier(fx: &Fx) -> MovedHandle {
    MovedNotifier::start(env(fx), fast_timing()).await.unwrap()
}

/// What a machine end does with one connection.
#[derive(Clone, Copy, Debug)]
enum Plan {
    /// Reads `moved`, then acknowledges.
    Ack,
    /// Closes the connection at once (before TLS): the answer never arrives.
    Drop,
    /// Reads `moved` and closes without acknowledging (a crash before it persisted).
    NoAck,
}

/// A machine that Wrapt dials. Each connection follows the next [`Plan`] (then `Ack`).
struct Machine {
    addr: SocketAddr,
    accepts: Arc<AtomicUsize>,
    told: Arc<Mutex<Vec<MovedNotice>>>,
    plans: Arc<Mutex<VecDeque<Plan>>>,
    task: JoinHandle<()>,
}

impl Machine {
    async fn start(p: &Pairing, wrapt: PeerKey, plans: &[Plan]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::on(listener, p, wrapt, plans)
    }

    fn on(listener: TcpListener, p: &Pairing, wrapt: PeerKey, plans: &[Plan]) -> Self {
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let told = Arc::new(Mutex::new(Vec::new()));
        let plans = Arc::new(Mutex::new(plans.iter().copied().collect::<VecDeque<_>>()));
        let config = server_config_pinned(&link_key_of(p.key()), wrapt).unwrap();
        let preface = Preface {
            versions: vec![1, 2],
            agent: "wrapt-sandbox-test".to_owned(),
            pairing: p.id.to_string(),
        };
        let (n, seen, queue) = (accepts.clone(), told.clone(), plans.clone());
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                n.fetch_add(1, Ordering::SeqCst);
                let plan = queue.lock().unwrap().pop_front().unwrap_or(Plan::Ack);
                if matches!(plan, Plan::Drop) {
                    drop(tcp);
                    continue;
                }
                let (config, preface, seen) = (config.clone(), preface.clone(), seen.clone());
                tokio::spawn(async move {
                    let Ok((tls, _)) = tls_accept(tcp, config).await else {
                        return;
                    };
                    if let Ok(RunnerStarted::Moved(pending)) =
                        runner_start_or_moved(tls, &preface).await
                    {
                        seen.lock().unwrap().push(pending.notice().clone());
                        if matches!(plan, Plan::Ack) {
                            let _ = pending.ack().await;
                        }
                    }
                });
            }
        });
        Self {
            addr,
            accepts,
            told,
            plans,
            task,
        }
    }

    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::SeqCst)
    }

    fn told(&self) -> usize {
        self.told.lock().unwrap().len()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.task.abort();
        let _ = &self.plans;
    }
}

/// Records `wrapt_dials` and the address on the pairing, as an administrator who typed it.
async fn dial_at(fx: &Fx, id: Uuid, address: SocketAddr) {
    sqlx::query(
        "UPDATE threads.runner_pairing SET link_direction = 'wrapt_dials', link_address = $2
         WHERE id = $1",
    )
    .bind(id)
    .bind(address.to_string())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn acked(fx: &Fx, id: Uuid) -> (Option<String>, Option<String>) {
    let (at, to): (Option<wrapt_core::Timestamp>, Option<String>) =
        sqlx::query_as("SELECT moved_acked_at, moved_to FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    (at.map(|t| t.as_microsecond().to_string()), to)
}

async fn await_acked(fx: &Fx, id: Uuid) {
    until("moved_acked_at", || async {
        acked(fx, id).await.0.map(|_| ())
    })
    .await;
}

async fn confirmed_dialed(api: &Api) -> (Pairing, Machine) {
    let p = confirmed(api).await;
    let wrapt = wrapt_peer(&api.fx).await;
    let machine = Machine::start(&p, wrapt, &[]).await;
    dial_at(&api.fx, p.id, machine.addr).await;
    (p, machine)
}

/// Gives the notifier a few scans to (wrongly) act.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(400)).await;
}

// --- the notifier (Wrapt dials) ------------------------------------------------------------

#[tokio::test]
async fn moved_nothing_is_told_without_facts() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, machine) = confirmed_dialed(&api).await;
    let notifier = notifier(fx).await;
    settle().await;
    assert_eq!(machine.accepts(), 0);
    assert_eq!(acked(fx, p.id).await, (None, None));

    // Once the app has the commit acknowledged it supplies the facts, and the machine is told.
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    await_acked(fx, p.id).await;
    let (_, to) = acked(fx, p.id).await;
    assert_eq!(to.as_deref(), Some(NEW_ORIGIN));
    let told = machine.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].to, NEW_ORIGIN);
    assert_eq!(told[0].direction, MovedDirection::RunnerDials);
    notifier.stop().await;
}

#[tokio::test]
async fn moved_withdrawn_facts_stop_the_telling() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, machine) = confirmed_dialed(&api).await;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    await_acked(fx, p.id).await;
    notifier.set_facts(None);
    sqlx::query("UPDATE threads.runner_pairing SET moved_acked_at = NULL, moved_to = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let before = machine.accepts();
    settle().await;
    assert_eq!(machine.accepts(), before);
    notifier.stop().await;
}

#[tokio::test]
async fn moved_an_acknowledged_machine_is_not_dialed_again() {
    let api = dials_api().await;
    let fx = &api.fx;
    let (p, machine) = confirmed_dialed(&api).await;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    await_acked(fx, p.id).await;
    let after_ack = machine.accepts();
    assert_eq!(after_ack, 1);
    settle().await;
    assert_eq!(machine.accepts(), after_ack);
    notifier.stop().await;
}

#[tokio::test]
async fn moved_a_dropped_link_and_a_close_without_acknowledgement_are_dialed_again() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let wrapt = wrapt_peer(fx).await;
    let machine = Machine::start(&p, wrapt, &[Plan::Drop, Plan::NoAck]).await;
    dial_at(fx, p.id, machine.addr).await;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));

    // The machine read `moved` once without acknowledging: nothing is recorded yet.
    until("the unacknowledged answer", || async {
        (machine.told() >= 1).then_some(())
    })
    .await;
    assert_eq!(acked(fx, p.id).await, (None, None));
    // The next dial is acknowledged.
    await_acked(fx, p.id).await;
    assert_eq!(machine.told(), 2);
    assert!(machine.accepts() >= 3, "{}", machine.accepts());
    notifier.stop().await;
}

#[tokio::test]
async fn moved_an_unreachable_machine_is_retried() {
    let api = dials_api().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    let wrapt = wrapt_peer(fx).await;
    // A port nothing listens on.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    dial_at(fx, p.id, addr).await;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    until("two failed attempts", || async {
        (notifier.attempts() >= 2).then_some(())
    })
    .await;
    assert_eq!(acked(fx, p.id).await, (None, None));

    // The machine comes up on that address: the next retry reaches it.
    let listener = TcpListener::bind(addr).await.unwrap();
    let machine = Machine::on(listener, &p, wrapt, &[]);
    await_acked(fx, p.id).await;
    assert_eq!(machine.told(), 1);
    notifier.stop().await;
}

#[tokio::test]
async fn moved_pending_and_ended_pairings_are_not_told() {
    let api = dials_api().await;
    let fx = &api.fx;
    let wrapt = wrapt_peer(fx).await;
    let pending = paired(&api).await;
    let pending_end = Machine::start(&pending, wrapt.clone(), &[]).await;
    dial_at(fx, pending.id, pending_end.addr).await;
    let (ended, ended_end) = confirmed_dialed(&api).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'cancelled', ended_at = $2 WHERE id = $1",
    )
    .bind(ended.id)
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    // A confirmed one proves the notifier ran.
    let (live, live_end) = confirmed_dialed(&api).await;

    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    await_acked(fx, live.id).await;
    settle().await;
    assert_eq!(live_end.told(), 1);
    assert_eq!(pending_end.accepts(), 0);
    assert_eq!(ended_end.accepts(), 0);
    assert_eq!(acked(fx, pending.id).await, (None, None));
    assert_eq!(acked(fx, ended.id).await, (None, None));
    notifier.stop().await;
}

// --- the acceptor (the runner dials) -------------------------------------------------------

async fn upgrade_route(State(acceptor): State<MovedAcceptor>, mut request: Request) -> Response {
    let upgraded = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        if let Ok(io) = upgraded.await {
            acceptor
                .serve_upgraded(hyper_util::rt::TokioIo::new(io))
                .await;
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(UPGRADE, "wrapt-link".parse().unwrap());
    headers.insert(CONNECTION, "upgrade".parse().unwrap());
    response
}

/// The moved server's upgrade route on a loopback listener; returns the origin to dial.
async fn moved_server(acceptor: MovedAcceptor) -> String {
    let app = Router::new()
        .route("/api/internal/runner-link/v1", get(upgrade_route))
        .with_state(acceptor);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

/// What a runner that dials the moved server sees: the notice it was told, and whether it
/// acknowledged. A refusal or a close is the error.
async fn dial_moved(
    core: &str,
    key: &MachineKey,
    wrapt: PeerKey,
    pairing: &str,
) -> Result<MovedNotice, LinkError> {
    let upgraded = upgrade_dial(core).await?;
    let tls = tls_connect(
        upgraded,
        client_config(&link_key_of(key), wrapt).unwrap(),
        HANDSHAKE_TIMEOUT,
    )
    .await?;
    let preface = Preface {
        versions: vec![1, 2],
        agent: "wrapt-sandbox-test".to_owned(),
        pairing: pairing.to_owned(),
    };
    match runner_start_or_moved(tls, &preface).await? {
        RunnerStarted::Moved(pending) => {
            let notice = pending.notice().clone();
            pending.ack().await?;
            Ok(notice)
        }
        RunnerStarted::Linked(..) => panic!("a moved server never links"),
    }
}

#[tokio::test]
async fn moved_the_acceptor_answers_a_runner_that_dials_with_the_right_key() {
    let api = Api::new().await;
    let fx = &api.fx;
    let notifier = notifier(fx).await;
    let core = moved_server(notifier.acceptor()).await;
    let wrapt = wrapt_peer(fx).await;
    let (key, id) = claimed(&api, true, "198.51.100.61").await;

    // No facts yet (the commit is not acknowledged): closed with no answer.
    let early = dial_moved(&core, &key, wrapt.clone(), &id.to_string()).await;
    assert!(
        early.is_err() && !matches!(early, Err(LinkError::Refused(_))),
        "{early:?}"
    );
    assert_eq!(acked(fx, id).await, (None, None));

    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    let notice = dial_moved(&core, &key, wrapt.clone(), &id.to_string())
        .await
        .unwrap();
    assert_eq!(notice.to, NEW_ORIGIN);
    assert_eq!(notice.direction, MovedDirection::RunnerDials);
    await_acked(fx, id).await;
    assert_eq!(acked(fx, id).await.1.as_deref(), Some(NEW_ORIGIN));
    notifier.stop().await;
}

#[tokio::test]
async fn moved_the_acceptor_closes_on_an_unknown_key_with_no_answer() {
    let api = Api::new().await;
    let fx = &api.fx;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    let core = moved_server(notifier.acceptor()).await;
    let wrapt = wrapt_peer(fx).await;
    let (_, id) = claimed(&api, true, "198.51.100.62").await;
    let stranger = MachineKey::generate().unwrap();
    let outcome = dial_moved(&core, &stranger, wrapt, &id.to_string()).await;
    assert!(
        matches!(&outcome, Err(e) if !matches!(e, LinkError::Refused(_))),
        "{outcome:?}"
    );
    assert_eq!(acked(fx, id).await, (None, None));
    notifier.stop().await;
}

#[tokio::test]
async fn moved_the_acceptor_does_not_tell_pending_or_ended_pairings() {
    let api = Api::new().await;
    let fx = &api.fx;
    let notifier = notifier(fx).await;
    notifier.set_facts(Some(facts(MovedDirection::RunnerDials)));
    let core = moved_server(notifier.acceptor()).await;
    let wrapt = wrapt_peer(fx).await;

    let (pending_key, pending) = claimed(&api, false, "198.51.100.63").await;
    let refused = dial_moved(&core, &pending_key, wrapt.clone(), &pending.to_string()).await;
    assert!(
        matches!(refused, Err(LinkError::Refused(Refusal::PairingUnknown))),
        "{refused:?}"
    );
    assert_eq!(acked(fx, pending).await, (None, None));

    let (ended_key, ended) = claimed(&api, true, "198.51.100.64").await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'cancelled', ended_at = $2 WHERE id = $1",
    )
    .bind(ended)
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let refused = dial_moved(&core, &ended_key, wrapt, &ended.to_string()).await;
    assert!(
        matches!(
            refused,
            Err(LinkError::Refused(Refusal::PairingEnded {
                state: EndedState::Cancelled
            }))
        ),
        "{refused:?}"
    );
    assert_eq!(acked(fx, ended).await, (None, None));
    notifier.stop().await;
}

// --- the hold on deleting the moved database -----------------------------------------------

#[tokio::test]
async fn moved_outstanding_handoffs_count_confirmed_pairings_not_yet_acknowledged() {
    let api = Api::new().await;
    let fx = &api.fx;
    assert_eq!(outstanding_handoffs(&fx.deps.db).await.unwrap(), 0);

    let (_, one) = claimed(&api, true, "198.51.100.65").await;
    let (_, two) = claimed(&api, true, "198.51.100.66").await;
    // Pending, and an OV4b pairing with no link direction, do not count.
    claimed(&api, false, "198.51.100.67").await;
    let direct = confirmed(&api).await;
    sqlx::query("UPDATE threads.runner_pairing SET link_direction = NULL WHERE id = $1")
        .bind(direct.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(outstanding_handoffs(&fx.deps.db).await.unwrap(), 2);

    sqlx::query("UPDATE threads.runner_pairing SET moved_acked_at = $2 WHERE id = $1")
        .bind(one)
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(outstanding_handoffs(&fx.deps.db).await.unwrap(), 1);

    // An ended pairing is no longer waited for.
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'cancelled', ended_at = $2 WHERE id = $1",
    )
    .bind(two)
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(outstanding_handoffs(&fx.deps.db).await.unwrap(), 0);
}

// --- the migration -------------------------------------------------------------------------

#[tokio::test]
async fn moved_columns_are_nullable_and_old_and_new_values_are_accepted() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = paired(&api).await;
    // A row made by the previous release's statements has nulls.
    assert_eq!(acked(fx, p.id).await, (None, None));
    let columns: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT column_name, data_type, is_nullable, column_default
         FROM information_schema.columns
         WHERE table_schema = 'threads' AND table_name = 'runner_pairing'
           AND column_name IN ('moved_acked_at', 'moved_to') ORDER BY column_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        columns,
        vec![
            (
                "moved_acked_at".to_owned(),
                "timestamp with time zone".to_owned(),
                "YES".to_owned(),
                None
            ),
            (
                "moved_to".to_owned(),
                "text".to_owned(),
                "YES".to_owned(),
                None
            ),
        ]
    );
    // The old values and the new link details are all accepted.
    for (state, detail) in [
        ("connected", "1"),
        ("waiting", "moved"),
        ("unreachable", "needs_relay"),
        ("unreachable", "connect"),
    ] {
        sqlx::query(
            "UPDATE threads.runner_pairing SET link_state = $2, link_detail = $3 WHERE id = $1",
        )
        .bind(p.id)
        .bind(state)
        .bind(detail)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    // An insert that names none of the new columns (the previous release) still works.
    sqlx::query(
        "INSERT INTO threads.runner_pairing
            (id, profile, method, state, public_key, fingerprint, hostname, kind,
             backend_identity, account_id, account_name, created_at)
         VALUES ($1, 'older-release', 'code', 'cancelled', 'ssh-ed25519 AAAA', 'SHA256:x',
                 'host.example', 'docker', 'docker:older.example', $2, 'older-account', now())",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
}
