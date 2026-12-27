use super::LocalConfig;
use serde_json::{Value, json};

/// Start document sent only on exec stdin, never logged or persisted by the provider.
pub fn document(config: &LocalConfig, mirror: bool) -> Value {
    let mut doc = endpoints_document(
        &config.core_url,
        config.ssh_user_ca.as_deref(),
        config.threadd_tunnel_addr.as_deref(),
        config.threadd_tunnel_server_name.as_deref(),
    );
    if mirror {
        let host = format!("mirror.{}:{}", config.domain, config.mirror_port);
        doc["docker"] =
            json!({"registry_mirrors":[format!("http://{host}")],"insecure_registries":[host]});
    }
    doc
}

/// The provider-independent part of the start document.
pub fn endpoints_document(
    core_url: &str,
    ssh_user_ca: Option<&str>,
    threadd_tunnel_addr: Option<&str>,
    threadd_tunnel_server_name: Option<&str>,
) -> Value {
    let core_url = core_url.trim_end_matches('/');
    let mut doc = json!({"version":1,"endpoints":{
        "wrapt_url": core_url,
        "wrapt_mcp_url": format!("{core_url}/mcp")
    }});
    if let Some(ca) = ssh_user_ca {
        doc["ssh_user_ca"] = json!(ca);
    }
    if threadd_tunnel_addr.is_some() || threadd_tunnel_server_name.is_some() {
        let mut threadd = json!({});
        if let Some(addr) = threadd_tunnel_addr {
            threadd["tunnel_addr"] = json!(addr);
        }
        if let Some(name) = threadd_tunnel_server_name {
            threadd["tunnel_server_name"] = json!(name);
        }
        doc["threadd"] = threadd;
    }
    doc
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn environment_golden() {
        let config = LocalConfig::default();
        assert_eq!(
            document(&config, true),
            json!({"version":1,"docker":{"registry_mirrors":["http://mirror.sb.wrapt.example:5000"],"insecure_registries":["mirror.sb.wrapt.example:5000"]},"endpoints":{"wrapt_url":"http://host.lima.internal:8081","wrapt_mcp_url":"http://host.lima.internal:8081/mcp"}})
        );
        assert_eq!(
            document(&config, false),
            json!({"version":1,"endpoints":{"wrapt_url":"http://host.lima.internal:8081","wrapt_mcp_url":"http://host.lima.internal:8081/mcp"}})
        );
    }

    #[test]
    fn environment_uses_a_remote_host_forward_address() {
        let config = LocalConfig {
            core_url: "http://10.209.255.1:8081".into(),
            ..LocalConfig::default()
        };
        let doc = document(&config, false);
        assert_eq!(doc["endpoints"]["wrapt_url"], "http://10.209.255.1:8081");
        assert_eq!(
            doc["endpoints"]["wrapt_mcp_url"],
            "http://10.209.255.1:8081/mcp"
        );
    }

    #[test]
    fn environment_uses_the_configured_core_url_without_a_trailing_slash() {
        let config: LocalConfig = serde_json::from_value(json!({
            "core_url":"https://core.wrapt.example:8443/"
        }))
        .unwrap();
        assert_eq!(
            document(&config, false),
            json!({"version":1,"endpoints":{"wrapt_url":"https://core.wrapt.example:8443","wrapt_mcp_url":"https://core.wrapt.example:8443/mcp"}})
        );
    }

    #[test]
    fn environment_with_threadd_and_ssh_ca_golden() {
        let config = LocalConfig {
            ssh_user_ca: Some("ssh-ed25519 AAAAFictional wrapt-user-ca".into()),
            threadd_tunnel_addr: Some("tunnel.sb.wrapt.example:443".into()),
            threadd_tunnel_server_name: Some("tunnel.sb.wrapt.example".into()),
            ..LocalConfig::default()
        };
        assert_eq!(
            document(&config, false),
            json!({"version":1,"endpoints":{"wrapt_url":"http://host.lima.internal:8081","wrapt_mcp_url":"http://host.lima.internal:8081/mcp"},"ssh_user_ca":"ssh-ed25519 AAAAFictional wrapt-user-ca","threadd":{"tunnel_addr":"tunnel.sb.wrapt.example:443","tunnel_server_name":"tunnel.sb.wrapt.example"}})
        );
    }

    #[test]
    fn optional_threadd_keys_are_omitted_independently_and_ca_is_preserved() {
        let mut config = LocalConfig {
            ssh_user_ca: Some("ssh-ed25519 AAAAFictional wrapt-user-ca".into()),
            ..LocalConfig::default()
        };
        assert_eq!(config.threadd_tunnel_addr, None);
        assert_eq!(config.threadd_tunnel_server_name, None);
        let base = document(&config, false);
        assert!(base.get("threadd").is_none());
        assert_eq!(
            base["ssh_user_ca"],
            "ssh-ed25519 AAAAFictional wrapt-user-ca"
        );
        config.threadd_tunnel_addr = Some("tunnel.sb.wrapt.example:443".into());
        let mut expected = base.clone();
        expected["threadd"] = json!({"tunnel_addr":"tunnel.sb.wrapt.example:443"});
        assert_eq!(document(&config, false), expected);
        config.threadd_tunnel_addr = None;
        config.threadd_tunnel_server_name = Some("tunnel.sb.wrapt.example".into());
        expected["threadd"] = json!({"tunnel_server_name":"tunnel.sb.wrapt.example"});
        assert_eq!(document(&config, false), expected);
        let old_config: LocalConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(document(&old_config, false).get("threadd"), None);
    }
}
