# Wrapt server assets (OV4g, plan D3)

Files for creating a server that runs Wrapt itself. Nothing here is compiled; the Rust side serves
or renders them (Group F2).

| File | What it is |
|---|---|
| `install-server.sh` | POSIX sh installer (Ubuntu 24.04; Docker from Docker's apt repository, pins as the runner installer, containerd image store turned on in `/etc/docker/daemon.json`). Served as the installer, embedded in `cloud-init.yaml`, downloaded by `aws-wrapt.yaml` |
| `test-install-server.sh` | Offline tests of the installer (fake `apt-get`, `curl`, `sha256sum`, `id`, `systemctl`); `sh test-install-server.sh`, also clean under `shellcheck` |
| `cloud-init.yaml` | `#cloud-config` template (DigitalOcean user data) |
| `aws-wrapt.yaml` | CloudFormation template, served at `/move/aws-wrapt.yaml` |
| `chart/` | Helm chart `wrapt`, served as `/move/wrapt-chart.tgz` (deterministic tarball) |

## `cloud-init.yaml` placeholders (`{{name}}`, filled in one pass like the runner's)

Every value is inserted as a YAML scalar, so F2 inserts each as a double-quoted (JSON) string,
except `extra_args`.

| Placeholder | Value |
|---|---|
| `installer_b64` | base64 of `install-server.sh` (quoted) |
| `domain` | the app host name (quoted) |
| `files_domain` | the files host name; always passed (quoted) |
| `setup_token_sha256` | 64 lowercase hex digits (quoted); written to `/etc/wrapt/setup-token.sha256`, mode 0600 |
| `cli_url` | `[relocation.servers] cli_url` (quoted) |
| `cli_sha256` | `[relocation.servers] cli_sha256` (quoted) |
| `extra_args` | empty, or a YAML flow-sequence tail starting with a comma: `, --image, "<ref>"` and/or `, --home-network` |

## `aws-wrapt.yaml` parameters (a quick-create link `param_<Name>=...`)

`Domain`, `FilesDomain`, `SetupTokenSha256` (plain, not `NoEcho`), `InstallerUrl`,
`InstallerSha256`, `CliUrl`, `CliSha256`, `Image` (optional, default empty), `InstanceType`
(default `t3.large`), `VolumeSize` (GB, default 40), `ServerName`. Output `PublicIp` is the Elastic
IP the admin points both names at; `InstanceId` too. `InstallerUrl` is `<operator-set installer
URL>`; it must serve `install-server.sh` byte for byte (`InstallerSha256`).

## Installer options (own-server command)

`--domain`, `--files-domain`, `--home-network`, `--setup-token-sha256 <hex>` or
`--setup-token-sha256-file <path>` (exactly one), `--cli-url`, `--cli-sha256`, `--image`. It runs
`wrapt server up --domain D [--files-domain F] --setup-token-sha256-file /etc/wrapt/setup-token.sha256
--runner-links [--home-network]`, with `WRAPT_IMAGE=<ref>` in `wrapt`'s environment when `--image`
is given. So F2's `wrapt server up` must accept those flags; `--files-domain` is passed only when given.

## Chart values F2 documents or sets

`address` (https URL, required), `filesAddress`, `image`, `imageTag` (default: chart appVersion),
`webImage`, `setupTokenSha256` (`--set-file`), `runnerLinks` (with it, OV4g-K: the sandbox listener
on `0.0.0.0:8081` with the container port `link`, the Service `<fullname>-runner-link` and three
`Exact` ingress paths: `/api/internal/runner-link/v1`, `/api/internal/runner-pairing/v1/claim` and
`/api/internal/runner-pairing/v1/status`), `runnerLinkProxyPeers` (OV4g-P, with `runnerLinks`: the
CIDRs your proxy connects from and no other client uses; the server takes the client address the
proxy reports on the three paths only from them, so every address listed is trusted; empty: no
trust, one limit per controller replica), `runnerLinkNetworkPolicy.enabled` and
`runnerLinkNetworkPolicy.from` (an opt-in NetworkPolicy for port 8081; `from` is required when
enabled), `database.mode` (`cluster` |
`external`), `database.url` / `database.migratorUrl` / `database.existingSecret` (external),
(external: the generated command uses `--set database.existingSecret=wrapt-database`, a Secret in the
release namespace with the keys `url` and `migrator-url`; `migrator-url` may repeat `url`),
`storage.size`, `postgres.storage.size`, `ingress.className`, `ingress.tlsSecret`,
`ingress.annotations`. `Chart.yaml` carries `@VERSION@` for F2 to replace, as the runner chart does.
Run `helm lint` and `helm template` on a copy with the version replaced.

## Compose file additions (`compose.selfhost.yaml`)

`setup.env` and `pairing.env` are optional `env_file`s of `server` and `migrate` (after
`clickhouse.env` in `server`, after `clickhouse.env` in `migrate`). `WRAPT_CADDY_TLS` (from `.env`)
renders `tls <value>` in both site blocks; unset, those lines render as a whitespace-only line
(Caddy ignores it), so compare the Caddyfile ignoring blank lines.
