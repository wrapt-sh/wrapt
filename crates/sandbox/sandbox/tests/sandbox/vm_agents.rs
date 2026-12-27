#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(
    clippy::print_stderr,
    reason = "G6 explicitly reports bounded CLI observations"
)]

use crate::vm;

use vm::{VmWrapt, check, failure};
use wrapt_sandbox::provider::{RuntimeFile, RuntimeOwner, SandboxError, SandboxProvider};

const CODEX_FIXTURE: &[u8] =
    include_bytes!("../../../../../images/thread/tests/fixtures/seat/auth.json");
const REAL_IMAGE: &str = "vm_agents requires AG1's real image. Build/promote it with dev/threads-vm.sh build-image and promote-image VERSION, then set WRAPT_THREADS_VM_IMAGE_REPOSITORY=wrapt-thread. With the stand-in exclude the vm_agents and vm_image modules: -E 'not test(/^(vm_image|vm_agents)::/)'.";

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<_> = text.lines().rev().take(12).collect();
    lines
        .into_iter()
        .rev()
        .map(|line| line.chars().take(600).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
#[ignore = "needs AG1's real image and the threads VM: see docs/dev-setup.md"]
async fn headless_seat_agents_direct_network_observation() -> Result<(), SandboxError> {
    let h = VmWrapt::connect().await?;
    let outcome = async {
        let (machine, _) = h.start_machine("agents").await?;
        let image = h.probe(&machine, &["cat", "/etc/wrapt/image.json"]).await?;
        let metadata: serde_json::Value =
            serde_json::from_slice(&image.stdout).map_err(|_| failure(REAL_IMAGE))?;
        check(
            image.exit_code == 0 && metadata["image"] == "wrapt-thread",
            REAL_IMAGE,
        )?;
        h.mirror_positive_control(&machine).await?;
        let core_url = h.config.core_url.trim_end_matches('/');
        let agent_environment = h
            .dev_probe(
                &machine,
                &[
                    "bash",
                    "-c",
                    r#"set -e
for key in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy; do
    test -z "${!key:-}"
done
test "$WRAPT_URL" = "$1"
test "$WRAPT_MCP_URL" = "$1/mcp"
"#,
                    "bash",
                    core_url,
                ],
            )
            .await?;
        check(
            agent_environment.exit_code == 0,
            "agent environment has a proxy or a wrong core URL",
        )?;
        let curl = h
            .dev_probe(
                &machine,
                &["curl", "-sS", "-I", "-m", "20", "https://example.com/"],
            )
            .await?;
        check(
            curl.exit_code == 0
                && String::from_utf8_lossy(&curl.stdout)
                    .lines()
                    .any(|line| line.starts_with("HTTP/")),
            "dev agent environment could not reach public HTTPS directly",
        )?;
        let provider = h.local_provider().await?;
        provider
            .put_runtime_file(
                &machine,
                RuntimeFile::new(
                    "/run/wrapt/codex-auth/auth.json".parse()?,
                    RuntimeOwner::Dev,
                    0o600,
                    CODEX_FIXTURE.to_vec().into(),
                )?,
            )
            .await?;

        for cli in ["claude", "codex"] {
            let version = h.dev_probe(&machine, &[cli, "--version"]).await?;
            eprintln!(
                "G3b {cli} start: {} container={}",
                tail(&version.stdout),
                machine.id,
            );
            let output = if cli == "claude" {
                h.dev_probe_env(
                    &machine,
                    &["CLAUDE_CODE_OAUTH_TOKEN=sk-ant-oat01-FICTIONAL-0000"],
                    &["timeout", "90", "claude", "-p", "Say hi"],
                )
                .await?
            } else {
                h.dev_probe(
                    &machine,
                    &[
                        "timeout",
                        "90",
                        "codex",
                        "exec",
                        "--json",
                        "--skip-git-repo-check",
                        "Say hi",
                    ],
                )
                .await?
            };
            eprintln!(
                "G3b {cli}: exit={}\nstdout (last lines):\n{}\nstderr (last lines):\n{}",
                output.exit_code,
                tail(&output.stdout),
                tail(&output.stderr),
            );
        }
        // Agent transport behaviour is an observation, not an acceptance gate.
        h.mirror_positive_control(&machine).await
    }
    .await;
    h.finish(outcome).await
}
