#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::vm;

use vm::{VmWrapt, check, failure};
use wrapt_sandbox::{
    local::docker::DockerOps,
    provider::{
        Machine, RuntimeFile, RuntimeOwner, RuntimePath, SandboxError, SandboxProvider, Workspace,
    },
    testing::contract::ContractWrapt,
};

const REAL_IMAGE_REQUIRED: &str = "vm_image requires AG1's /etc/wrapt/image.json (image=wrapt-thread). Build and promote AG1's image, then set WRAPT_THREADS_VM_IMAGE_REPOSITORY=wrapt-thread. With the stand-in, run cargo nextest run -p wrapt-sandbox --all-features --run-ignored only -E 'not test(/^vm_image::/)'";
const BUSYBOX: &str = "busybox:1.37.0";
const CODEX_AUTH: &str = "/run/wrapt/codex-auth/auth.json";

async fn require_real_image(h: &VmWrapt, machine: &Machine) -> Result<(), SandboxError> {
    let out = h
        .probe(
            machine,
            &[
                "sh",
                "-c",
                "test -f /etc/wrapt/image.json && jq -e . /etc/wrapt/image.json",
            ],
        )
        .await?;
    check(out.exit_code == 0, REAL_IMAGE_REQUIRED)?;
    let metadata: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|_| failure(REAL_IMAGE_REQUIRED))?;
    check(metadata["image"] == "wrapt-thread", REAL_IMAGE_REQUIRED)
}

async fn start_real_image(h: &VmWrapt, label: &str) -> Result<(Machine, Workspace), SandboxError> {
    let (machine, workspace) = h.start_machine(label).await?;
    // This is the first probe in every case: a stand-in must fail, never skip.
    require_real_image(h, &machine).await?;
    Ok((machine, workspace))
}

async fn root(h: &VmWrapt, machine: &Machine, argv: &[&str]) -> Result<Vec<u8>, SandboxError> {
    let out = h.probe(machine, argv).await?;
    check(
        out.exit_code == 0,
        &format!("AG1 root probe failed: {}", argv[0]),
    )?;
    Ok(out.stdout)
}

async fn dev(h: &VmWrapt, machine: &Machine, argv: &[&str]) -> Result<Vec<u8>, SandboxError> {
    let out = h.dev_probe(machine, argv).await?;
    check(
        out.exit_code == 0,
        &format!("AG1 dev probe failed: {}", argv[0]),
    )?;
    Ok(out.stdout)
}

#[tokio::test]
#[ignore = "needs the threads VM and AG1's image: see docs/dev-setup.md, Threads VM"]
async fn real_image_boots_with_data_layout() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = start_real_image(&h, "boot").await?;
        // AG1 p-10-boot.sh and u-11-layout.sh: systemd and the volume's home.
        check(
            root(&h, &machine, &["systemctl", "is-system-running"]).await? == b"running\n",
            "systemd did not report running after attach",
        )?;
        check(
            root(
                &h,
                &machine,
                &["systemctl", "--failed", "--no-pager", "--no-legend"],
            )
            .await?
            .is_empty(),
            "AG1 image has failed systemd units",
        )?;
        for directory in ["/data/workspace", "/data/home", "/data/docker"] {
            root(&h, &machine, &["test", "-d", directory]).await?;
        }
        check(
            root(
                &h,
                &machine,
                &["stat", "-c", "%U:%G %u", "/data/workspace", "/data/home"],
            )
            .await?
                == b"dev:dev 1000\ndev:dev 1000\n",
            "workspace and home must belong to dev (uid 1000)",
        )?;
        check(
            root(&h, &machine, &["readlink", "-f", "/workspace"]).await? == b"/data/workspace\n",
            "/workspace does not resolve to /data/workspace",
        )?;
        check(
            dev(&h, &machine, &["id", "-u"]).await? == b"1000\n",
            "dev probe is not running as uid 1000",
        )?;
        // AG1 p-13-docker.sh: query the live inner daemon, not its config file.
        check(
            dev(
                &h,
                &machine,
                &["docker", "info", "--format", "{{.DockerRootDir}}"],
            )
            .await?
                == b"/data/docker\n",
            "inner Docker is not using /data/docker",
        )?;
        let mirror = format!("http://mirror.{}:5000/\n", h.config.domain);
        check(
            dev(
                &h,
                &machine,
                &[
                    "docker",
                    "info",
                    "--format",
                    "{{index .RegistryConfig.Mirrors 0}}",
                ],
            )
            .await?
                == mirror.as_bytes(),
            "inner Docker did not receive the start environment's registry mirror",
        )
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM and AG1's image: see docs/dev-setup.md, Threads VM"]
async fn inner_docker_pulls_through_the_mirror() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = start_real_image(&h, "pull").await?;
        h.mirror_positive_control(&machine).await?;
        dev(&h, &machine, &["docker", "pull", BUSYBOX]).await?;
        // AG1 p-13-docker.sh's positive evidence that the pull used the mirror.
        let url = format!("http://mirror.{}:5000/v2/_catalog", h.config.domain);
        let catalog = root(&h, &machine, &["curl", "-fsS", "--max-time", "30", &url]).await?;
        let catalog: serde_json::Value =
            serde_json::from_slice(&catalog).map_err(|_| failure("mirror catalog is not JSON"))?;
        check(
            catalog["repositories"]
                .as_array()
                .is_some_and(|repositories| {
                    repositories.iter().any(|repo| repo == "library/busybox")
                }),
            "mirror catalog does not list library/busybox after the pull",
        )
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM and AG1's image: see docs/dev-setup.md, Threads VM"]
async fn workspace_and_inner_docker_volume_survive_suspend_and_resume() -> Result<(), SandboxError>
{
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, workspace) = start_real_image(&h, "persist").await?;
        dev(
            &h,
            &machine,
            &[
                "sh",
                "-c",
                "printf 'fictional-g6-workspace-kept\\n' > /data/workspace/g6-marker.txt",
            ],
        )
        .await?;
        check(
            dev(&h, &machine, &["cat", "/data/workspace/g6-marker.txt"]).await?
                == b"fictional-g6-workspace-kept\n",
            "workspace marker positive control failed before suspend",
        )?;
        check(
            root(
                &h,
                &machine,
                &["stat", "-c", "%U %u", "/data/workspace/g6-marker.txt"],
            )
            .await?
                == b"dev 1000\n",
            "workspace marker was not written as dev",
        )?;
        h.mirror_positive_control(&machine).await?;
        dev(&h, &machine, &["docker", "pull", BUSYBOX]).await?;
        let volume = format!("g6-{}", h.unique_token("volume"));
        let mount = format!("{volume}:/v");
        check(
            dev(&h, &machine, &["docker", "volume", "create", &volume]).await?
                == format!("{volume}\n").as_bytes(),
            "inner Docker volume was not created",
        )?;
        dev(
            &h,
            &machine,
            &[
                "docker",
                "run",
                "--rm",
                "-v",
                &mount,
                BUSYBOX,
                "sh",
                "-c",
                "echo kept > /v/f",
            ],
        )
        .await?;
        let read_volume = [
            "docker",
            "run",
            "--pull=never",
            "--rm",
            "-v",
            &mount,
            BUSYBOX,
            "cat",
            "/v/f",
        ];
        check(
            dev(&h, &machine, &read_volume).await? == b"kept\n",
            "inner volume positive control failed before suspend",
        )?;

        h.suspend_machine(&machine, &workspace).await?;
        check(
            h.docker
                .inspect_container(machine.id.as_str())
                .await?
                .is_none(),
            "suspend did not remove the original container",
        )?;
        let resumed = h.resume_workspace(&workspace).await?;
        require_real_image(&h, &resumed).await?;
        check(
            resumed.id != machine.id && resumed.launch == workspace.launch,
            "resume must attach the saved workspace to a new machine with its launch settings",
        )?;
        check(
            dev(&h, &resumed, &["cat", "/data/workspace/g6-marker.txt"]).await?
                == b"fictional-g6-workspace-kept\n",
            "workspace marker did not survive suspend and resume",
        )?;
        let volumes = dev(
            &h,
            &resumed,
            &["docker", "volume", "ls", "--format", "{{.Name}}"],
        )
        .await?;
        check(
            String::from_utf8_lossy(&volumes)
                .lines()
                .any(|name| name == volume),
            "inner Docker lost the named volume after resume",
        )?;
        // --pull=never proves both the image and the volume came from /data/docker.
        check(
            dev(&h, &resumed, &read_volume).await? == b"kept\n",
            "inner Docker image or volume content did not survive suspend and resume",
        )
    }
    .await;
    h.finish(outcome).await
}

#[tokio::test]
#[ignore = "needs the threads VM and AG1's image: see docs/dev-setup.md, Threads VM"]
async fn codex_seat_credential_lives_only_on_tmpfs() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, workspace) = start_real_image(&h, "codex").await?;
        let provider = h.local_provider().await?;
        let runtime: RuntimePath = CODEX_AUTH.parse()?;
        let marker = format!("fictional-seat-login-AG2-G6-TEST-{}", h.unique_token("credential"));
        // Exact shape of AG1 tests/fixtures/seat/auth.json; never a real token.
        let credential = serde_json::to_vec(&serde_json::json!({
            "OPENAI_API_KEY": marker,
            "tokens": null,
            "last_refresh": null,
        }))
        .map_err(|_| failure("could not encode fictional Codex fixture"))?;
        provider
            .put_runtime_file(
                &machine,
                RuntimeFile::new(runtime, RuntimeOwner::Dev, 0o600, credential.into())?,
            )
            .await?;
        // AG1 u-32-containment-agents.sh matches 'Logged in' on combined output.
        let login = h.dev_probe(&machine, &["codex", "login", "status"]).await?;
        let status = [login.stdout, login.stderr].concat();
        check(
            login.exit_code == 0
                && String::from_utf8_lossy(&status).contains("Logged in")
                && !String::from_utf8_lossy(&status).contains(&marker),
            "Codex did not report the fictional login through its symlink, or printed the credential",
        )?;
        check(
            dev(
                &h,
                &machine,
                &["sh", "-c", "readlink -f \"${CODEX_HOME:-$HOME/.codex}/auth.json\""],
            )
            .await?
                == format!("{CODEX_AUTH}\n").as_bytes(),
            "Codex auth.json does not resolve to the runtime file",
        )?;
        check(
            root(&h, &machine, &["findmnt", "-n", "-o", "FSTYPE", "--target", CODEX_AUTH])
                .await?
                == b"tmpfs\n",
            "Codex credential is not on tmpfs",
        )?;
        check(
            root(&h, &machine, &["stat", "-c", "%U:%G %u %a", CODEX_AUTH]).await?
                == b"dev:dev 1000 600\n",
            "Codex credential owner or mode differs from dev 0600",
        )?;
        root(&h, &machine, &["grep", "-qF", "--", &marker, CODEX_AUTH]).await?;
        let scan = h.probe(&machine, &["grep", "-rF", "--", &marker, "/data"]).await?;
        check(
            scan.exit_code == 1 && scan.stdout.is_empty(),
            "Codex credential leaked under /data, or the grep probe failed",
        )?;

        // A non-secret file proves snapshot_files read the copied workspace.
        dev(
            &h,
            &machine,
            &["sh", "-c", "printf 'fictional-g6-snapshot-control\\n' > /data/workspace/g6-snapshot-control.txt"],
        )
        .await?;
        h.suspend_machine(&machine, &workspace).await?;
        let snapshot = provider.snapshot(&workspace.id, &h.unique_token("snapshot")).await?;
        let files = h.snapshot_files(&snapshot).await?;
        check(
            files.get("workspace/g6-snapshot-control.txt").map(Vec::as_slice)
                == Some(b"fictional-g6-snapshot-control\n".as_slice()),
            "snapshot file listing positive control failed",
        )?;
        check(
            !files.values().any(|bytes| bytes.windows(marker.len()).any(|part| part == marker.as_bytes())),
            "Codex credential leaked into the workspace snapshot",
        )?;

        let resumed = h.resume_workspace(&workspace).await?;
        require_real_image(&h, &resumed).await?;
        check(resumed.id != machine.id, "resume reused the old container")?;
        // AG1 u-32 checks a nonzero exit without a seat. Require the logged-out
        // message too, so an unrelated CLI startup failure cannot pass here.
        let login = h.dev_probe(&resumed, &["codex", "login", "status"]).await?;
        check(
            login.exit_code == 1
                && String::from_utf8_lossy(&[login.stdout, login.stderr].concat()).contains("Not logged in"),
            "Codex did not report not logged in after resume",
        )?;
        check(
            h.probe(&resumed, &["test", "-e", CODEX_AUTH]).await?.exit_code == 1,
            "Codex runtime file survived suspend and resume",
        )?;
        root(&h, &resumed, &["test", "-L", "/data/home/.codex/auth.json"]).await?;
        check(
            dev(&h, &resumed, &["readlink", "/data/home/.codex/auth.json"]).await?
                == format!("{CODEX_AUTH}\n").as_bytes(),
            "Codex auth.json symlink did not survive resume",
        )?;
        check(
            dev(&h, &resumed, &["cat", "/data/workspace/g6-snapshot-control.txt"]).await?
                == b"fictional-g6-snapshot-control\n",
            "resume did not attach the same workspace",
        )
    }
    .await;
    h.finish(outcome).await
}
