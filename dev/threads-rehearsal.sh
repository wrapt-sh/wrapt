#!/usr/bin/env bash
# Rehearsal of threads in a release: a stranger installs Wrapt and a runner on Ubuntu with the
# documented commands, and then agents work there: a thread and a loop with Claude Code, and a thread
# and a loop with Codex. In the first thread the person also uses the terminal.
#   MACHINES=1  both on one computer. After a restart of the computer it goes on.
#   MACHINES=2  the runner on a computer of its own, and Wrapt under the address https://wrapt.example.
#               The certificate is Caddy's own; the two computers trust it like a public one.
#
# The stranger's computers are virtual machines of Lima. On them github.com has the files of the release,
# ghcr.io is a registry with its images, and api.anthropic.com and api.openai.com are the stand-in of
# images/thread/tests, so no real account is needed (dev/threads-rehearsal/internet.sh). Everything
# else comes from where it comes from for everybody: Docker, Ubuntu's packages, Postgres and the
# agents' own programs. Nothing is uploaded anywhere.
#
# Usage: dev/threads-rehearsal.sh <releases> <version>
#   <releases>/v<version>/  the files as release.yml attaches them: install.sh, SHA256SUMS and the
#                           archives of wrapt and wrapt-sandbox for Linux on this kind of processor
#   SERVER, WEB, THREAD     the images wrapt, wrapt-web and wrapt-thread as they are on this computer
#   MACHINES                1 (the default) or 2, see above
#   NAME                    the name of the virtual machine (default wrapt-threads-rehearsal). With two
#                           machines the second one is <NAME>-runner
#   REGISTRY_PORT           a free port of this computer for that registry (default 15057)
#   KEEP=1                  leave the stranger's computers running at the end. The next run with this
#                           NAME deletes them
# It deletes only what it made itself: its machines and its registry carry a mark. When something without
# the mark has the name already, it stops. threads-rehearsal/test-threads-rehearsal.sh checks that.
#
# Each virtual machine takes 8 GB of memory and up to 40 GB of disk. With one machine it takes about 25
# minutes, 18 of them for the restart, and with two about 10. It has run on a Mac with an Arm processor; the
# image for Intel and AMD is in machine.yaml, but nobody has tried it yet. Fictional data only.
#
# The images on the stranger's computer are copies with two additions: they trust the certificates of
# that internet, and the server gets the address of this thread image in a variable, which goes before
# the one in its configuration.
# shellcheck disable=SC2016 # the single quotes keep $ for the shell on the other computer
set -euo pipefail

usage="usage: $0 <releases> <version>"
releases="$(cd "${1:?$usage}" && pwd)"
version="${2:?$usage}"
: "${SERVER:?the image wrapt}" "${WEB:?the image wrapt-web}" "${THREAD:?the image wrapt-thread}"
here="$(cd "$(dirname "$0")" && pwd)"
name="${NAME:-wrapt-threads-rehearsal}"
port="${REGISTRY_PORT:-15057}"
case "${MACHINES:-1}" in
  1) runner="$name" machines="$name" address=host.docker.internal base=http://localhost:8080 ;;
  2) runner="$name-runner" machines="$name $name-runner" address=runner.example base=https://wrapt.example ;;
  *) echo "MACHINES is 1 or 2" >&2; exit 2 ;;
esac
[ -s "$releases/v$version/SHA256SUMS" ] || { echo "no release in $releases/v$version" >&2; exit 2; }

# The mark is a file in the folder of a machine and a label on the registry. It names the run.
run="$(date +%Y%m%d%H%M%S)-$$"
mark=wrapt-threads-rehearsal
exists() { grep -Fxq -- "$1" <<<"$(limactl list -q)"; }
mark_file() { echo "$(limactl list --format '{{.Dir}}' "$1" 2>/dev/null)/$mark"; }
made_by() { cat "$(mark_file "$1")" 2>/dev/null || true; }
registry_made_by() { docker inspect -f "{{index .Config.Labels \"$mark\"}}" "$name-registry" 2>/dev/null; }
free() { # free <what> <its mark>: stops when it is somebody else's, or of a run that still needs it
  [ -n "$2" ] || { echo "There is $1 already, and this script did not make it. Choose another NAME." >&2; exit 2; }
  ! kill -0 "${2##*-}" 2>/dev/null || { echo "The run that made $1 is still going. Choose another NAME." >&2; exit 2; }
}
for machine in $machines; do
  if exists "$machine"; then free "a virtual machine $machine" "$(made_by "$machine")"; fi
done
if left="$(registry_made_by)"; then free "a container $name-registry" "$left"; fi

work="$(mktemp -d)"
cleanup() {
  code=$?
  if [ "$(registry_made_by)" = "$run" ]; then docker rm -f -v "$name-registry" >/dev/null 2>&1 || true; fi
  for machine in $machines; do
    if [ "${KEEP:-}" != 1 ] && [ "$(made_by "$machine")" = "$run" ]; then limactl delete -f "$machine" >/dev/null 2>&1 || true; fi
  done
  rm -rf "$work"
  exit "$code"
}
trap cleanup EXIT
# What an earlier run left.
for machine in $machines; do if [ -n "$(made_by "$machine")" ]; then limactl delete -f "$machine" >/dev/null 2>&1; fi; done
if [ -n "$left" ]; then docker rm -f -v "$name-registry" >/dev/null; fi

say() { printf '\n== %s\n' "$*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }
machine="$name" # the computer that root and on use
root() { limactl shell --workdir / "$machine" sudo "$@"; }
# As an ordinary person in the home folder: on the computer with Wrapt, and there, where the runner is.
on() { printf '%s' "$1" | root -u sam -H WRAPT="$base" sh -c 'cat > "$HOME/.step"; cd; PATH="$HOME/.local/bin:$PATH" exec bash -eo pipefail "$HOME/.step" < /dev/null'; }
there() { machine="$runner" on "$1"; }
start() { # start <limactl command...>: with its words only when it fails
  "$@" >"$work/lima" 2>&1 || { cat "$work/lima"; fail "a computer does not start"; }
}

say "The images, in a registry"
for image in registry:3 caddy:2.10.2 node:24-trixie-slim; do docker pull -q "$image" >/dev/null; done
docker run -d --name "$name-registry" --label "$mark=$run" -p "127.0.0.1:$port:5000" registry:3 >/dev/null
registry="localhost:$port/wrapt-sh"
mkdir -p "$work/net/bin" "$work/copy"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 -subj "/CN=Wrapt rehearsal" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" \
  -keyout "$work/net/root.key" -out "$work/net/root.crt" 2>/dev/null
cp "$work/net/root.crt" "$work/copy/"
docker build -q -t "$registry/wrapt-thread:$version" -f - "$work/copy" >/dev/null <<DOCKERFILE
FROM $THREAD
COPY root.crt /usr/local/share/ca-certificates/rehearsal.crt
RUN update-ca-certificates && for f in /etc/wrapt/environment.base /etc/environment; do \\
  echo NODE_EXTRA_CA_CERTS=/usr/local/share/ca-certificates/rehearsal.crt >> \$f; done
DOCKERFILE
docker push -q "$registry/wrapt-thread:$version" >/dev/null
digest="$(docker buildx imagetools inspect "$registry/wrapt-thread:$version" --format '{{.Manifest.Digest}}')"
docker build -q -t "$registry/wrapt:$version" -f - "$work/copy" >/dev/null <<DOCKERFILE
FROM $SERVER
USER 0:0
COPY root.crt /usr/local/share/ca-certificates/rehearsal.crt
RUN update-ca-certificates
ENV WRAPT__THREADS__PAIRING__THREAD_IMAGE=ghcr.io/wrapt-sh/wrapt-thread:$version@$digest
USER 10001:10001
DOCKERFILE
docker push -q "$registry/wrapt:$version" >/dev/null
docker tag "$WEB" "$registry/wrapt-web:$version"
docker push -q "$registry/wrapt-web:$version" >/dev/null
docker image rm "$registry/wrapt:$version" "$registry/wrapt-web:$version" "$registry/wrapt-thread:$version" >/dev/null
ok "wrapt, wrapt-web and wrapt-thread@$digest"

say "The stranger's computers and their internet"
program() { # program <image> <path>
  local c; c="$(docker create "$1")"; docker cp -q "$c:$2" "$work/net/bin/"; docker rm "$c" >/dev/null
}
program caddy:2.10.2 /usr/bin/caddy
program registry:3 /bin/registry
program node:24-trixie-slim /usr/local/bin/node
cp -R "$here/../images/thread/tests/mock-llm" "$here/threads-rehearsal/scenarios" "$here/threads-rehearsal/internet.sh" \
  "$here/threads-rehearsal/terminal.mjs" "$work/net/"
mkdir -p "$work/net/releases"
cp -R "$releases/v$version" "$work/net/releases/"
printf %s "$version" > "$work/net/latest"
network=() names=''
[ "$runner" = "$name" ] || network=(--network lima:user-v2)
for machine in $machines; do
  start limactl create --tty=false --name "$machine" ${network[@]+"${network[@]}"} "$here/threads-rehearsal/machine.yaml"
  echo "$run" > "$(mark_file "$machine")"
  start limactl start --tty=false "$machine"
done
if [ "$runner" != "$name" ]; then
  ip() { machine="$1" root ip -4 route get 1.1.1.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p'; }
  names="wrapt.example/$(ip "$name") runner.example/$(ip "$runner")"
fi
for machine in $machines; do
  root mkdir -p /opt/internet
  COPYFILE_DISABLE=1 tar --no-xattrs -C "$work/net" -cf - . | root tar --no-same-owner -C /opt/internet -xf -
  docker cp -q "$name-registry:/var/lib/registry" - | root tar --no-same-owner -C /opt/internet -xf -
  # shellcheck disable=SC2086 # one word for each name
  root bash /opt/internet/internet.sh $names
  root bash -s <<'SETUP'
set -e
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
useradd -m -s /bin/bash sam
echo 'sam ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/sam
apt-get update -qq && apt-get install -y -qq ca-certificates curl jq >/dev/null 2>&1
SETUP
done
machine="$name"
root sh -c 'cat > /usr/local/bin/person && chmod 755 /usr/local/bin/person' < "$here/threads-rehearsal/person.sh"
# Docker as its documentation installs it, in the newest version: the runner's installer changes it.
root bash -s <<'SETUP'
set -e
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1
install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" > /etc/apt/sources.list.d/docker.list
apt-get update -qq
apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin >/dev/null 2>&1
usermod -aG docker sam
SETUP
ok "Ubuntu 24.04 with Docker $(on "docker version -f '{{.Server.Version}}'")"

say "Wrapt, with the documented commands"
on 'curl -fsSL https://github.com/wrapt-sh/wrapt/releases/latest/download/install.sh | sh -s -- --cli'
[ "$(on 'wrapt --version')" = "wrapt $version" ] || fail "not $version"
if [ "$runner" = "$name" ]; then
  on 'wrapt server up > up.txt'
else
  on 'wrapt server up --domain wrapt.example --home-network > up.txt'
  certificate="$(on 'docker compose -p workplace exec -T caddy cat /data/caddy/pki/authorities/local/root.crt')"
  for machine in $machines; do
    root sh -c 'cat > /usr/local/share/ca-certificates/wrapt.crt && update-ca-certificates >/dev/null 2>&1' <<<"$certificate"
  done
  machine="$name"
fi
on 'person setup up.txt'

say "The runner, with the command that Wrapt shows"
kept() { on 'docker inspect -f "{{.Name}} {{.Id}}" $(docker ps -q --filter label=com.docker.compose.project) | sort'; }
before="$(kept)"
install() { there 'script -qec "bash command.txt" install.txt >/dev/null' || { there 'tail -n 40 install.txt'; fail "the installation of the runner"; }; }
command="$(on 'person command')"
echo "$command"
there "cat > command.txt <<'COMMAND'
$command
COMMAND"
install
[ "$(kept)" = "$before" ] || fail "the installation of the runner replaced Wrapt's own containers"
ok "installed, with Docker $(there "sudo docker version -f '{{.Server.Version}}'")"
shown="$(there 'sudo wrapt-sandbox runner status')"
code="$(sed -n 's/^pairing code: \([^ ]*\).*/\1/p' <<<"$shown")"
fingerprint="$(sed -n 's/^fingerprint: //p' <<<"$shown")"
if [ -z "$code" ] || [ -z "$fingerprint" ]; then fail "the machine shows no code: $shown"; fi
on "person pair $address '$code' '$fingerprint' && person accounts"

# The agent says that it wrote the note; this looks whether it did.
note() { # note <TH-n>
  there "sudo docker exec \$(sudo docker ps -q --filter name=-m-$(tr '[:upper:]' '[:lower:]' <<<"$1")-) cat /data/workspace/note.txt" | grep -qx 'written by an agent' \
    || fail "$1 has no note"
  ok "$1 has written its note"
}
agents="claude codex"
for agent in $agents; do
  say "A thread and a loop with $agent"
  on "person thread $agent"
  note "$(on "cat rehearsal/thread.$agent")"
  # One Codex login serves one thread at a time, so its thread ends before the loop.
  [ "$agent" != codex ] || on 'person finish "$(cat rehearsal/thread.codex)"'
  on "person loop $agent"
done

say "The terminal of the first thread"
on 'person terminal "$(cat rehearsal/thread.claude)"'

if [ "$runner" = "$name" ]; then
  say "The computer restarts"
  start limactl stop "$name"
  start limactl start --tty=false "$name"
  on 'for i in $(seq 60); do curl -fsS -o /dev/null "$WRAPT/api/health/ready" 2>/dev/null && break; sleep 2; done; person online'
  # A restarted runner gets its threads back when the lease of the former one is over: 90 seconds and
  # then 16 minutes (crates/modules/threads/impl/src/runner/lease.rs).
  on 'SECONDS_FOR_A_THREAD=1300 person thread codex && person again "$(cat rehearsal/thread.claude)"'
fi

say "The same command once more, as for an update"
install
on 'person online && person again "$(cat rehearsal/thread.claude)" && person terminal "$(cat rehearsal/thread.claude)"'

say "Done: agents work on what was set up from release files"
