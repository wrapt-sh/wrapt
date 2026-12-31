#!/usr/bin/env bash
# pinned-catalog.sh (plan OS5b-1 D1, "the image catalog"): writes crates/modules/threads/impl/src/service/catalog/pinned.json,
# the model catalog of the agents the thread image pins, by running the driver's catalog mode
# (`node agent-driver/src/main.ts --catalog <claude|codex|opencode>`) against those agents in a throwaway container.
#
#   images/thread/agent-driver/scripts/pinned-catalog.sh [--image TAG] [--fresh] [--out FILE] [--node-image REF]
#
# Where the pinned agents come from:
#   default       a throwaway node:24-bookworm container downloads them at the pinned versions and checks them with
#                 the image's own helpers (images/thread/lib/common.sh `fetch`: curl, then sha256sum -c):
#                   Codex     GitHub release rust-v<tools.codex.version>, codex-package-<triple>.tar.gz, sha256 = versions.toml
#                   Claude    the url of layers/anthropic/harness.json for the architecture, sha256 = the same entry
#                   OpenCode  the same with layers/upstream/harness.json
#                 and the Claude Agent SDK is `npm ci --ignore-scripts --omit=optional` of layers/anthropic/sdk, whose
#                 package-lock.json pins every tarball's integrity. The driver is this tree's agent-driver/src.
#   --image TAG   a built thread image with the anthropic and upstream layers (images/thread/build.sh): its own agents and driver.
# Every listing runs with no network (the container is disconnected from every network first, or started with
# --network none), no login and no real key: the catalog mode gives each agent a fresh private home, a minimal
# environment and, for OpenCode, placeholder keys. Catalogs do not depend on the architecture; the Docker host's is used.
#
# The previous file is merged (plan D1): a model it listed that the agent no longer lists stays, with
# "retired": true and its last label, efforts, default effort and fast mode; at most 300 retired models per agent, the
# oldest dropped first. Only a file this script wrote (its `generated_by`) is merged; --fresh ignores the previous file.
# Any agent that fails to list leaves the file unchanged (exit 1).
#
# Run it after a pin bump (versions.toml, layers/anthropic, layers/upstream) and commit the result: the image test u-53-agent-catalog
# fails when a built image lists other models than the committed file. Needs docker and bash only.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../../.." && pwd)"
thread="$repo/images/thread"
GENERATED_BY=images/thread/agent-driver/scripts/pinned-catalog.sh
OUT="$repo/crates/modules/threads/impl/src/service/catalog/pinned.json"
NODE_IMAGE="node:24-bookworm"
IMAGE=""
FRESH=0

while [ $# -gt 0 ]; do
  case "$1" in
    --image) IMAGE="$2"; shift 2 ;;
    --fresh) FRESH=1; shift ;;
    --out) OUT="$2"; shift 2 ;;
    --node-image) NODE_IMAGE="$2"; shift 2 ;;
    -h | --help) sed -n '2,28p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

say() { printf 'pinned-catalog: %s\n' "$*" >&2; }
work="$(mktemp -d)"
container=""
cleanup() {
  [ -z "$container" ] || docker rm -f "$container" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

agents=(claude codex opencode)

if [ -n "$IMAGE" ]; then
  docker image inspect "$IMAGE" >/dev/null 2>&1 || { say "image $IMAGE not found"; exit 2; }
  for agent in "${agents[@]}"; do
    say "listing $agent in $IMAGE (no network)"
    docker run --rm --pull=never --network none --user dev -e HOME=/tmp --entrypoint node "$IMAGE" \
      --disable-warning=ExperimentalWarning /opt/wrapt/agent-driver/src/main.ts --catalog "$agent" >"$work/$agent.json"
  done
else
  # The setup runs as root in the container, with the network: downloads with sha256 checks, then the SDK.
  cat >"$work/setup.sh" <<'SETUP'
set -euo pipefail
export VERSIONS_TOML=/w/thread/versions.toml WRAPT_LIB_DIR=/w/thread
source /w/thread/lib/common.sh
a="$(arch)"
install -d -m 0755 /w/bin /w/dl
cx="$(version tools.codex.version)"
case "$a" in arm64) triple=aarch64-unknown-linux-musl ;; amd64) triple=x86_64-unknown-linux-musl ;; esac
fetch "https://github.com/openai/codex/releases/download/rust-v${cx}/codex-package-${triple}.tar.gz" "$(tool_sha256 codex)" /w/dl/codex.tgz
tar -xzf /w/dl/codex.tgz -C /w/dl bin/codex && install -m 0755 /w/dl/bin/codex /w/bin/codex
layer_tool() { # layer_tool <layer> <tool id> <file>: download the tool's file for this architecture
  local url sha
  read -r url sha < <(node -e '
    const [layer, id, arch] = process.argv.slice(1);
    const tool = require(`/w/thread/layers/${layer}/harness.json`).harness.tools.find(t => t.id === id && t.arch === arch);
    if (!tool) process.exit(1);
    console.log(tool.url, tool.sha256);' "$1" "$2" "$a")
  fetch "$url" "$sha" "$3"
  log "$2 from $url"
}
layer_tool upstream opencode /w/dl/opencode.tgz
tar -xzf /w/dl/opencode.tgz -C /w/dl && install -m 0755 /w/dl/opencode /w/bin/opencode
layer_tool anthropic claude /w/dl/claude && install -m 0755 /w/dl/claude /w/bin/claude
(cd /w/sdk && npm ci --ignore-scripts --omit=optional --no-audit --no-fund --loglevel=error >/dev/null)
rm -rf /w/dl /root/.npm
log "codex $cx and the tools above ($a): checked against their pins"
SETUP
  say "starting a throwaway $NODE_IMAGE container"
  container="wrapt-pinned-catalog-$$-$RANDOM"
  docker run -d --name "$container" --entrypoint sleep "$NODE_IMAGE" infinity >/dev/null
  docker exec "$container" install -d -m 0755 /w/thread/lib /w/thread/layers/anthropic /w/thread/layers/upstream /w/sdk /w/driver
  docker cp "$thread/versions.toml" "$container:/w/thread/versions.toml"
  docker cp "$thread/lib/common.sh" "$container:/w/thread/lib/common.sh"
  for layer in anthropic upstream; do
    docker cp "$thread/layers/$layer/harness.json" "$container:/w/thread/layers/$layer/harness.json"
  done
  docker cp "$thread/layers/anthropic/sdk/package.json" "$container:/w/sdk/package.json"
  docker cp "$thread/layers/anthropic/sdk/package-lock.json" "$container:/w/sdk/package-lock.json"
  docker cp "$thread/agent-driver/package.json" "$container:/w/driver/package.json"
  docker cp "$thread/agent-driver/src" "$container:/w/driver/src"
  docker cp "$work/setup.sh" "$container:/w/setup.sh"
  say "downloading the pinned agents and checking them"
  docker exec -e NPM_CONFIG_UPDATE_NOTIFIER=false "$container" bash /w/setup.sh
  # No network from here on: every listing runs offline.
  for network in $(docker inspect -f '{{range $name, $_ := .NetworkSettings.Networks}}{{$name}} {{end}}' "$container"); do
    docker network disconnect "$network" "$container"
  done
  for agent in "${agents[@]}"; do
    say "listing $agent (no network)"
    docker exec -u node -e HOME=/home/node -e WRAPT_AGENT_SDK_DIR=/w/sdk \
      -e WRAPT_CLAUDE_BINARY=/w/bin/claude -e WRAPT_CODEX_BINARY=/w/bin/codex -e WRAPT_OPENCODE_BINARY=/w/bin/opencode \
      "$container" node --disable-warning=ExperimentalWarning /w/driver/src/main.ts --catalog "$agent" >"$work/$agent.json"
  done
fi

# The merge (node, in a throwaway container with no network): the listings, then the previous file's dropped models
# as retired ones. One agent per line header and one model per line, so a pin bump reads as a short diff.
previous=null
if [ "$FRESH" = 0 ] && [ -s "$OUT" ]; then previous="$(cat "$OUT")"; fi
{
  printf '{"generated_by":"%s","previous":%s,"listings":[' "$GENERATED_BY" "$previous"
  first=1
  for agent in "${agents[@]}"; do
    [ "$first" = 1 ] || printf ','
    first=0
    if [ -s "$work/$agent.json" ]; then cat "$work/$agent.json"; else printf 'null'; fi
  done
  printf ']}'
} >"$work/input.json"
# shellcheck disable=SC2016  # $ and backticks below are JavaScript, not shell
merge='
let input = "";
process.stdin.on("data", chunk => { input += chunk; }).on("end", () => {
  const { generated_by: generatedBy, previous, listings } = JSON.parse(input);
  const order = ["claude", "codex", "opencode"];
  const fields = m => ({ id: m.id, label: m.label, efforts: m.efforts, default_effort: m.default_effort, fast: m.fast });
  const before = previous && previous.generated_by === generatedBy && Array.isArray(previous.agents) ? previous : null;
  const failed = [];
  const agents = order.map((agent, i) => {
    const line = listings[i];
    if (!line || line.v !== 1 || line.agent !== agent || line.error || !Array.isArray(line.models) || line.models.length === 0) {
      failed.push(`${agent}: ${line && line.error ? `${line.error.code}: ${line.error.message}` : "no listing"}`);
      return null;
    }
    const current = line.models.map(fields);
    const ids = new Set(current.map(m => m.id));
    const old = (before?.agents.find(a => a.agent === agent)?.models ?? []).filter(m => !ids.has(m.id));
    // Oldest first: the models retired earlier, then the ones this listing dropped; the oldest go past 300.
    const retired = [...old.filter(m => m.retired === true), ...old.filter(m => m.retired !== true)]
      .map(m => ({ ...fields(m), retired: true })).slice(-300);
    return { agent, version: line.version, default_model: line.default_model, models: [...current, ...retired] };
  });
  if (failed.length > 0) { process.stderr.write(`pinned-catalog: a listing failed, nothing written:\n  ${failed.join("\n  ")}\n`); process.exit(1); }
  const out = [`{"v":1,"generated_by":${JSON.stringify(generatedBy)},"agents":[`];
  agents.forEach((a, i) => {
    out.push(`{"agent":${JSON.stringify(a.agent)},"version":${JSON.stringify(a.version)},"default_model":${JSON.stringify(a.default_model)},"models":[`);
    a.models.forEach((m, j) => out.push(JSON.stringify(m) + (j < a.models.length - 1 ? "," : "")));
    out.push(i < agents.length - 1 ? "]}," : "]}");
  });
  out.push("]}");
  process.stdout.write(out.join("\n") + "\n");
  for (const a of agents) {
    const retired = a.models.filter(m => m.retired).length;
    process.stderr.write(`pinned-catalog: ${a.agent} ${a.version}: ${a.models.length - retired} models, ${retired} retired, default ${a.default_model}\n`);
  }
});'
if [ -n "$IMAGE" ]; then merge_image="$IMAGE"; else merge_image="$NODE_IMAGE"; fi
docker run --rm -i --pull=never --network none --entrypoint node "$merge_image" -e "$merge" <"$work/input.json" >"$work/pinned.json"
mkdir -p "$(dirname "$OUT")"
mv "$work/pinned.json" "$OUT"
say "wrote ${OUT#"$repo"/}"
