#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::vm;

use std::net::{IpAddr, TcpListener, TcpStream};
use vm::{VmWrapt, check};
use wrapt_sandbox::{
    local::docker::DockerOps,
    provider::{RuntimeFile, RuntimeOwner, SandboxError},
    testing::contract::ContractWrapt,
};

#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn public_https_is_reachable_with_mirror_positive_control() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = h.start_machine("https").await?;
        h.mirror_positive_control(&machine).await?;
        let response = h
            .probe(
                &machine,
                &["curl", "-sS", "-I", "-m", "20", "https://example.com/"],
            )
            .await?;
        check(
            response.exit_code == 0
                && String::from_utf8_lossy(&response.stdout)
                    .lines()
                    .any(|line| line.starts_with("HTTP/")),
            "thread could not reach public HTTPS directly",
        )?;
        h.mirror_positive_control(&machine).await
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn public_dns_resolves_with_mirror_positive_control() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = h.start_machine("dns").await?;
        h.mirror_positive_control(&machine).await?;
        let alias = format!("mirror.{}", h.config.domain);
        check(
            h.probe(&machine, &["getent", "hosts", &alias])
                .await?
                .exit_code
                == 0,
            "plane DNS does not resolve",
        )?;
        check(
            h.probe(
                &machine,
                &["timeout", "10", "getent", "hosts", "example.com"],
            )
            .await?
            .exit_code
                == 0,
            "thread could not resolve public DNS",
        )?;
        check(
            h.probe(&machine, &["getent", "hosts", &alias])
                .await?
                .exit_code
                == 0,
            "plane DNS stopped resolving",
        )
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn cross_thread_routes_are_blocked_with_listener_positive_control() -> Result<(), SandboxError>
{
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (first, _) = h.start_machine("first").await?;
        let (second, _) = h.start_machine("second").await?;
        h.mirror_positive_control(&first).await?;
        h.mirror_positive_control(&second).await?;
        h.detached_probe(
            &second,
            &[
                "systemd-socket-activate",
                "--accept",
                "--inetd",
                "--listen=0.0.0.0:8000",
                "/bin/cat",
            ],
        )
        .await?;
        h.wait_tcp(&second, "127.0.0.1", "8000").await?;
        let second_ip = second
            .address
            .ok_or_else(|| vm::failure("second machine has no address"))?
            .to_string();
        check(
            matches!(
                h.probe(
                    &first,
                    &[
                        "timeout",
                        "3",
                        "bash",
                        "-c",
                        "exec 3<>/dev/tcp/$1/$2",
                        "bash",
                        &second_ip,
                        "8000"
                    ]
                )
                .await?
                .exit_code,
                1 | 124
            ),
            "first thread reached second thread",
        )?;

        let second_info = h
            .docker
            .inspect_container(second.id.as_str())
            .await?
            .ok_or_else(|| vm::failure("second container missing"))?;
        let second_network = second_info
            .networks
            .keys()
            .next()
            .ok_or_else(|| vm::failure("second network missing"))?;
        let network = h
            .docker
            .engine()
            .inspect_network(second_network, None)
            .await
            .map_err(vm::engine_error)?;
        let subnet = network
            .ipam
            .and_then(|ipam| ipam.config)
            .unwrap_or_default()
            .into_iter()
            .find_map(|config| config.subnet)
            .ok_or_else(|| vm::failure("second subnet missing"))?;
        let first_info = h
            .docker
            .inspect_container(first.id.as_str())
            .await?
            .ok_or_else(|| vm::failure("first container missing"))?;
        let first_network = first_info
            .networks
            .keys()
            .next()
            .ok_or_else(|| vm::failure("first network missing"))?;
        let plane = h
            .docker
            .inspect_container("workplace-mirror")
            .await?
            .ok_or_else(|| vm::failure("plane container missing"))?;
        let via = plane
            .networks
            .get(first_network)
            .ok_or_else(|| vm::failure("plane not on first network"))?
            .to_string();
        check(
            h.probe(&first, &["ip", "route", "add", &subnet, "via", &via])
                .await?
                .exit_code
                == 0,
            "could not install route through plane",
        )?;
        check(
            matches!(
                h.probe(
                    &first,
                    &[
                        "timeout",
                        "3",
                        "bash",
                        "-c",
                        "exec 3<>/dev/tcp/$1/$2",
                        "bash",
                        &second_ip,
                        "8000"
                    ]
                )
                .await?
                .exit_code,
                1 | 124
            ),
            "route through plane reached another thread",
        )?;
        h.wait_tcp(&second, "127.0.0.1", "8000").await?;
        h.mirror_positive_control(&first).await
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn container_spec_processes_and_runtime_tmpfs_match_contract() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = h.start_machine("spec").await?;
        h.mirror_positive_control(&machine).await?;
        let runtime: wrapt_sandbox::provider::RuntimePath =
            "/run/wrapt/containment-auth.json".parse()?;
        let marker = "fictional-runtime-content-for-containment";
        h.provider()
            .put_runtime_file(
                &machine,
                RuntimeFile::new(
                    runtime.clone(),
                    RuntimeOwner::Dev,
                    0o600,
                    marker.as_bytes().to_vec().into(),
                )?,
            )
            .await?;
        check(
            h.read_runtime_file(&machine, &runtime).await?.as_deref() == Some(marker.as_bytes()),
            "runtime file was not written",
        )?;
        let fstype = h
            .probe(
                &machine,
                &[
                    "findmnt",
                    "-n",
                    "-o",
                    "FSTYPE",
                    "--target",
                    runtime.as_str(),
                ],
            )
            .await?;
        check(
            fstype.exit_code == 0 && fstype.stdout == b"tmpfs\n",
            "runtime file is not on tmpfs",
        )?;
        let inspected = h
            .docker
            .engine()
            .inspect_container(machine.id.as_str(), None)
            .await
            .map_err(vm::engine_error)?;
        let mounts = inspected.mounts.unwrap_or_default();
        check(
            mounts.len() == 1
                && mounts[0].typ.as_deref() == Some("volume")
                && mounts[0].destination.as_deref() == Some("/data"),
            "mounts are not exactly one volume at /data",
        )?;
        let host = inspected
            .host_config
            .ok_or_else(|| vm::failure("host config missing"))?;
        check(
            host.port_bindings
                .as_ref()
                .is_none_or(std::collections::HashMap::is_empty)
                && host.publish_all_ports != Some(true),
            "container publishes ports",
        )?;
        check(
            host.privileged == Some(true)
                && host.cgroupns_mode == Some(bollard::models::HostConfigCgroupnsModeEnum::PRIVATE),
            "container privilege/cgroup namespace differs from contract",
        )?;
        check(
            host.binds.as_ref().is_none_or(Vec::is_empty),
            "container has a bind mount",
        )?;
        check(host.memory == host.memory_swap, "swap escapes memory cap")?;
        let networks = inspected
            .network_settings
            .and_then(|settings| settings.networks)
            .unwrap_or_default();
        check(
            networks.len() == 1,
            "container is attached to more than one network",
        )?;
        for name in networks.keys() {
            let network = h
                .docker
                .inspect_network(name)
                .await?
                .ok_or_else(|| vm::failure("network missing"))?;
            check(!network.internal, "thread network is internal")?;
            check(
                !network
                    .options
                    .contains_key("com.docker.network.bridge.gateway_mode_ipv4"),
                "thread network overrides the default NAT gateway mode",
            )?;
            check(
                network
                    .options
                    .get("com.docker.network.bridge.name")
                    .is_some_and(|name| name.starts_with("hth-") && name.len() <= 15),
                "thread network lacks a host-guard bridge name",
            )?;
            check(
                !network.containers.contains_key("wrapt-egress"),
                "egress tier is on the thread network",
            )?;
            check(
                network
                    .containers
                    .values()
                    .any(|ip| matches!(ip, IpAddr::V4(_))),
                "network has no positive address control",
            )?;
        }
        let config = inspected.config.unwrap_or_default();
        let metadata = serde_json::to_string(&(config.env, config.labels))
            .map_err(|_| vm::failure("could not encode metadata"))?;
        check(
            !metadata.contains(marker),
            "runtime contents leaked into environment or labels",
        )?;
        let processes = h.probe(&machine, &["ps", "-e", "-o", "comm="]).await?;
        let names = String::from_utf8_lossy(&processes.stdout);
        check(
            processes.exit_code == 0
                && names
                    .lines()
                    .any(|name| matches!(name.trim(), "systemd" | "init")),
            "process positive control failed",
        )?;
        check(
            !names.lines().any(|name| name.trim() == "registry"),
            "thread sees a plane process",
        )
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn vm_plane_and_threads_reach_the_mac_only_on_allowed_ports() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = h.start_machine("guard").await?;
        let guard = h.host_guard_rules().await?;
        check(
            guard.exit_code == 0
                && String::from_utf8_lossy(&guard.stdout).contains("table inet wrapt_host_guard"),
            &format!(
                "VM host guard table is missing (exit {}): {}",
                guard.exit_code,
                String::from_utf8_lossy(&guard.stderr).trim()
            ),
        )?;

        let ports =
            std::env::var("WRAPT_THREADS_VM_HOST_PORTS").unwrap_or_else(|_| "8081,8091".into());
        let allowed: Vec<u16> = if ports.is_empty() {
            vec![]
        } else {
            ports
                .split(',')
                .map(|port| {
                    port.parse::<u16>()
                        .ok()
                        .filter(|port| *port > 0)
                        .ok_or_else(|| vm::failure("invalid WRAPT_THREADS_VM_HOST_PORTS"))
                })
                .collect::<Result<_, _>>()?
        };
        let listener = loop {
            let listener = TcpListener::bind("127.0.0.1:0").map_err(vm::io_error)?;
            if !allowed.contains(&listener.local_addr().map_err(vm::io_error)?.port()) {
                break listener;
            }
        };
        let addr = listener.local_addr().map_err(vm::io_error)?;
        let control = TcpStream::connect(addr).map_err(vm::io_error)?;
        listener.accept().map_err(vm::io_error)?;
        let port = addr.port().to_string();
        let tcp = |port: &str| {
            vec![
                "timeout".into(),
                "3".into(),
                "bash".into(),
                "-c".into(),
                "exec 3<>/dev/tcp/$1/$2".into(),
                "bash".into(),
                "192.168.5.2".into(),
                port.to_string(),
            ]
        };
        let thread_network = format!("container:{}", machine.id);
        for network in [
            "host",
            "container:workplace-mirror",
            thread_network.as_str(),
        ] {
            let args: Vec<String> = tcp(&port);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = h.network_namespace_probe(network, &args).await?;
            check(
                matches!(out.exit_code, 1 | 124),
                &format!("{network} reached a disallowed Mac listener or TCP probe failed to run"),
            )?;
        }
        let dns = h
            .network_namespace_probe(
                "container:workplace-mirror",
                &["getent", "hosts", "host.lima.internal"],
            )
            .await?;
        check(
            dns.exit_code == 0 && !dns.stdout.is_empty(),
            "Lima DNS failed in the plane namespace",
        )?;
        for port in allowed {
            let args: Vec<String> = tcp(&port.to_string());
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            for network in ["container:workplace-mirror", thread_network.as_str()] {
                let out = h.network_namespace_probe(network, &args).await?;
                check(
                    matches!(out.exit_code, 0 | 1),
                    &format!(
                        "{network}: allowed Mac port {port} is filtered or TCP probe failed to run"
                    ),
                )?;
            }
        }
        drop(control);
        drop(listener);
        Ok(())
    }
    .await;
    h.finish(outcome).await
}

/// F2-7: the plane's default route stays on `harness-plane-out` while thread
/// networks come and go (they are NAT bridges, so priority decides, not `--internal`).
#[tokio::test]
#[ignore = "needs the threads VM: see docs/dev-setup.md, Threads VM"]
async fn plane_default_route_stays_on_plane_out_across_thread_networks() -> Result<(), SandboxError>
{
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let plane = h
            .docker
            .engine()
            .inspect_network("harness-plane-out", None)
            .await
            .map_err(vm::engine_error)?;
        let gateway = plane
            .ipam
            .and_then(|ipam| ipam.config)
            .and_then(|config| config.into_iter().find_map(|c| c.gateway))
            .ok_or_else(|| vm::failure("harness-plane-out has no gateway"))?;
        let default_route = || async {
            // `docker exec workplace-mirror ip route show default`, through the
            // relay's own network namespace.
            let out = h
                .network_namespace_probe(
                    "container:workplace-mirror",
                    &["ip", "route", "show", "default"],
                )
                .await?;
            Ok::<_, SandboxError>(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let (first, first_ws) = h.start_machine("route-a").await?;
        let route = default_route().await?;
        check(
            route.contains(&format!("via {gateway} ")),
            &format!("relay default route is not via {gateway} after the first thread: {route}"),
        )?;
        let (_second, _second_ws) = h.start_machine("route-b").await?;
        h.suspend_machine(&first, &first_ws).await?;
        let route = default_route().await?;
        check(
            route.contains(&format!("via {gateway} ")),
            &format!(
                "relay default route is not via {gateway} after the first thread ended: {route}"
            ),
        )?;
        Ok(())
    }
    .await;
    h.finish(outcome).await
}
