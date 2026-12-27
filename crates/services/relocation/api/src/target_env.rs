//! The settings a generated Wrapt server needs so thread runners can connect to it (OV4g plan D3,
//! M3). One list, in three forms: `wrapt server up --runner-links` writes
//! [`compose_target_env`] to `pairing.env`, the Kubernetes chart's test checks the chart against
//! [`chart_target_env`], and the app's follow and preset tests run [`target_env`], so what the tests
//! run is what the installers generate.

/// The environment name of the stable address runners dial (OV4c): with it set, `code_direction()`
/// is `runner_dials`.
pub const CORE_URL: &str = "WRAPT__THREADS__PAIRING__CORE_URL";
/// The environment name of the sandbox listener the runner-link hub needs.
pub const SANDBOX_LISTEN: &str = "WRAPT__SERVER__SANDBOX_LISTEN";
/// The sandbox listener's value: the port threads use for the core, inside the container and never
/// published.
pub const SANDBOX_LISTEN_ADDR: &str = "127.0.0.1:8081";

/// The sandbox listener's value on a Compose stack: all addresses inside the server's container,
/// so Caddy (another container on the Compose network) reaches the runner-link route. The port is
/// never published to the host (OV4g2 D9).
pub const COMPOSE_SANDBOX_LISTEN_ADDR: &str = "0.0.0.0:8081";

/// The environment name of the preset setup code's hash (`[identity] setup_token_sha256`). The
/// value is published and proves nothing by itself: the move proves the code (or move key) in
/// `claim`.
pub const SETUP_HASH: &str = "WRAPT__IDENTITY__SETUP_TOKEN_SHA256";

/// The environment name of the hash of the key the proxy sends in `X-Wrapt-Proxy-Key` on the runner
/// paths (`[threads.pairing] proxy_key_sha256`, OV4g-P D5).
pub const PROXY_KEY_SHA256: &str = "WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256";
/// The environment name of the proxy peers: comma-separated CIDRs whose connections to the sandbox
/// listener are the proxy (`[threads.pairing] proxy_peers`, OV4g-P D5, D7).
pub const PROXY_PEERS: &str = "WRAPT__THREADS__PAIRING__PROXY_PEERS";

/// The setting that arms the preset setup code, for the hash `sha256_hex` (`setup.env`).
#[must_use]
pub fn setup_env(sha256_hex: &str) -> Vec<(&'static str, String)> {
    vec![(SETUP_HASH, sha256_hex.to_owned())]
}

/// The setting that lets the sandbox listener trust the proxy that sends a key whose SHA-256 is
/// `sha256_hex` (`wrapt server up --runner-links` appends it to `pairing.env`, OV4g-P D6).
#[must_use]
pub fn proxy_key_env(sha256_hex: &str) -> Vec<(&'static str, String)> {
    vec![(PROXY_KEY_SHA256, sha256_hex.to_owned())]
}

/// The text of a Compose `env_file` for `lines`: one `NAME=value` per line, no quoting (every value
/// here is plain). `wrapt server up` writes `setup.env` and `pairing.env` with it.
#[must_use]
pub fn env_file_text(lines: &[(&'static str, String)]) -> String {
    lines.iter().map(|(k, v)| format!("{k}={v}\n")).collect()
}

/// The environment of a server that accepts runner links, for the app's public address
/// `public_url` (trailing slashes are dropped). Exactly two settings, in this order.
#[must_use]
pub fn target_env(public_url: &str) -> Vec<(&'static str, String)> {
    vec![
        (CORE_URL, public_url.trim_end_matches('/').to_owned()),
        (SANDBOX_LISTEN, SANDBOX_LISTEN_ADDR.to_owned()),
    ]
}

/// [`target_env`] for a Compose stack (`wrapt server up --runner-links`): the same two settings,
/// with the sandbox listener on all addresses of the container.
#[must_use]
pub fn compose_target_env(public_url: &str) -> Vec<(&'static str, String)> {
    vec![
        (CORE_URL, public_url.trim_end_matches('/').to_owned()),
        (SANDBOX_LISTEN, COMPOSE_SANDBOX_LISTEN_ADDR.to_owned()),
    ]
}

/// [`target_env`] for the Kubernetes chart Wrapt serves (`runnerLinks`, OV4g-K): the same two
/// settings as a Compose stack, with the sandbox listener on all addresses of the pod, so the
/// ingress controller (another pod) reaches the runner-link route through the listener's own
/// Service. The chart's test compares the chart with this list.
#[must_use]
pub fn chart_target_env(public_url: &str) -> Vec<(&'static str, String)> {
    compose_target_env(public_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_the_stable_address_and_the_sandbox_listener_and_nothing_else() {
        assert_eq!(
            target_env("https://wrapt.example.com"),
            vec![
                (
                    "WRAPT__THREADS__PAIRING__CORE_URL",
                    "https://wrapt.example.com".to_owned()
                ),
                ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081".to_owned()),
            ]
        );
    }

    #[test]
    fn a_compose_stack_listens_on_all_addresses_inside_its_container() {
        assert_eq!(
            compose_target_env("https://wrapt.example.com/"),
            vec![
                (
                    "WRAPT__THREADS__PAIRING__CORE_URL",
                    "https://wrapt.example.com".to_owned()
                ),
                ("WRAPT__SERVER__SANDBOX_LISTEN", "0.0.0.0:8081".to_owned()),
            ]
        );
        // The follow and preset tests keep the loopback value.
        assert_eq!(target_env("https://w.example")[1].1, "127.0.0.1:8081");
    }

    #[test]
    fn the_chart_listens_on_all_addresses_inside_its_pod() {
        assert_eq!(
            chart_target_env("https://wrapt.example.com/"),
            vec![
                (
                    "WRAPT__THREADS__PAIRING__CORE_URL",
                    "https://wrapt.example.com".to_owned()
                ),
                ("WRAPT__SERVER__SANDBOX_LISTEN", "0.0.0.0:8081".to_owned()),
            ]
        );
    }

    #[test]
    fn an_env_file_has_one_plain_line_per_setting() {
        assert_eq!(
            env_file_text(&setup_env("ab")),
            "WRAPT__IDENTITY__SETUP_TOKEN_SHA256=ab\n"
        );
        assert_eq!(
            env_file_text(&target_env("https://w.example")),
            "WRAPT__THREADS__PAIRING__CORE_URL=https://w.example\nWRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:8081\n"
        );
    }

    #[test]
    fn the_proxy_key_setting_is_the_hash_and_nothing_else() {
        assert_eq!(
            proxy_key_env("ab"),
            vec![("WRAPT__THREADS__PAIRING__PROXY_KEY_SHA256", "ab".to_owned())]
        );
        assert_eq!(PROXY_PEERS, "WRAPT__THREADS__PAIRING__PROXY_PEERS");
        // The shared settings stay two.
        assert_eq!(compose_target_env("https://w.example").len(), 2);
        assert_eq!(chart_target_env("https://w.example").len(), 2);
    }

    #[test]
    fn a_trailing_slash_is_dropped() {
        assert_eq!(
            target_env("https://wrapt.example.com/")[0].1,
            "https://wrapt.example.com"
        );
    }
}
