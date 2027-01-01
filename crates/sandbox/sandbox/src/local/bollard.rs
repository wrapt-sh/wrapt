//! Unix-socket Docker Engine transport for the isolated threads VM.

use std::{collections::HashMap, net::IpAddr};

use ::bollard::{
    API_DEFAULT_VERSION, Docker,
    container::LogOutput,
    errors::Error,
    exec::{CreateExecOptions, StartExecResults},
    models::*,
    query_parameters::*,
};
use futures_util::{Stream, TryStreamExt};
use tokio::{io::AsyncWriteExt, sync::oneshot};

use super::{docker::*, guest::GuestOp};

#[derive(Clone)]
pub struct BollardDocker {
    docker: Docker,
}

fn socket_path(host: &str) -> Result<&str, DockerError> {
    let path = host.strip_prefix("unix://").unwrap_or(host);
    if !path.starts_with('/') || path.contains('\0') {
        return Err(DockerError::Other("not the threads VM: only the threads VM's forwarded socket is supported; use unix:///path from dev/threads-vm.sh docker-host".into()));
    }
    Ok(path)
}

/// Avoid Docker's response message: it can echo arguments, environment or guest
/// output. Operation and HTTP status are enough to diagnose transport failures.
fn engine_error(operation: &str, error: &Error) -> DockerError {
    match error {
        Error::DockerResponseServerError {
            status_code: 404, ..
        } => DockerError::NotFound,
        Error::DockerResponseServerError {
            status_code: 409, ..
        } if operation.starts_with("create ") => DockerError::NameConflict,
        Error::DockerResponseServerError {
            status_code: 409, ..
        } if operation == "remove volume" => DockerError::InUse,
        Error::DockerResponseServerError { status_code, .. } => {
            DockerError::Other(format!("{operation} failed (HTTP {status_code})"))
        }
        _ => DockerError::Unanswered(format!(
            "{operation} failed (Docker transport or response error)"
        )),
    }
}

fn optional<T>(result: Result<T, Error>, operation: &str) -> Result<Option<T>, DockerError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok(None),
        Err(error) => Err(engine_error(operation, &error)),
    }
}

fn filters(labels: &Labels) -> HashMap<String, Vec<String>> {
    if labels.is_empty() {
        return HashMap::new();
    }
    [(
        "label".into(),
        labels
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect(),
    )]
    .into()
}

fn ip(value: &str) -> Option<IpAddr> {
    value.split('/').next()?.parse().ok()
}

fn network_info(network: NetworkInspect) -> NetworkInfo {
    NetworkInfo {
        name: network.name.unwrap_or_default(),
        internal: network.internal.unwrap_or(false),
        options: network.options.unwrap_or_default().into_iter().collect(),
        labels: network.labels.unwrap_or_default().into_iter().collect(),
        containers: network
            .containers
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(id, endpoint)| {
                Some((
                    endpoint.name.unwrap_or(id),
                    ip(&endpoint.ipv4_address.unwrap_or_default())?,
                ))
            })
            .collect(),
    }
}

fn volume_info(volume: Volume) -> VolumeInfo {
    VolumeInfo {
        name: volume.name,
        labels: volume.labels.into_iter().collect(),
    }
}

fn container_info(container: ContainerInspectResponse) -> ContainerInfo {
    let state = container.state.unwrap_or_default();
    ContainerInfo {
        name: container
            .name
            .unwrap_or_default()
            .trim_start_matches('/')
            .into(),
        image_id: container.image.unwrap_or_default(),
        running: state.running.unwrap_or(false),
        created_at: container.created.and_then(|created| created.parse().ok()),
        labels: container
            .config
            .and_then(|config| config.labels)
            .unwrap_or_default()
            .into_iter()
            .collect(),
        mounts: container
            .mounts
            .unwrap_or_default()
            .into_iter()
            .map(|mount| {
                (
                    mount.name.or(mount.source).unwrap_or_default(),
                    mount.destination.unwrap_or_default(),
                    !mount.rw.unwrap_or(false),
                )
            })
            .collect(),
        networks: container
            .network_settings
            .and_then(|settings| settings.networks)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, endpoint)| {
                Some((name, ip(&endpoint.ip_address.unwrap_or_default())?))
            })
            .collect(),
        exit_code: state.exit_code,
    }
}

/// Pure mapping: this boundary cannot express a bind mount or a published port.
fn container_request(
    spec: &ContainerSpec,
) -> Result<(CreateContainerOptions, ContainerCreateBody), DockerError> {
    let options = CreateContainerOptionsBuilder::default()
        .name(&spec.name)
        .build();
    let body = ContainerCreateBody {
        image: Some(spec.image.clone()),
        hostname: spec.hostname.clone(),
        labels: Some(spec.labels.clone().into_iter().collect()),
        env: (!spec.env.is_empty()).then(|| spec.env.clone()),
        entrypoint: spec.entrypoint.clone(),
        cmd: spec.cmd.clone(),
        stop_timeout: spec.stop_timeout_secs.map(i64::from),
        host_config: Some(HostConfig {
            privileged: Some(spec.privileged),
            runtime: spec.runtime.clone(),
            cgroupns_mode: spec
                .cgroupns_private
                .then_some(HostConfigCgroupnsModeEnum::PRIVATE),
            tmpfs: Some(spec.tmpfs.clone().into_iter().collect()),
            mounts: Some(
                spec.mounts
                    .iter()
                    .map(|mount| Mount {
                        typ: Some(MountType::VOLUME),
                        source: Some(mount.volume.clone()),
                        target: Some(mount.target.clone()),
                        read_only: Some(mount.read_only),
                        ..Mount::default()
                    })
                    .collect(),
            ),
            network_mode: Some(match &spec.network {
                NetworkAttachment::Named(name) => name.clone(),
                NetworkAttachment::None => "none".into(),
            }),
            memory: spec.memory_bytes,
            memory_swap: spec.memory_bytes,
            nano_cpus: spec.nano_cpus,
            cap_add: Some(spec.cap_add.clone()),
            publish_all_ports: Some(false),
            auto_remove: Some(false),
            // Nothing of ours starts by itself when the computer does: a runner that starts again
            // after that relies on it (`runner::calls`).
            restart_policy: Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::NO),
                maximum_retry_count: None,
            }),
            ..HostConfig::default()
        }),
        ..ContainerCreateBody::default()
    };
    Ok((options, body))
}

async fn collect_output(
    stream: impl Stream<Item = Result<LogOutput, Error>>,
) -> Result<(Vec<u8>, Vec<u8>), DockerError> {
    futures_util::pin_mut!(stream);
    let (mut stdout, mut stderr) = (vec![], vec![]);
    while let Some(frame) = stream
        .try_next()
        .await
        .map_err(|error| engine_error("read output", &error))?
    {
        match frame {
            LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
            LogOutput::StdOut { message } | LogOutput::Console { message } => {
                stdout.extend_from_slice(&message);
            }
            LogOutput::StdIn { .. } => {}
        }
    }
    Ok((stdout, stderr))
}

impl BollardDocker {
    pub async fn connect(docker_host: &str) -> Result<Self, DockerError> {
        let path = socket_path(docker_host)?;
        let docker = Docker::connect_with_unix(path, 180, API_DEFAULT_VERSION)
            .map_err(|error| engine_error("connect", &error))?
            .negotiate_version()
            .await
            .map_err(|error| engine_error("negotiate API version", &error))?;
        Ok(Self { docker })
    }

    /// Direct Engine access is reserved for test probes such as image commits.
    pub fn engine(&self) -> &Docker {
        &self.docker
    }
}

#[async_trait::async_trait]
impl DockerOps for BollardDocker {
    async fn info(&self) -> Result<DaemonInfo, DockerError> {
        tracing::debug!(operation = "info");
        let info = self
            .docker
            .info()
            .await
            .map_err(|error| engine_error("info", &error))?;
        Ok(DaemonInfo {
            id: info.id.unwrap_or_default(),
            operating_system: info.operating_system.unwrap_or_default(),
            labels: info.labels.unwrap_or_default(),
            runtimes: info
                .runtimes
                .map(|runtimes| runtimes.into_keys().collect())
                .unwrap_or_default(),
            ncpu: info
                .ncpu
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| DockerError::Other("info missing a valid CPU count".into()))?,
            mem_total_bytes: info
                .mem_total
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| DockerError::Other("info missing valid memory".into()))?,
            server_version: info.server_version.unwrap_or_default(),
            system_time: info.system_time.unwrap_or_default(),
        })
    }

    async fn image_id(&self, reference: &str) -> Result<Option<String>, DockerError> {
        tracing::debug!(operation = "inspect image", resource = reference);
        Ok(
            optional(self.docker.inspect_image(reference).await, "inspect image")?
                .and_then(|image| image.id),
        )
    }

    async fn create_network(&self, spec: NetworkSpec) -> Result<(), DockerError> {
        tracing::debug!(operation = "create network", resource = spec.name);
        self.docker
            .create_network(NetworkCreateRequest {
                name: spec.name,
                driver: Some("bridge".into()),
                internal: Some(spec.internal),
                enable_ipv4: Some(true),
                enable_ipv6: Some(false),
                options: Some(spec.options.into_iter().collect()),
                labels: Some(spec.labels.into_iter().collect()),
                ..NetworkCreateRequest::default()
            })
            .await
            .map_err(|error| engine_error("create network", &error))?;
        Ok(())
    }

    async fn inspect_network(&self, name: &str) -> Result<Option<NetworkInfo>, DockerError> {
        tracing::debug!(operation = "inspect network", resource = name);
        Ok(optional(
            self.docker.inspect_network(name, None).await,
            "inspect network",
        )?
        .map(network_info))
    }

    async fn list_networks(&self, labels: &Labels) -> Result<Vec<NetworkInfo>, DockerError> {
        tracing::debug!(operation = "list networks");
        let networks = self
            .docker
            .list_networks(Some(
                ListNetworksOptionsBuilder::default()
                    .filters(&filters(labels))
                    .build(),
            ))
            .await
            .map_err(|error| engine_error("list networks", &error))?;
        let mut result = vec![];
        // List omits endpoint membership; inspect preserves the DockerOps contract.
        for network in networks {
            if let Some(name) = network.name
                && let Some(info) = self.inspect_network(&name).await?
            {
                result.push(info);
            }
        }
        Ok(result)
    }

    async fn connect_network(
        &self,
        network: &str,
        container: &str,
        aliases: &[String],
        gw_priority: Option<i64>,
    ) -> Result<(), DockerError> {
        tracing::debug!(operation = "connect network", resource = network, container);
        self.docker
            .connect_network(
                network,
                NetworkConnectRequest {
                    container: container.into(),
                    endpoint_config: Some(EndpointSettings {
                        aliases: Some(aliases.to_vec()),
                        gw_priority,
                        ..EndpointSettings::default()
                    }),
                },
            )
            .await
            .map_err(|error| engine_error("connect network", &error))
    }

    async fn disconnect_network(&self, network: &str, container: &str) -> Result<(), DockerError> {
        tracing::debug!(
            operation = "disconnect network",
            resource = network,
            container
        );
        self.docker
            .disconnect_network(
                network,
                NetworkDisconnectRequest {
                    container: container.into(),
                    force: Some(true),
                },
            )
            .await
            .map_err(|error| engine_error("disconnect network", &error))
    }

    async fn remove_network(&self, name: &str) -> Result<(), DockerError> {
        tracing::debug!(operation = "remove network", resource = name);
        self.docker
            .remove_network(name)
            .await
            .map_err(|error| engine_error("remove network", &error))
    }

    async fn create_volume(&self, name: &str, labels: &Labels) -> Result<(), DockerError> {
        tracing::debug!(operation = "create volume", resource = name);
        self.docker
            .create_volume(VolumeCreateRequest {
                name: Some(name.into()),
                labels: Some(labels.clone().into_iter().collect()),
                ..VolumeCreateRequest::default()
            })
            .await
            .map_err(|error| engine_error("create volume", &error))?;
        Ok(())
    }

    async fn inspect_volume(&self, name: &str) -> Result<Option<VolumeInfo>, DockerError> {
        tracing::debug!(operation = "inspect volume", resource = name);
        Ok(optional(self.docker.inspect_volume(name).await, "inspect volume")?.map(volume_info))
    }

    async fn list_volumes(&self, labels: &Labels) -> Result<Vec<VolumeInfo>, DockerError> {
        tracing::debug!(operation = "list volumes");
        Ok(self
            .docker
            .list_volumes(Some(
                ListVolumesOptionsBuilder::default()
                    .filters(&filters(labels))
                    .build(),
            ))
            .await
            .map_err(|error| engine_error("list volumes", &error))?
            .volumes
            .unwrap_or_default()
            .into_iter()
            .map(volume_info)
            .collect())
    }

    async fn remove_volume(&self, name: &str) -> Result<(), DockerError> {
        tracing::debug!(operation = "remove volume", resource = name);
        self.docker
            .remove_volume(
                name,
                Some(RemoveVolumeOptionsBuilder::default().force(false).build()),
            )
            .await
            .map_err(|error| engine_error("remove volume", &error))
    }

    async fn create_container(&self, spec: ContainerSpec) -> Result<(), DockerError> {
        tracing::debug!(operation = "create container", resource = spec.name);
        let (options, body) = container_request(&spec)?;
        self.docker
            .create_container(Some(options), body)
            .await
            .map_err(|error| engine_error("create container", &error))?;
        Ok(())
    }

    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, DockerError> {
        tracing::debug!(operation = "inspect container", resource = name);
        Ok(optional(
            self.docker.inspect_container(name, None).await,
            "inspect container",
        )?
        .map(container_info))
    }

    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, DockerError> {
        tracing::debug!(operation = "list containers");
        let containers = self
            .docker
            .list_containers(Some(
                ListContainersOptionsBuilder::default()
                    .all(true)
                    .filters(&filters(labels))
                    .build(),
            ))
            .await
            .map_err(|error| engine_error("list containers", &error))?;
        let mut result = vec![];
        for container in containers {
            if let Some(id) = container.id
                && let Some(info) = self.inspect_container(&id).await?
            {
                result.push(info);
            }
        }
        Ok(result)
    }

    async fn start_container(&self, name: &str) -> Result<(), DockerError> {
        tracing::debug!(operation = "start container", resource = name);
        self.docker
            .start_container(name, None)
            .await
            .map_err(|error| engine_error("start container", &error))
    }

    async fn stop_container(&self, name: &str, timeout_secs: u32) -> Result<(), DockerError> {
        tracing::debug!(operation = "stop container", resource = name);
        self.docker
            .stop_container(
                name,
                Some(
                    StopContainerOptionsBuilder::default()
                        .t(i32::try_from(timeout_secs).map_err(|_| {
                            DockerError::Other("stop timeout exceeds Docker's range".into())
                        })?)
                        .build(),
                ),
            )
            .await
            .map_err(|error| engine_error("stop container", &error))
    }

    async fn remove_container(&self, name: &str, force: bool) -> Result<(), DockerError> {
        tracing::debug!(operation = "remove container", resource = name);
        self.docker
            .remove_container(
                name,
                Some(
                    // `v` removes only anonymous volumes (none in the run contract),
                    // never the named workspace volume, so nothing leaks onto the VM disk.
                    RemoveContainerOptionsBuilder::default()
                        .force(force)
                        .v(true)
                        .build(),
                ),
            )
            .await
            .map_err(|error| engine_error("remove container", &error))
    }

    async fn wait_container(&self, name: &str) -> Result<i64, DockerError> {
        tracing::debug!(operation = "wait container", resource = name);
        let stream = self.docker.wait_container(
            name,
            Some(
                WaitContainerOptionsBuilder::default()
                    .condition("not-running")
                    .build(),
            ),
        );
        futures_util::pin_mut!(stream);
        match stream.try_next().await {
            Ok(Some(response)) => Ok(response.status_code),
            // Bollard treats nonzero process exits as stream errors. DockerOps
            // returns the exit status so the caller can still retrieve logs.
            Err(Error::DockerContainerWaitError { code, .. }) => Ok(code),
            Err(error) => Err(engine_error("wait container", &error)),
            Ok(None) => Err(DockerError::Other(
                "wait container ended without an exit status".into(),
            )),
        }
    }

    async fn container_output(&self, name: &str) -> Result<(Vec<u8>, Vec<u8>), DockerError> {
        tracing::debug!(operation = "container logs", resource = name);
        collect_output(
            self.docker.logs(
                name,
                Some(
                    LogsOptionsBuilder::default()
                        .stdout(true)
                        .stderr(true)
                        .follow(false)
                        .build(),
                ),
            ),
        )
        .await
    }

    async fn exec(
        &self,
        container: &str,
        op: &GuestOp,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, DockerError> {
        tracing::debug!(operation = "exec", resource = container);
        let exec = self
            .docker
            .create_exec(
                container,
                CreateExecOptions {
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(false),
                    user: Some("root".into()),
                    cmd: Some(op.argv()),
                    ..CreateExecOptions::default()
                },
            )
            .await
            .map_err(|error| engine_error("create exec", &error))?;
        let StartExecResults::Attached { output, mut input } = self
            .docker
            .start_exec(&exec.id, None)
            .await
            .map_err(|error| engine_error("start exec", &error))?
        else {
            return Err(DockerError::Unanswered("exec unexpectedly detached".into()));
        };
        let send = async {
            input
                .write_all(stdin.unwrap_or_default())
                .await
                .map_err(|_| DockerError::Unanswered("exec stdin write failed".into()))?;
            input
                .shutdown()
                .await
                .map_err(|_| DockerError::Unanswered("exec stdin shutdown failed".into()))
        };
        // Drain output while writing: large streams cannot deadlock the socket.
        let ((), (stdout, stderr)) = tokio::try_join!(send, collect_output(output))?;
        let inspected = self
            .docker
            .inspect_exec(&exec.id)
            .await
            .map_err(|error| engine_error("inspect exec", &error))?;
        let exit_code = inspected
            .exit_code
            .ok_or_else(|| DockerError::Unanswered("exec ended without an exit status".into()))?;
        Ok(ExecOutput {
            exit_code,
            stdout,
            stderr,
        })
    }

    async fn exec_stream(&self, container: &str, op: &GuestOp) -> Result<ExecStream, DockerError> {
        tracing::debug!(operation = "streaming exec", resource = container);
        let exec = self
            .docker
            .create_exec(
                container,
                CreateExecOptions {
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(false),
                    user: Some("root".into()),
                    cmd: Some(op.argv()),
                    ..CreateExecOptions::default()
                },
            )
            .await
            .map_err(|error| engine_error("create streaming exec", &error))?;
        let StartExecResults::Attached { output, input } = self
            .docker
            .start_exec(&exec.id, None)
            .await
            .map_err(|error| engine_error("start streaming exec", &error))?
        else {
            return Err(DockerError::Other(
                "streaming exec unexpectedly detached".into(),
            ));
        };
        let (exit_tx, exit) = oneshot::channel();
        let docker = self.docker.clone();
        let stdout = futures_util::stream::unfold(
            Some((output, docker, exec.id, exit_tx)),
            |state| async move {
                let (mut output, docker, id, exit_tx) = state?;
                loop {
                    match output.try_next().await {
                        Ok(Some(
                            LogOutput::StdOut { message } | LogOutput::Console { message },
                        )) => {
                            return Some((
                                Ok(message.to_vec()),
                                Some((output, docker, id, exit_tx)),
                            ));
                        }
                        // Stderr can contain credentials. Drain and discard every byte;
                        // even a bounded tail must never reach logs or errors.
                        Ok(Some(LogOutput::StdErr { .. } | LogOutput::StdIn { .. })) => {}
                        Ok(None) => {
                            let result = docker
                                .inspect_exec(&id)
                                .await
                                .map_err(|error| engine_error("inspect streaming exec", &error))
                                .and_then(|inspected| {
                                    inspected.exit_code.ok_or_else(|| {
                                        DockerError::Other(
                                            "streaming exec ended without an exit status".into(),
                                        )
                                    })
                                });
                            let error = result.as_ref().err().cloned();
                            let _ = exit_tx.send(result);
                            return error.map(|error| (Err(error), None));
                        }
                        Err(error) => {
                            let error = engine_error("read streaming exec", &error);
                            let _ = exit_tx.send(Err(error.clone()));
                            return Some((Err(error), None));
                        }
                    }
                }
            },
        );
        Ok(ExecStream {
            stdin: input,
            stdout: Box::pin(stdout),
            exit,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::local::docker::{ContainerSpec, NetworkAttachment, VolumeMount};
    use crate::local::{guest::HelperOp, spec};
    use bollard::models::{HostConfigCgroupnsModeEnum, MountType, RestartPolicyNameEnum};

    #[test]
    fn docker_host_accepts_only_absolute_unix_sockets() {
        for host in ["unix:///tmp/threads.sock", "/tmp/threads.sock"] {
            assert_eq!(socket_path(host).unwrap(), "/tmp/threads.sock");
        }
        for host in [
            "",
            "relative.sock",
            "unix://relative.sock",
            "unix://",
            "tcp://127.0.0.1:2375",
            "ssh://threads.example",
            "npipe:////./pipe/docker_engine",
            "http://localhost",
            "unix:///tmp/a\0b",
        ] {
            assert!(
                socket_path(host)
                    .unwrap_err()
                    .to_string()
                    .contains("only the threads VM's forwarded socket is supported")
            );
        }
    }

    #[test]
    fn container_creation_time_comes_from_docker_inspect() {
        let created = "2099-01-01T01:00:00.123456789+01:00";
        let info = container_info(ContainerInspectResponse {
            created: Some(created.into()),
            ..ContainerInspectResponse::default()
        });
        assert_eq!(
            info.created_at,
            Some("2099-01-01T00:00:00.123456789Z".parse().unwrap())
        );
        for created in [None, Some("invalid".into())] {
            assert_eq!(
                container_info(ContainerInspectResponse {
                    created,
                    ..ContainerInspectResponse::default()
                })
                .created_at,
                None
            );
        }
    }

    fn spec() -> ContainerSpec {
        ContainerSpec {
            name: "harness-m-demo".into(),
            image: "sha256:fictional".into(),
            hostname: Some("th-42".into()),
            labels: [("harness.managed".into(), "true".into())].into(),
            privileged: true,
            runtime: None,
            cgroupns_private: true,
            tmpfs: [("/run".into(), "".into()), ("/run/lock".into(), "".into())].into(),
            mounts: vec![VolumeMount {
                volume: "harness-ws-demo".into(),
                target: "/data".into(),
                read_only: false,
            }],
            network: NetworkAttachment::Named("harness-net-demo".into()),
            memory_bytes: Some(6 * 1024 * 1024 * 1024),
            memory_swap_bytes: Some(6 * 1024 * 1024 * 1024),
            nano_cpus: Some(4_000_000_000),
            cap_add: vec![],
            entrypoint: None,
            cmd: None,
            stop_timeout_secs: Some(30),
            env: vec![],
        }
    }

    #[test]
    fn container_request_preserves_run_contract_field_by_field() {
        let spec = spec();
        let (options, body) = container_request(&spec).unwrap();
        assert_eq!(options.name.as_deref(), Some(spec.name.as_str()));
        assert_eq!(body.image, Some(spec.image.clone()));
        assert_eq!(body.hostname, spec.hostname);
        assert_eq!(
            body.labels.unwrap().into_iter().collect::<Labels>(),
            spec.labels
        );
        assert_eq!(body.env, None); // Inherit the image's environment.
        assert_eq!(body.entrypoint, None);
        assert_eq!(body.cmd, None);
        assert_eq!(body.stop_timeout, Some(30));
        assert_eq!(body.stop_signal, None);
        let host = body.host_config.unwrap();
        assert_eq!(host.privileged, Some(true));
        assert_eq!(
            host.cgroupns_mode,
            Some(HostConfigCgroupnsModeEnum::PRIVATE)
        );
        assert_eq!(
            host.tmpfs.unwrap().into_iter().collect::<Labels>(),
            spec.tmpfs
        );
        let mounts = host.mounts.unwrap();
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].typ, Some(MountType::VOLUME));
        assert_eq!(mounts[0].source.as_deref(), Some("harness-ws-demo"));
        assert_eq!(mounts[0].target.as_deref(), Some("/data"));
        assert_eq!(mounts[0].read_only, Some(false));
        assert_eq!(mounts[0].bind_options, None);
        assert_eq!(host.binds, None);
        assert_eq!(host.port_bindings, None);
        assert_eq!(host.publish_all_ports, Some(false));
        assert_eq!(host.auto_remove, Some(false));
        assert_eq!(host.extra_hosts, None);
        assert_eq!(host.pid_mode, None);
        assert_eq!(host.ipc_mode, None);
        assert_eq!(host.network_mode.as_deref(), Some("harness-net-demo"));
        assert_eq!(host.memory, spec.memory_bytes);
        assert_eq!(host.memory_swap, host.memory);
        assert_eq!(host.nano_cpus, spec.nano_cpus);
        assert_eq!(host.cap_add, Some(vec![]));
        assert_eq!(
            host.restart_policy.unwrap().name,
            Some(RestartPolicyNameEnum::NO)
        );
        assert_eq!(body.exposed_ports, None);
        assert_eq!(body.networking_config, None);
    }

    /// What a runner says about its former process after a restart of the computer rests on this
    /// (`runner::calls`): no thread and no helper of before works again before the runner starts it.
    #[test]
    fn neither_a_machine_nor_a_helper_starts_by_itself_after_a_restart_of_the_computer() {
        let helper = spec::helper_container(
            "harness-helper-demo".into(),
            "sha256:fictional".into(),
            &HelperOp::RestoreSnapshotToWorkspace {
                token: "demo".into(),
                from: "harness-snap-demo".into(),
            },
            spec().mounts,
        );
        // `spec()` has the fields of `spec::machine_container`; the policy is not one of them, so
        // no spec can ask for another.
        for container in [spec(), helper] {
            let (_, body) = container_request(&container).unwrap();
            let policy = body.host_config.unwrap().restart_policy.unwrap();
            assert_eq!(
                policy.name,
                Some(RestartPolicyNameEnum::NO),
                "{container:?}"
            );
            assert_eq!(policy.maximum_retry_count, None);
        }
    }

    #[test]
    fn container_request_maps_the_runtime_and_defaults_to_none() {
        let mut spec = spec();
        let (_, body) = container_request(&spec).unwrap();
        assert_eq!(body.host_config.unwrap().runtime, None);
        spec.privileged = false;
        spec.runtime = Some("sysbox-runc".into());
        let (_, body) = container_request(&spec).unwrap();
        let host = body.host_config.unwrap();
        assert_eq!(host.runtime.as_deref(), Some("sysbox-runc"));
        assert_eq!(host.privileged, Some(false));
    }

    #[test]
    fn helper_request_uses_no_network_and_only_volume_mounts() {
        let mut spec = spec();
        spec.privileged = false;
        spec.cgroupns_private = false;
        spec.network = NetworkAttachment::None;
        spec.entrypoint = Some(vec!["sh".into()]);
        spec.cmd = Some(vec!["-c".into(), "true".into()]);
        spec.env = vec!["FICTIONAL=value".into()];
        spec.mounts[0].read_only = true;
        spec.cap_add = vec!["SYS_ADMIN".into()];
        let (_, body) = container_request(&spec).unwrap();
        assert_eq!(body.env, Some(spec.env));
        assert_eq!(body.entrypoint, spec.entrypoint);
        assert_eq!(body.cmd, spec.cmd);
        let host = body.host_config.unwrap();
        assert_eq!(host.network_mode.as_deref(), Some("none"));
        assert_eq!(host.privileged, Some(false));
        assert_eq!(host.cap_add, Some(spec.cap_add));
        assert_eq!(host.mounts.unwrap()[0].read_only, Some(true));
        assert_eq!(host.binds, None);
    }

    #[test]
    fn engine_error_mapping_is_operation_specific_and_redacts_messages() {
        fn error(code: u16) -> bollard::errors::Error {
            bollard::errors::Error::DockerResponseServerError {
                status_code: code,
                message: "fictional-secret".into(),
            }
        }
        assert_eq!(engine_error("inspect", &error(404)), DockerError::NotFound);
        assert_eq!(
            engine_error("create container", &error(409)),
            DockerError::NameConflict
        );
        assert_eq!(
            engine_error("create network", &error(409)),
            DockerError::NameConflict
        );
        assert_eq!(
            engine_error("remove volume", &error(409)),
            DockerError::InUse
        );
        let other = engine_error("exec", &error(500));
        assert!(!other.to_string().contains("fictional-secret"));
    }
}
