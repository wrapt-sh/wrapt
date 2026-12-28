//! `wrapt-collect serve`: the analytics ingestion edge (ADR-0060).

use std::io::Write as _;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wrapt_clickhouse::{ClickHouse, ClickHouseConfig};
use wrapt_collect::clock::Clock;
use wrapt_collect::enrich::EnrichConfig;
use wrapt_collect::policy::{PolicySigner, generate_keypair};
use wrapt_collect::runtime::{Collector, Settings, Stores};
use wrapt_collect::sinks::archive::{ArchiveCredentials, S3ArchiveStore};
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::snapshot::HttpSource;
use wrapt_collect::{CollectConfig, EdgeConfig, HttpSettings, edge_router, server};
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
    let sink = Arc::new(ClickHouseSink::new(&clickhouse, &ch.database));
    let timeout = Duration::from_secs(config.collect.batch.sink_timeout_secs);
    let stores = Stores {
        events: sink.clone(),
        counters: sink,
        archive: Arc::new(S3ArchiveStore::new(&config.collect.archive, timeout)),
    };
    let collector = Collector::start(settings(&config.collect)?, stores, Clock::system())
        .map_err(|e| e.to_string())?;
    // The snapshot client reports this instance's state and stops the collector when a purge
    // quiesces the edge (the snapshot says `accepting: false`).
    let snapshot = &config.collect.snapshot;
    if snapshot.url.is_empty() {
        tracing::warn!("[collect.snapshot] url is empty: the edge will never become ready");
    } else {
        let source = HttpSource::new(
            snapshot.url.clone(),
            Secret::new(snapshot.token.expose()),
            Duration::from_secs(snapshot.timeout_secs),
        );
        let refresh = Duration::from_secs(snapshot.refresh_secs);
        let client = collector.snapshots(Arc::new(source), refresh);
        tokio::spawn(client.run(shutdown.clone()));
    }
    let result = server::serve(listener, edge_router(collector.state()), shutdown)
        .await
        .map_err(|e| e.to_string());
    // Seals the open batch, flushes, writes the counters, the final manifest and the `closed`
    // marker.
    collector.shutdown().await;
    result
}

fn settings(config: &CollectConfig) -> Result<Settings, String> {
    let policy = if config.policy.signing_key.expose().is_empty() {
        tracing::warn!("[collect.policy] signing_key is empty: /_hx/policy answers 503");
        None
    } else {
        let (seed, key_id) = (config.policy.signing_key.expose(), &config.policy.key_id);
        Some(PolicySigner::from_seed(seed, key_id).map_err(|e| e.to_string())?)
    };
    if config.geo.city_db.is_none() {
        tracing::warn!(
            "no [collect.geo] city_db configured; country and city come only from the CDN header"
        );
    }
    if config.geo.asn_db.is_none() {
        tracing::warn!(
            "no [collect.geo] asn_db configured; the ASN and the datacenter bot rule are off"
        );
    }
    let pii_pepper = config.pii_pepper.expose();
    if pii_pepper.is_empty() {
        tracing::warn!("[collect] pii_pepper is empty: registry `hash` pii rules remove the value");
    }
    Ok(Settings {
        batch: config.batch.clone(),
        pod_name: config.pod_name.clone(),
        enrich: EnrichConfig::from(config),
        http: HttpSettings::from(config),
        scripts: config.scripts.clone(),
        policy,
        pii_pepper: Some(pii_pepper.as_bytes().to_vec()),
    })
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
