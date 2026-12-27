# Runner author guide

A **runner** creates, runs, snapshots and disposes of the sandbox of a thread for the control plane (ADR-0117). This page is for people who write one. The design is in ADR-0117; this page says where the code is and how to prove a runner.

## The crates (Apache-2.0)

| Crate | Path | What it gives you |
|---|---|---|
| `wrapt-runner-api` | `sdks/runner-api` | The `SandboxProvider` trait, its types (`Size`, `ImageChannel`, `Limits`, `LaunchSettings`, `Machine`, `Workspace`, `Inventory`, `RuntimeFile`, ids and requests), `SandboxError`, `Capabilities` (v2), `GuestLink` and `GuestSession`, and the `runner.v1` method names and `PROTOCOL_VERSION` |
| `wrapt-runner-sdk` | `sdks/runner-sdk` | `FakeProvider` (an in-memory runner), `FakeGuest`, and the conformance suite (`provider_contract_tests!`) |

`wrapt-sandbox` (the control loop, the CLI, the `local` and `k8s` providers) depends on both and re-exports the old names, so existing code keeps its imports. The SDK crates depend on no other Wrapt crate (ADR-0002, ADR-0114).

## The contract in one page

- Twelve operations: `capabilities`, `claim`, `create_workspace`, `attach`, `detach`, `terminate`, `snapshot`, `delete_workspace`, `delete_snapshot`, `inventory`, `put_runtime_file`, `remove_runtime_files`, plus the guest relay (`GuestLink::open`).
- Every creating call carries a `ClientToken`. The same token with the same arguments returns the same resource; the same token with other arguments is `Conflict`.
- A workspace is mounted by at most one machine. `terminate` and deletes of absent resources succeed. `inventory` is the ownership ground truth. Errors never carry file contents. Retryable errors are `Timeout`, `Backend` and `Busy`.
- Credentials travel only through `put_runtime_file` into tmpfs (or memory) and the relay, never into an image, a workspace, a snapshot, a log or an error.

## Capabilities v2

`Capabilities` declares what the runner can do. Every new field has a default that means "today's local provider", so an older runner's JSON still loads.

| Field | Values |
|---|---|
| `isolation` | `process`, `container`, `userns`, `sandboxed-runtime`, `vm` |
| `persistence` | `volume`, `directory`, `none` |
| `snapshots`, `snapshot_kind` | boolean; `copy` or `native` |
| `docker_in_thread` | `none`, `unprivileged`, `privileged-vm`, `host-daemon` |
| `console` | `tunnel`, `vendor-terminal`, `none` |
| `egress` | `open`, `host-guard`, `provider-allowlist`, `proxy` |
| `reachability` | `lan`, `forwarded`, `public` |
| `guest_transport` | `exec`, `dial-out` (see below) |
| `secrets` | `tmpfs`, `memory`, `vendor-visible` |
| `image` | `oci`, `vendor-template`, `host-toolchain` |
| `max_session_hours` | number or none |

### What the planner does when a capability is missing

- `snapshots: false`: the thread is never moved to cold storage (the control plane reports `unsupported_snapshots` once and the core stops asking). **Finish** keeps the workspace in place for the 30-day retention instead of snapshotting and deleting it; reopening a finished thread resumes on that workspace; the retention sweep purges it.
- `console: none`: the console tab is hidden and chat works.
- `persistence: none`: suspend and resume are refused with a typed reason. Such a runner is not offered for ordinary threads or Loops (ADR-0117 product decision 12).

## Prove a runner

Run the conformance suite against it. A case may be skipped only when `Capabilities` declare the feature absent.

```rust
wrapt_runner_sdk::provider_contract_tests!(MyRunner::connect().await?);
```


## Dial-out guests

Declare `guest_transport: dial-out` when the control plane cannot exec into the guest (a sandbox service, a laptop behind NAT). The control plane then does not call `GuestLink::open` on your runner; it runs a relay listener (`wrapt-sandbox control --relay-listen <addr> --relay-addr <host:port> --tunnel-ca-dir <dir>`) and opens the session your guest dialled.

- **What your runner does:** start `wrapt-threadd serve --dial-out` in the guest. After `attach` the control plane writes the tunnel certificates and `/run/wrapt/tunnel/relay.json` (`relay_addr`, `relay_server_name`, root-only) through `put_runtime_file`, so your runner must support those runtime paths. The guest must reach `relay_addr` (`reachability: public` or `lan`).
- **What the guest does:** threadd dials the listener with its tunnel certificate (mTLS, same CA as the console tunnel), bridges the control socket over the `GuestRelay.Attach` stream and redials with backoff when the link drops. The message protocol is unchanged.
- **Certificate binding:** the listener matches the connection to the machine by the certificate's sandbox, thread and machine id. A credential for another sandbox, or for an older incarnation of the same one, is never handed to this machine. `open` ends in a retryable `Timeout` when no matching guest arrives, and in `Unsupported` when the control plane has no listener.
- **Repositories already present:** a runner that places git worktrees itself starts threadd with `--repositories-present`: no clone, no fetch; each repository must be a worktree on the requested branch or `workplace/<sandbox>`, and setup configuration is read from the default branch of the shared cache.
`FakeProvider` is the reference: start from its behaviour, and see `sdks/runner-sdk/tests/runner_sdk/skip_rule.rs` for a runner without snapshots. For a runner in another process or language, use `wrapt runner conformance` (below).

## The process protocol (`runner.v1`)

A plugin runner is a program the control plane starts as a child process, with a cleared environment, running as the control plane's OS user (trusted code, ADR-0117 section 6). It speaks JSON-RPC 2.0 on stdio.

**Framing.** UTF-8, one JSON object per line, nothing else on stdout. A frame is at most 4 MiB (`MAX_FRAME_BYTES`); relay lines are at most 1 MiB. Batches are not supported. A malformed, oversized or non-UTF-8 line is answered (`-32700`, `-32600`) and the connection closes. stderr is free-form diagnostics: never write secrets to it. The host keeps only a short tail for failure messages.

**Order.** The host sends `initialize` first and once: `{protocol_versions: [1], profile, config, secrets, conformance}`. The runner answers `{protocol_version, name, version, capabilities, conformance}`. If it speaks none of the offered versions it answers error `-32001` with `data.supported`. Requests before `initialize` get `-32002`; a second `initialize` gets `-32003`. After that the host calls the trait's methods by name (`claim`, `create_workspace`, `attach`, `detach`, `terminate`, `snapshot`, `delete_workspace`, `delete_snapshot`, `inventory`, `put_runtime_file`, `remove_runtime_files`, `capabilities`) with the arguments as a JSON object and gets the trait's result. Requests may overlap: answer them in any order, matched by id. End of stdin means stop after in-flight requests finish. A runtime file travels as `{path, owner, mode, contents_b64}`.

**Relay.** `guest.open {machine}` answers `{session}`. Then `guest.line {session, line}` notifications carry the threadd control-relay lines in both directions, in order. `guest.eof {session}` (host to runner) means the host sent its last line: flush, close the guest's stdin and keep relaying output. `guest.close {session}` ends the session (guest EOF or error from the runner, or the host dropped the session). The console (terminal and SSH traffic) does not use the relay: it stays on threadd's outbound mTLS tunnel (ADR-0053).

**Errors.** `-32602` is `InvalidRequest`, `-32603` is `Backend`. The twelve `SandboxError` variants have codes `-32010` (`InvalidRequest`) to `-32021` (`Backend`) with the structured fields in `data`: `NotFound {kind, id}`, `CapacityExhausted {running, max}`, `Boot {failed_units}`, `Unsupported {feature}`. See `wrapt_runner_api::protocol::error`. Messages never carry file contents. An unknown code is read as `Backend`.

**Versions.** Optional fields, new capabilities and new methods (answered with `-32601` or `Unsupported`) keep version 1; a removal or changed meaning is version 2, and the control plane keeps the previous version for one minor release.

### Serving a runner from Rust

```rust
use wrapt_runner_sdk::serve::serve_stdio;

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    // The factory gets the `initialize` parameters (profile, config, secrets by reference)
    // and builds the runner. `MyRunner` implements `SandboxProvider`, `GuestLink` and `Runner`.
    serve_stdio(|init| MyRunner::from_config(&init.config)).await
}
```

`wrapt-fake-runner` (`sdks/runner-sdk/src/bin`) is a complete example. From the control plane, `wrapt_runner_sdk::host::ProcessRunner::spawn(HostConfig::new(path))` gives a `SandboxProvider` and `GuestLink` over the child; `closed()` resolves when the process ends so a registry can restart it (the restart loop and profiles are OS4b).

### Declaring a runner in a plugin manifest

A `wrapt-plugin.json` with `plugin.kind = "runner"` and `plugin.tier = "service"` may carry:

```json
"runner": {
  "id": "acme-sandbox",
  "binary": "bin/acme-runner",
  "args": ["--stdio"],
  "config_schema": "schema/config.schema.json",
  "capabilities": { "isolation": "vm", "snapshots": false }
}
```

`binary` and `config_schema` are relative paths inside the plugin directory (no `..`). `capabilities` lists the values the runner promises; `wrapt runner conformance --manifest` fails when the live `Capabilities` differ.

## Prove a runner with `wrapt runner conformance`

```sh
wrapt runner conformance ./bin/acme-runner --arg --stdio [--config config.json] [--json]
wrapt runner conformance --manifest ./wrapt-plugin.json
```

It starts the runner, negotiates the version, runs every case of the suite through the protocol and prints one line per case and a summary. Exit code 0 means every case passed or was skipped because `Capabilities` declare the feature absent; 1 means a case failed or the runner would not start; 2 means incomplete.

Some cases read backend state the production methods cannot show (a data file, a runtime file, the files of a workspace or snapshot, a published channel image). The runner offers that through the optional `ConformanceProbes` trait, served as `conformance.*` methods, and only when `initialize` carries `conformance: true`, which only the conformance tools send. A runner that declares the features but offers no probes is **incomplete** (exit 2): there is no waiver. `conformance.new_instance` makes the server call its factory again, so the restart and cross-instance cases check a second instance over the same backend; a runner that keeps idempotency or exclusivity state only in memory of one instance fails them. Durability across a process restart is not probed.

`wrapt runner serve-fake` (hidden) serves the in-memory fake over stdio: the reference runner and the self-test of the tool.

## Profiles (OS4b)

A runner runs as a named **profile** (`docker`, `k8s` or `host` kind in this release; Lima and remote hosts are Docker profiles; `host` is described below). The profile is stored by the core and managed by an admin (`wrapt runner`, `/api/v1/admin/runners`); the control plane serves the profiles named by `--runner` (repeatable), or the implicit `default` built from `--provider`. Secrets in a profile are references (`env:NAME`, `file:NAME` under `--secrets-dir`, or `store:NAME`) that only the control plane resolves. A thread's runner is resolved thread, project, instance, and fixed for the life of its sandbox.

### Secrets held by Wrapt (`store:NAME`, OS4b-4)

`store:NAME` names a value an administrator stored in Wrapt instead of one on the controller's machine. Set it with `printf %s "$VALUE" | wrapt runner secret set <profile> <name>` (or `--value-file PATH`; never an argument, never printed; the CLI sends a `PATCH` with `application/merge-patch+json`, which creates the secret or replaces its value), list names with `wrapt runner secret list <profile>`, remove with `wrapt runner secret delete <profile> <name>`; then reference it, for example `wrapt runner add build --kind docker --secret-ref host=store:build-host`. `NAME` is a lowercase slug of up to 64 characters. Setting and deleting need an administrator's browser session with a sign-in in the last 15 minutes (step-up); a command-line token (PAT) cannot give that (ADR-0009), so for now `set` and `delete` work only where the caller has a fresh session, such as a session-cookie client, while `list` works with a PAT. A CLI step-up flow is a recorded follow-up that needs an ADR-0009 product decision. The control plane fetches the value over an internal route, only for a name its profile references, and keeps it in memory. A `host` profile may also reference `repo_token` (any of the three forms): the token used to fetch private HTTPS repositories into worktrees. It is written to the run's memory volume for the fetch only and removed after.

## Checking a profile (OS4b-3)

```sh
wrapt runner test <name> [--json] [--lifecycle]
wrapt runner doctor [--json] [--config <file>] [--runner <name>]
```

Both run the sibling `wrapt-sandbox` binary on the machine of the control plane (`wrapt` does not link it; set `WRAPT_SANDBOX_BIN` to choose one) and relay its output and exit code. Use the same flags and environment as `wrapt-sandbox control`.

`test` builds the profile exactly as the control plane does (the implicit `default` from flags and environment, other profiles from the core's profile) and reports, step by step: whether the secret references resolve (names only, never values), whether the backend answers a read-only `inventory()`, whether the live backend identity equals the one the core recorded, and which announced capabilities differ from the live ones. With `--lifecycle` it also claims a machine, creates a workspace, attaches, detaches, terminates and deletes it through the provider, then checks that the inventory holds nothing of the probe. The relay echo through a guest is not part of `test` (it needs a thread image). Exit code 1 means a step failed. Every failure carries one plain sentence and a hint. The probe names every resource by one recognisable id (`wp-probe-...`) and, when a step fails or times out, finds what the backend already created in its inventory and removes it; the cleanup step still reports anything left over.

**Host profiles:** a host runner needs a bound thread and its policy context, so with `--lifecycle` the lifecycle step is reported as `incomplete` (a status next to ok, fail and skipped), the summary says the check is incomplete rather than that the runner works, and the exit code stays 0 unless a step failed. Run a real thread on the runner to prove it. Without `--lifecycle` the step is plainly skipped.

`doctor` checks the local prerequisites only for what is configured: the core token (file or environment), the secrets directory (only when a `file:` reference exists), each selected profile's references and Docker or Kubernetes credentials (the same sources the control plane uses: the profile's kubeconfig, `KUBECONFIG`, `~/.kube/config` with its named context, or in-cluster), the implicit `default` profile whenever `control` would build it (so a missing Docker host fails here too), and the host runner's report when `[runners.host]` is enabled. Inapplicable checks are skipped, not failed. It creates nothing.

## Setting up a Lima or remote Docker runner (OS4g)

`wrapt runner lima setup` and `wrapt runner remote setup <ssh-alias>` create the Docker profile for you (see `dev-setup.md`, "Supported setup commands"). Both are idempotent and print each step's result. A Docker profile's `config` takes `host` (the Docker socket URL), `guest_core_host`, and `runtime: sysbox` to run threads unprivileged under `sysbox-runc` (the daemon must list it; the control plane refuses to start the profile otherwise). `runtime` is part of the profile's backend identity: it can never change on an existing profile; add a new one.

## The host runner (OS4d)

The `host` kind runs a thread as one directory and one process group on the server's own machine, with no container (ADR-0117 section 4). It is for a single person on their own computer and is **off unless the server configuration file enables it**.

### Configuration

Only in the server file (`config/selfhost.toml` or `default.toml`, or `WRAPT__RUNNERS__HOST__*`); no API, screen or profile setting can write it, and the control plane fails closed when the file or section is missing.

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | The enable gate; everything is refused without it |
| `allowed_users` | `[]` | Handles that may use it when the instance has several members |
| `allow_loops` | `false` | Unattended Loop runs |
| `agent_user` | empty | OS user the agent runs as (`sudo -n -u`); empty runs as the server's user |
| `acknowledge_server_user` | `false` | Required when `agent_user` is empty |
| `allow_host_daemon` | `false` | The host's container daemon in a thread; single member only |
| `root` | `~/.workplace/runner-host` | Run root (`run/`, `cache/`, `state/`) |
| `toolchain_dir` | none | Bundle directory, `<dir>/<version>/` with `VERSION`, `hooks/`, `skills/{claude,codex}/`, `bin/wrapt`, `agent-driver/src/main.ts` |

### The seven prohibitions

Each is a pure function in `host/policy.rs` with a refusal test, evaluated at claim and attach, and printed by the doctor. The admin profile view lists them as `prohibitions`.

| # | Prohibition | What refuses |
|---|---|---|
| 1 | Shared server | not enabled; control plane is root; more than one member and the owner is not in `allowed_users`; member count unknown |
| 2 | Server's own OS user, unsaid | `agent_user` is root; no `agent_user` without `acknowledge_server_user`; several login accounts on Linux without `agent_user` |
| 3 | The server's secrets | a run path that is, contains or lies under the config dir, data dir, `.env` or secrets dir (symlinks followed); no verified memory-backed runtime directory; the child environment is an allow list |
| 4 | Container socket | any known daemon socket reachable by the agent identity; `allow_host_daemon` with a second member |
| 5 | Unattended Loops | a Loop run without `allow_loops` |
| 6 | Another person's thread | owner is not the sole member and not in `allowed_users` (the console stays read-only for collaborators) |
| 7 | Skipping the audit | the runner cannot name its OS user, so it cannot report ready; every start writes `threads.runner_thread_started` |

### Doctor

`wrapt runner doctor` is the general command (see "Checking a profile"); `wrapt runner host doctor` is its host section alone.

```sh
wrapt runner host doctor [--json] [--config <file>]
```

Offline and read-only: it creates no user, directory or volume. It checks the config section, the control-plane user, the member rules, `agent_user` (exists, not root, `sudo -n -u` works), the run root against the server's secrets, the memory-backed volume, container sockets, `DOCKER_HOST`, `git`, `tmux`, the toolchain bundle, the agent CLIs (`claude`, `codex`), and systemd or the macOS fallback; then prints `enforced` or `would refuse: <reason>` per prohibition. Exit 0 when nothing would be refused, 1 otherwise. `wrapt` runs the `wrapt-sandbox host doctor` binary next to it (or `WRAPT_SANDBOX_BIN`). The JSON shape is documented in `crates/sandbox/sandbox/src/host/doctor.rs`.

### Capabilities and what degrades

`isolation: process`, `persistence: directory`, `snapshots: false`, `docker_in_thread: none` (or `host-daemon` when allowed), `egress: open`, `image: host-toolchain`, `secrets: memory`, `guest_transport: exec`, `reachability: lan`. Consequences: a `cold` request degrades to suspend, Finish keeps the workspace, `Size` is advisory (limits apply only through a systemd scope on Linux), and a private HTTPS repository is fetched only when the profile references a `repo_token` (otherwise the fetch is anonymous and a private repository fails with a typed error). The conformance suite skips the image and channel assertions for runners whose `image` is not `oci`.
