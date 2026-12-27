//! mDNS advertise and browse for unpaired machines (D8).
//!
//! `browse` blocks for its duration: call it from `spawn_blocking`.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};

/// The DNS-SD service type.
pub const SERVICE_TYPE: &str = "_wrapt-runner._tcp.local.";

/// Discovery failed.
#[derive(Debug, thiserror::Error)]
#[error("mDNS: {0}")]
pub struct DiscoveryError(String);

/// A machine found on the local network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundMachine {
    /// The advertised instance name (the machine's host name).
    pub hostname: String,
    /// The address to dial (IPv4 preferred).
    pub address: IpAddr,
    /// The pairing port.
    pub port: u16,
    /// The first 12 characters of the key fingerprint (`fp`).
    pub fingerprint_hint: String,
}

/// The TXT records of an advertisement: `v=1` and `fp=<hint>`.
#[must_use]
pub fn txt_encode(fingerprint_hint: &str) -> Vec<(String, String)> {
    vec![
        ("v".into(), "1".into()),
        ("fp".into(), fingerprint_hint.to_string()),
    ]
}

/// Reads the hint back; `None` for another protocol version or no `fp`.
#[must_use]
pub fn txt_parse(get: impl Fn(&str) -> Option<String>) -> Option<String> {
    if get("v")? != "1" {
        return None;
    }
    get("fp").filter(|fp| !fp.is_empty())
}

/// Maps a resolved service to a result: the instance name, an IPv4 address if there is one
/// (else the lowest IPv6), and the hint.
#[must_use]
pub fn found_from(
    instance: &str,
    addresses: &[IpAddr],
    port: u16,
    fingerprint_hint: &str,
) -> Option<FoundMachine> {
    let mut sorted: Vec<IpAddr> = addresses.to_vec();
    sorted.sort_by_key(|a| (a.is_ipv6(), *a));
    Some(FoundMachine {
        hostname: instance.to_string(),
        address: *sorted.first()?,
        port,
        fingerprint_hint: fingerprint_hint.to_string(),
    })
}

/// A running advertisement; dropping it stops the advertisement.
pub struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    /// Advertises `hostname` on `port` with TXT `v=1`, `fp=<hint>`.
    ///
    /// # Errors
    /// [`DiscoveryError`] when multicast is unavailable.
    pub fn start(
        hostname: &str,
        port: u16,
        fingerprint_hint: &str,
    ) -> Result<Self, DiscoveryError> {
        let err = |e: mdns_sd::Error| DiscoveryError(e.to_string());
        let daemon = ServiceDaemon::new().map_err(err)?;
        let host = format!("{}.local.", hostname.trim_end_matches('.'));
        let txt = txt_encode(fingerprint_hint);
        let info = ServiceInfo::new(SERVICE_TYPE, hostname, &host, "", port, txt.as_slice())
            .map_err(err)?
            .enable_addr_auto();
        let fullname = info.get_fullname().to_string();
        daemon.register(info).map_err(err)?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

/// Browses for `duration` and returns the machines found, one per instance.
///
/// # Errors
/// [`DiscoveryError`] when multicast is unavailable.
pub fn browse(duration: Duration) -> Result<Vec<FoundMachine>, DiscoveryError> {
    let err = |e: mdns_sd::Error| DiscoveryError(e.to_string());
    let daemon = ServiceDaemon::new().map_err(err)?;
    let receiver = daemon.browse(SERVICE_TYPE).map_err(err)?;
    let deadline = Instant::now() + duration;
    let mut found: Vec<FoundMachine> = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let Ok(event) = receiver.recv_timeout(left) else {
            break;
        };
        if let ServiceEvent::ServiceResolved(service) = event {
            let addresses: Vec<IpAddr> = service
                .addresses
                .iter()
                .map(mdns_sd::ScopedIp::to_ip_addr)
                .collect();
            let hint = txt_parse(|k| service.get_property_val_str(k).map(str::to_string));
            let instance = mdns_sd::instance_name_unescaped(service.get_fullname());
            if let Some(hint) = hint
                && let Some(machine) = found_from(&instance, &addresses, service.get_port(), &hint)
                && !found.iter().any(|f| f.hostname == machine.hostname)
            {
                found.push(machine);
            }
        }
    }
    let _ = daemon.shutdown();
    Ok(found)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn txt_round_trips_and_rejects_other_versions() {
        let txt = txt_encode("AbCdEfGhIjKl");
        let get = |k: &str| txt.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(txt_parse(get).as_deref(), Some("AbCdEfGhIjKl"));
        assert_eq!(txt_parse(|k| (k == "v").then(|| "2".to_string())), None);
        assert_eq!(txt_parse(|k| (k == "fp").then(|| "x".to_string())), None);
        assert_eq!(
            txt_parse(|k| Some(if k == "v" { "1" } else { "" }.to_string())),
            None
        );
    }

    #[test]
    fn results_prefer_ipv4_and_need_an_address() {
        let v6: IpAddr = "fd00::1".parse().unwrap_or(IpAddr::from([0; 16]));
        let v4: IpAddr = "192.0.2.7".parse().unwrap_or(IpAddr::from([0; 4]));
        let found = found_from("build-1", &[v6, v4], 8097, "hint").expect("one address");
        assert_eq!(found.address, v4);
        assert_eq!(found.hostname, "build-1");
        assert_eq!(found.port, 8097);
        assert_eq!(found.fingerprint_hint, "hint");
        assert!(found_from("x", &[], 1, "h").is_none());
    }

    /// Needs working multicast on the host; run by hand: `cargo test --features discovery -- --ignored`.
    #[test]
    #[ignore = "needs multicast on the host"]
    fn advertise_then_browse_round_trip() {
        let _ad = Advertiser::start("pairing-test-host", 8097, "AbCdEfGhIjKl").expect("multicast");
        let found = browse(Duration::from_secs(4)).expect("multicast");
        assert!(
            found
                .iter()
                .any(|f| f.hostname == "pairing-test-host" && f.port == 8097)
        );
    }
}
