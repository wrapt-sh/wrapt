//! `wrapt-collect serve`: the analytics ingestion edge (ADR-0060).

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_collect::batch::Ingestor;
use wrapt_collect::clock::Clock;
use wrapt_collect::counters;
use wrapt_collect::enrich::{EnrichConfig, Enricher};
use wrapt_collect::pipeline::Pipeline;
use wrapt_collect::policy::{PolicySigner, generate_keypair};
use wrapt_collect::sinks::archive::{ArchiveCredentials, S3ArchiveStore};
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::snapshot::{SnapshotClient, SnapshotHandle};
use wrapt_collect::{
    EdgeConfig, EdgeState, HttpSettings, Readiness, ScriptFiles, edge_router, server,
};
use wrapt_config::Secret;

#[derive(Debug, Parser)]
#[command(name = "wrapt-collect", about = "The Wrapt analytics ingestion edge")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Serve the ingestion routes.
    Serve,
    /// Print a new policy signing seed (for `[collect.policy] signing_key`) and its public key
    /// (for the SDK keyrings).
    Keygen,
    /// Print the third-party notices of this binary (licences of its dependencies and of the
    /// vendored uap-core and isbot data).
    Licenses,
}

/// The generated notices of this binary (`node dev/licences/notices.mjs generate`). Embedded, so
/// they stay inside the Docker build context of every build.
const THIRD_PARTY_NOTICES: &str = include_str!("../THIRD_PARTY_NOTICES.md");

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Serve => serve().await,
        Command::Keygen => keygen(),
        Command::Licenses => licenses(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!(%message, "wrapt-collect failed");
            // Telemetry may not be up (a configuration error): `eprintln!` is denied by lint,
            // so write through the standard error handle.
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                format!("wrapt-collect: {message}\n").as_bytes(),
            );
            ExitCode::FAILURE
        }
    }
}

fn keygen() -> Result<(), String> {
    let (seed, public) = generate_keypair();
    let text = format!("signing_key (secret, base64): {seed}\npublic_key (base64url): {public}\n");
    std::io::stdout()
        .write_all(text.as_bytes())
        .map_err(|e| e.to_string())
}

fn licenses() -> Result<(), String> {
    std::io::stdout()
        .write_all(THIRD_PARTY_NOTICES.as_bytes())
        .map_err(|e| e.to_string())
}

async fn serve() -> Result<(), String> {
    let config = EdgeConfig::from_process().map_err(|e| e.to_string())?;
    wrapt_telemetry::init(&config.telemetry).map_err(|e| e.to_string())?;
    let addr = config.collect.listen_addr().map_err(|e| e.to_string())?;
    let listener = TcpListener::bind(addr).await.map_err(|e| e.to_string())?;
    tracing::info!(%addr, "wrapt-collect listening");
    let shutdown = CancellationToken::new();
    let cancel = shutdown.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        cancel.cancel();
    });
    let readiness = Readiness::new();
    // The routes (a later step) read the snapshot through this handle.
    let snapshot = SnapshotHandle::default();
    let mut snapshot_client = None;
    if config.collect.snapshot.url.is_empty() {
        tracing::warn!("[collect.snapshot] url is empty: the edge will never become ready");
    } else {
        snapshot_client = Some(SnapshotClient::new(
            (&config.collect.snapshot).into(),
            snapshot.clone(),
            readiness.clone(),
        ));
    }
    let ch = &config.collect.clickhouse;
    if ch.url.is_empty() || config.collect.archive.endpoint.is_empty() {
        return Err(
            "[collect.clickhouse] url and [collect.archive] endpoint must be set".to_owned(),
        );
    }
    ArchiveCredentials::of(&config.collect.archive)?;
    let mut ch_config = ClickHouseConfig::new(ch.url.clone(), Secret::new(ch.password.expose()));
    ch_config.user = ch.user.clone();
    let clickhouse = ClickHouse::connect(&ch_config).map_err(|e| e.to_string())?;
    let timeout = Duration::from_secs(config.collect.batch.sink_timeout_secs);
    let ingestor = Arc::new(Ingestor::start(
        config.collect.batch.clone(),
        &config.collect.pod_name,
        Clock::system(),
        Arc::new(ClickHouseSink::new(&clickhouse, &ch.database)),
        Arc::new(S3ArchiveStore::new(&config.collect.archive, timeout)),
    ));
    // The snapshot client reports this instance's state and stops the ingestor when a purge
    // quiesces the edge (the snapshot says `accepting: false`).
    if let Some(client) = snapshot_client {
        let client = client
            .with_instance(ingestor.pod())
            .with_quiesce(Arc::clone(&ingestor) as Arc<dyn wrapt_collect::snapshot::Quiesce>);
        tokio::spawn(client.run(shutdown.clone()));
    }
    let enricher = Enricher::new(EnrichConfig::from(&config.collect)).map_err(|e| e.to_string())?;
    let policy = if config.collect.policy.signing_key.expose().is_empty() {
        tracing::warn!("[collect.policy] signing_key is empty: /_hx/policy answers 503");
        None
    } else {
        let signer = PolicySigner::from_seed(
            config.collect.policy.signing_key.expose(),
            &config.collect.policy.key_id,
        )
        .map_err(|e| e.to_string())?;
        Some(Arc::new(signer))
    };
    let pii_pepper = config.collect.pii_pepper.expose();
    if pii_pepper.is_empty() {
        tracing::warn!("[collect] pii_pepper is empty: registry `hash` pii rules remove the value");
    }
    let state = EdgeState {
        readiness,
        snapshot,
        pipeline: Arc::new(
            Pipeline::new(enricher).with_pii_pepper(Some(pii_pepper.as_bytes().to_vec())),
        ),
        ingestor: Arc::clone(&ingestor),
        clock: Clock::system(),
        settings: Arc::new(HttpSettings::from(&config.collect)),
        policy,
        scripts: Arc::new(ScriptFiles::load(&config.collect.scripts)),
    };
    let flusher = counters::Flusher::new(
        Arc::new(ClickHouseSink::new(&clickhouse, &ch.database)),
        ingestor.pod(),
        Clock::system(),
    );
    let reporter = {
        let (ingestor, snapshot, cancel) = (
            Arc::clone(&ingestor),
            state.snapshot.clone(),
            shutdown.clone(),
        );
        tokio::spawn(async move {
            counters::run_reporter(ingestor.stats(), snapshot, cancel, Some(flusher)).await;
        })
    };
    let result = server::serve(listener, edge_router(state), shutdown)
        .await
        .map_err(|e| e.to_string());
    let _ = reporter.await;
    // Seals the open batch, flushes, writes the final manifest and the `closed` marker.
    ingestor.shutdown().await;
    result
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{Cli, Command, THIRD_PARTY_NOTICES};

    #[test]
    fn licenses_subcommand_parses() {
        let cli = Cli::try_parse_from(["wrapt-collect", "licenses"]).expect("parses");
        assert!(matches!(cli.command, Command::Licenses));
    }

    #[test]
    fn printed_notices_name_the_vendored_data_and_the_dependencies() {
        assert!(THIRD_PARTY_NOTICES.contains("uap-core"));
        assert!(THIRD_PARTY_NOTICES.contains("isbot"));
        assert!(THIRD_PARTY_NOTICES.contains("## Licence texts"));
    }
}
