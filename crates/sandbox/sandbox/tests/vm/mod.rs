//! Real Engine test probes. No Docker CLI, owner tag mutation or silent skips.

mod scope;

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bollard::{
    container::LogOutput,
    exec::{CreateExecOptions, StartExecOptions, StartExecResults},
    models::{ContainerConfig, ContainerCreateBody},
    query_parameters::{
        CommitContainerOptionsBuilder, CreateContainerOptionsBuilder, RemoveImageOptionsBuilder,
        TagImageOptionsBuilder,
    },
};
use futures_util::TryStreamExt;
use tokio::{io::AsyncWriteExt, sync::Mutex};
use wrapt_sandbox::{
    cli::parse_plane,
    local::{
        BollardDocker, LocalConfig, LocalProvider,
        docker::*,
        guest::{GuestOp, HelperOp},
        spec,
    },
    provider::*,
    testing::{
        contract::{ContractWrapt, FileTree},
        fake_docker::decode_file_listing,
    },
};

use scope::RunDocker;

pub fn failure(message: &str) -> SandboxError {
    SandboxError::Backend(message.into())
}
pub fn io_error(_: std::io::Error) -> SandboxError {
    failure("VM test host I/O failed")
}
pub fn engine_error(_: bollard::errors::Error) -> SandboxError {
    failure("VM test Engine operation failed (output redacted)")
}
pub fn check(condition: bool, message: &str) -> Result<(), SandboxError> {
    if condition {
        Ok(())
    } else {
        Err(failure(message))
    }
}

pub struct VmWrapt {
    pub docker: BollardDocker,
    pub config: LocalConfig,
    provider: LocalProvider<RunDocker>,
    scoped: RunDocker,
    run: String,
    sequence: AtomicU64,
    published: Mutex<Vec<String>>,
}

impl VmWrapt {
    pub async fn connect() -> Result<Self, SandboxError> {
        const RUN: &str = "WRAPT_THREADS_VM_DOCKER_HOST=$(dev/threads-vm.sh docker-host) WRAPT_THREADS_VM_IMAGE_REPOSITORY=wrapt-thread-standin cargo nextest run -p wrapt-sandbox --all-features --run-ignored only -E 'not test(/^(vm_image|vm_agents)::/)'";
        let host = std::env::var("WRAPT_THREADS_VM_DOCKER_HOST")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| panic!("WRAPT_THREADS_VM_DOCKER_HOST is required; run:\n{RUN}"));
        let source = std::env::var("WRAPT_THREADS_VM_IMAGE_REPOSITORY").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| panic!("WRAPT_THREADS_VM_IMAGE_REPOSITORY is required; run:\ndev/threads-vm.sh build-standin\n{RUN}"));
        let plane = parse_plane(
            &std::env::var("WRAPT_THREADS_VM_PLANE").unwrap_or_else(|_| "workplace-mirror".into()),
        )
        .map_err(SandboxError::InvalidRequest)?;
        let run = format!(
            "g3-{:x}-{:016x}",
            std::process::id(),
            RandomState::new().hash_one(std::process::id())
        );
        let config = LocalConfig {
            image_repository: format!("wrapt-sandbox-test-{run}"),
            plane,
            thread_cpu_cap: Some(1),
            thread_memory_cap_mib: 1024,
            ..LocalConfig::default()
        };
        let docker = BollardDocker::connect(&host).await?;
        let scoped = RunDocker {
            docker: docker.clone(),
            run: run.clone(),
        };
        // Same D8 constructor as the CLI; identity is checked before mutations.
        let provider = LocalProvider::connect(config.clone(), scoped.clone()).await?;
        let wrapt = Self {
            docker,
            config,
            provider,
            scoped,
            run,
            sequence: AtomicU64::new(0),
            published: Mutex::new(vec![]),
        };
        let tags = async {
            let stable = wrapt
                .docker
                .image_id(&format!("{source}:stable"))
                .await?
                .ok_or_else(|| {
                    SandboxError::ImageMissing(format!(
                        "{source}:stable; run dev/threads-vm.sh build-standin or build-image"
                    ))
                })?;
            let canary = wrapt
                .docker
                .image_id(&format!("{source}:canary"))
                .await?
                .ok_or_else(|| {
                    SandboxError::ImageMissing(format!(
                        "{source}:canary; run dev/threads-vm.sh build-standin or build-image"
                    ))
                })?;
            for (channel, image) in [("stable", stable), ("canary", canary)] {
                wrapt
                    .docker
                    .engine()
                    .tag_image(
                        &image,
                        Some(
                            TagImageOptionsBuilder::default()
                                .repo(&wrapt.config.image_repository)
                                .tag(channel)
                                .build(),
                        ),
                    )
                    .await
                    .map_err(engine_error)?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = tags {
            let _ = wrapt.cleanup().await;
            return Err(error);
        }
        Ok(wrapt)
    }

    fn unique(&self, label: &str) -> String {
        let label: String = label
            .chars()
            .filter(char::is_ascii_lowercase)
            .take(12)
            .collect();
        format!(
            "{}-{label}-{:x}",
            self.run,
            self.sequence.fetch_add(1, Ordering::Relaxed)
        )
    }

    fn owns(&self, labels: &Labels) -> bool {
        labels.get("harness.test-run") == Some(&self.run)
            || labels
                .get("harness.token")
                .is_some_and(|token| token.starts_with(&format!("{}-", self.run)))
            || ["harness.workspace", "harness.snapshot"].iter().any(|key| {
                labels.get(*key).is_some_and(|id| {
                    id.starts_with(&format!("harness-ws-{}-", self.run))
                        || id.starts_with(&format!("harness-snap-{}-", self.run))
                })
            })
    }

    /// Image and containment cases use the unwrapped production provider.
    /// Its test-only capacity leaves room for concurrent cases and owner threads.
    pub async fn local_provider(&self) -> Result<LocalProvider<BollardDocker>, SandboxError> {
        LocalProvider::connect(
            LocalConfig {
                max_running: 1024,
                ..self.config.clone()
            },
            self.docker.clone(),
        )
        .await
    }

    pub async fn start_machine(&self, label: &str) -> Result<(Machine, Workspace), SandboxError> {
        let provider = self.local_provider().await?;
        let machine = provider
            .claim(&ClaimRequest {
                token: self.unique_token(label),
                sandbox: self.unique_sandbox(label),
                launch: LaunchSettings {
                    size: Size::TwoX8,
                    channel: ImageChannel::Stable,
                    thread: Some("TH-91".parse()?),
                },
                zone: None,
            })
            .await?;
        let workspace = provider
            .create_workspace(&WorkspaceRequest {
                token: self.unique_token("ws"),
                sandbox: machine.sandbox.clone(),
                size_gb: 60,
                zone: machine.zone.clone(),
                launch: machine.launch.clone(),
                from: None,
            })
            .await?;
        Ok((provider.attach(&machine, &workspace.id).await?, workspace))
    }

    pub async fn suspend_machine(
        &self,
        machine: &Machine,
        workspace: &Workspace,
    ) -> Result<(), SandboxError> {
        let provider = self.local_provider().await?;
        provider.detach(machine, &workspace.id).await?;
        provider.terminate(machine).await
    }

    pub async fn resume_workspace(&self, workspace: &Workspace) -> Result<Machine, SandboxError> {
        let provider = self.local_provider().await?;
        let machine = provider
            .claim(&ClaimRequest {
                token: self.unique_token("resume"),
                sandbox: workspace.sandbox.clone(),
                launch: workspace.launch.clone(),
                zone: Some(workspace.zone.clone()),
            })
            .await?;
        provider.attach(&machine, &workspace.id).await
    }

    async fn raw_exec(
        &self,
        container: &str,
        argv: Vec<String>,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, SandboxError> {
        self.raw_exec_options(
            container,
            CreateExecOptions {
                user: Some("root".into()),
                cmd: Some(argv),
                ..CreateExecOptions::default()
            },
            stdin,
        )
        .await
    }

    async fn raw_exec_options(
        &self,
        container: &str,
        options: CreateExecOptions<String>,
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, SandboxError> {
        let engine = self.docker.engine();
        let exec = engine
            .create_exec(
                container,
                CreateExecOptions {
                    attach_stdin: Some(true),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    tty: Some(false),
                    ..options
                },
            )
            .await
            .map_err(engine_error)?;
        let StartExecResults::Attached {
            mut output,
            mut input,
        } = engine
            .start_exec(&exec.id, None)
            .await
            .map_err(engine_error)?
        else {
            return Err(failure("probe detached unexpectedly"));
        };
        let send = async {
            input
                .write_all(stdin.unwrap_or_default())
                .await
                .map_err(io_error)?;
            input.shutdown().await.map_err(io_error)
        };
        let receive = async {
            let (mut stdout, mut stderr) = (vec![], vec![]);
            while let Some(frame) = output.try_next().await.map_err(engine_error)? {
                match frame {
                    LogOutput::StdOut { message } | LogOutput::Console { message } => {
                        stdout.extend_from_slice(&message);
                    }
                    LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                    LogOutput::StdIn { .. } => {}
                }
            }
            Ok::<_, SandboxError>((stdout, stderr))
        };
        let ((), (stdout, stderr)) = tokio::try_join!(send, receive)?;
        let exit_code = engine
            .inspect_exec(&exec.id)
            .await
            .map_err(engine_error)?
            .exit_code
            .ok_or_else(|| failure("probe ended without exit status"))?;
        Ok(ExecOutput {
            exit_code,
            stdout,
            stderr,
        })
    }

    pub async fn probe(
        &self,
        machine: &Machine,
        argv: &[&str],
    ) -> Result<ExecOutput, SandboxError> {
        self.raw_exec(
            machine.id.as_str(),
            argv.iter().map(|arg| (*arg).into()).collect(),
            None,
        )
        .await
    }

    /// AG1 u-41's agent invocation: dev, /data/workspace, HOME=/data/home,
    /// with the applied agent environment exported before executing argv.
    pub async fn dev_probe(
        &self,
        machine: &Machine,
        argv: &[&str],
    ) -> Result<ExecOutput, SandboxError> {
        self.dev_probe_env(machine, &[], argv).await
    }

    /// Extra variables belong only to this exec, never the container or agent.env.
    pub async fn dev_probe_env(
        &self,
        machine: &Machine,
        environment: &[&str],
        argv: &[&str],
    ) -> Result<ExecOutput, SandboxError> {
        let mut cmd = vec![
            "bash".into(),
            "-c".into(),
            "set -e; set -a; . /etc/wrapt/agent.env; set +a; exec \"$@\"".into(),
            "bash".into(),
        ];
        cmd.extend(argv.iter().map(|arg| (*arg).into()));
        self.raw_exec_options(
            machine.id.as_str(),
            CreateExecOptions {
                user: Some("dev".into()),
                working_dir: Some("/data/workspace".into()),
                env: Some(
                    std::iter::once("HOME=/data/home".to_owned())
                        .chain(environment.iter().map(|value| (*value).to_owned()))
                        .collect(),
                ),
                cmd: Some(cmd),
                ..CreateExecOptions::default()
            },
            None,
        )
        .await
    }

    /// Read the VM's guard using its own nft binary, including for stand-in images.
    pub async fn host_guard_rules(&self) -> Result<ExecOutput, SandboxError> {
        self.namespace_probe(
            "host",
            &[
                "nsenter",
                "--target",
                "1",
                "--mount",
                "--root",
                "--",
                "/usr/sbin/nft",
                "list",
                "table",
                "inet",
                "wrapt_host_guard",
            ],
            true,
        )
        .await
    }

    /// A short-lived stand-in process in a VM, plane or thread network namespace.
    /// The run label makes even a failed probe eligible for scoped cleanup.
    pub async fn network_namespace_probe(
        &self,
        network_mode: &str,
        argv: &[&str],
    ) -> Result<ExecOutput, SandboxError> {
        self.namespace_probe(network_mode, argv, false).await
    }

    async fn namespace_probe(
        &self,
        network_mode: &str,
        argv: &[&str],
        vm_host_access: bool,
    ) -> Result<ExecOutput, SandboxError> {
        let name = format!("wrapt-probe-{}", self.unique("network"));
        let mut cmd = vec!["-c".into(), "exec \"$@\"".into(), "bash".into()];
        cmd.extend(argv.iter().map(|arg| (*arg).into()));
        self.docker
            .engine()
            .create_container(
                Some(CreateContainerOptionsBuilder::default().name(&name).build()),
                ContainerCreateBody {
                    image: Some(format!("{}:stable", self.config.image_repository)),
                    entrypoint: Some(vec!["bash".into()]),
                    cmd: Some(cmd),
                    labels: Some(
                        [
                            ("harness.test-run".into(), self.run.clone()),
                            ("harness.managed".into(), "true".into()),
                            ("harness.kind".into(), "helper".into()),
                        ]
                        .into(),
                    ),
                    host_config: Some(bollard::models::HostConfig {
                        network_mode: Some(network_mode.into()),
                        // Only the explicit guard query needs the VM's mount and
                        // PID namespaces; ordinary TCP probes retain default caps.
                        // Opening /proc/1/ns/mnt needs SYS_PTRACE (PID 1 holds caps
                        // the container lacks) and no docker-default AppArmor profile,
                        // which denies ptrace reads of unconfined peers.
                        pid_mode: vm_host_access.then(|| "host".into()),
                        cap_add: vm_host_access.then(|| {
                            vec!["SYS_ADMIN".into(), "NET_ADMIN".into(), "SYS_PTRACE".into()]
                        }),
                        security_opt: vm_host_access.then(|| vec!["apparmor=unconfined".into()]),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await
            .map_err(engine_error)?;
        let outcome: Result<ExecOutput, SandboxError> = async {
            self.docker.start_container(&name).await?;
            let exit_code = self.docker.wait_container(&name).await?;
            let (stdout, stderr) = self.docker.container_output(&name).await?;
            Ok(ExecOutput {
                exit_code,
                stdout,
                stderr,
            })
        }
        .await;
        let cleanup = self.docker.remove_container(&name, true).await;
        let output = outcome?;
        cleanup?;
        Ok(output)
    }

    pub async fn detached_probe(
        &self,
        machine: &Machine,
        argv: &[&str],
    ) -> Result<(), SandboxError> {
        let exec = self
            .docker
            .engine()
            .create_exec(
                machine.id.as_str(),
                CreateExecOptions {
                    user: Some("root"),
                    cmd: Some(argv.to_vec()),
                    ..CreateExecOptions::default()
                },
            )
            .await
            .map_err(engine_error)?;
        let result = self
            .docker
            .engine()
            .start_exec(
                &exec.id,
                Some(StartExecOptions {
                    detach: true,
                    ..StartExecOptions::default()
                }),
            )
            .await
            .map_err(engine_error)?;
        check(
            matches!(result, StartExecResults::Detached),
            "listener did not detach",
        )
    }

    pub async fn wait_tcp(
        &self,
        machine: &Machine,
        host: &str,
        port: &str,
    ) -> Result<(), SandboxError> {
        for _ in 0..30 {
            if self
                .probe(
                    machine,
                    &[
                        "timeout",
                        "2",
                        "bash",
                        "-c",
                        "exec 3<>/dev/tcp/$1/$2",
                        "bash",
                        host,
                        port,
                    ],
                )
                .await?
                .exit_code
                == 0
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(failure(
            "TCP listener positive control did not become ready",
        ))
    }

    pub async fn mirror_positive_control(&self, machine: &Machine) -> Result<(), SandboxError> {
        check(
            self.config
                .plane
                .iter()
                .any(|p| p.name == "workplace-mirror"),
            "containment requires workplace-mirror; run dev/threads-vm.sh plane-up and set WRAPT_THREADS_VM_PLANE=workplace-mirror",
        )?;
        self.wait_tcp(machine, &format!("mirror.{}", self.config.domain), "5000")
            .await
    }

    pub async fn finish(&self, outcome: Result<(), SandboxError>) -> Result<(), SandboxError> {
        let cleanup = self.cleanup().await;
        outcome.and(cleanup)
    }

    async fn read(&self, machine: &Machine, path: String) -> Result<Option<Vec<u8>>, SandboxError> {
        let result = self
            .docker
            .exec(machine.id.as_str(), &GuestOp::ReadFile { path }, None)
            .await?;
        Ok((result.exit_code == 0).then_some(result.stdout))
    }

    async fn files(&self, volume: &str, snapshot: bool) -> Result<FileTree, SandboxError> {
        if !snapshot {
            let references = self
                .docker
                .list_containers(&[("harness.workspace".into(), volume.into())].into())
                .await?;
            if let Some(machine) = references.iter().find(|container| {
                container.running
                    && container.labels.get("harness.kind").map(String::as_str) == Some("machine")
            }) {
                let out = self
                    .raw_exec(
                        &machine.name,
                        HelperOp::ListFiles {
                            root: "/data".into(),
                        }
                        .argv(),
                        None,
                    )
                    .await?;
                check(out.exit_code == 0, "workspace file probe failed")?;
                return decode_file_listing(&out.stdout);
            }
            check(
                references.is_empty(),
                "workspace still referenced by a stopped container or helper",
            )?;
        }
        let name = format!("wrapt-probe-{}", self.unique("files"));
        let image = self
            .docker
            .image_id(&format!("{}:stable", self.config.image_repository))
            .await?
            .ok_or_else(|| failure("probe image missing"))?;
        let root = if snapshot { "/snap/data" } else { "/ws" };
        let spec = spec::helper_container(
            name.clone(),
            image,
            &HelperOp::ListFiles { root: root.into() },
            vec![VolumeMount {
                volume: volume.into(),
                target: if snapshot { "/snap" } else { "/ws" }.into(),
                read_only: true,
            }],
        );
        self.scoped.create_container(spec).await?;
        let outcome = async {
            self.docker.start_container(&name).await?;
            check(
                self.docker.wait_container(&name).await? == 0,
                "file listing helper failed",
            )?;
            let (stdout, _) = self.docker.container_output(&name).await?;
            decode_file_listing(&stdout)
        }
        .await;
        let cleanup = self
            .docker
            .remove_container(&name, true)
            .await
            .map_err(SandboxError::from);
        match outcome {
            Ok(files) => {
                cleanup?;
                Ok(files)
            }
            Err(error) => {
                let _ = cleanup;
                Err(error)
            }
        }
    }
}

#[async_trait::async_trait]
impl ContractWrapt for VmWrapt {
    fn provider(&self) -> &dyn SandboxProvider {
        &self.provider
    }
    async fn fresh_provider(&self) -> Result<Arc<dyn SandboxProvider>, SandboxError> {
        Ok(Arc::new(
            LocalProvider::connect(self.config.clone(), self.scoped.clone()).await?,
        ))
    }
    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        let reference = format!("{}:{channel}", self.config.image_repository);
        let image = self
            .docker
            .image_id(&reference)
            .await?
            .ok_or_else(|| failure("test channel image missing"))?;
        let name = format!("wrapt-publish-{}", self.unique("image"));
        let labels = [
            ("harness.test-run".into(), self.run.clone()),
            ("harness.managed".into(), "true".into()),
            ("harness.kind".into(), "helper".into()),
        ]
        .into();
        self.docker
            .engine()
            .create_container(
                Some(CreateContainerOptionsBuilder::default().name(&name).build()),
                ContainerCreateBody {
                    image: Some(image),
                    labels: Some(labels),
                    host_config: Some(bollard::models::HostConfig {
                        network_mode: Some("none".into()),
                        ..Default::default()
                    }),
                    ..ContainerCreateBody::default()
                },
            )
            .await
            .map_err(engine_error)?;
        let changed = format!("LABEL wrapt.test-image={}", self.unique("published"));
        let outcome = self
            .docker
            .engine()
            .commit_container(
                CommitContainerOptionsBuilder::default()
                    .container(&name)
                    .repo(&self.config.image_repository)
                    .tag(&channel.to_string())
                    .pause(false)
                    .changes(&changed)
                    .build(),
                ContainerConfig::default(),
            )
            .await
            .map_err(engine_error);
        if let Ok(image) = &outcome {
            self.published.lock().await.push(image.id.clone());
        }
        let cleanup = self.docker.remove_container(&name, true).await;
        let image = outcome?;
        cleanup?;
        Ok(ImageRef {
            reference,
            id: image.id,
        })
    }
    fn unique_token(&self, label: &str) -> ClientToken {
        self.unique(label).parse().unwrap()
    }
    fn unique_sandbox(&self, label: &str) -> SandboxId {
        self.unique(label).parse().unwrap()
    }
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        let out = self
            .docker
            .exec(
                machine.id.as_str(),
                &GuestOp::WriteDataFile { rel: rel.into() },
                Some(bytes),
            )
            .await?;
        check(out.exit_code == 0, "data write probe failed")
    }
    async fn read_data_file(
        &self,
        machine: &Machine,
        rel: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.read(machine, format!("/data/{rel}")).await
    }
    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.read(machine, path.to_string()).await
    }
    async fn workspace_files(&self, workspace: &WorkspaceId) -> Result<FileTree, SandboxError> {
        self.files(workspace.as_str(), false).await
    }
    async fn snapshot_files(&self, snapshot: &SnapshotId) -> Result<FileTree, SandboxError> {
        self.files(snapshot.as_str(), true).await
    }
    async fn cleanup(&self) -> Result<(), SandboxError> {
        // Try every cleanup even after one fails. Never use a global prune.
        let mut first = None;
        fn record(first: &mut Option<SandboxError>, result: Result<(), DockerError>) {
            if let Err(error) = result
                && error != DockerError::NotFound
                && first.is_none()
            {
                *first = Some(error.into());
            }
        }
        for container in self.docker.list_containers(&Labels::new()).await? {
            if self.owns(&container.labels) {
                record(
                    &mut first,
                    self.docker.remove_container(&container.name, true).await,
                );
            }
        }
        for network in self.docker.list_networks(&Labels::new()).await? {
            if self.owns(&network.labels) {
                for container in network.containers.keys() {
                    record(
                        &mut first,
                        self.docker
                            .disconnect_network(&network.name, container)
                            .await,
                    );
                }
                record(&mut first, self.docker.remove_network(&network.name).await);
            }
        }
        for volume in self.docker.list_volumes(&Labels::new()).await? {
            if self.owns(&volume.labels) {
                record(&mut first, self.docker.remove_volume(&volume.name).await);
            }
        }
        let tags = [
            format!("{}:stable", self.config.image_repository),
            format!("{}:canary", self.config.image_repository),
        ];
        let images = self.published.lock().await.clone();
        for image in tags.iter().chain(images.iter()) {
            match self
                .docker
                .engine()
                .remove_image(
                    image,
                    Some(
                        RemoveImageOptionsBuilder::default()
                            .force(false)
                            .noprune(true)
                            .build(),
                    ),
                    None,
                )
                .await
            {
                Ok(_)
                | Err(bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => {}
                Err(error) => {
                    if first.is_none() {
                        first = Some(engine_error(error));
                    }
                }
            }
        }
        match first {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}
