#!/usr/bin/env bash
# Rehearsal of a release: a stranger installs Wrapt with the documented commands, uses it, and
# upgrades it. Three upgrades that must fail are tried on the way.
#
# The stranger's computer is a container: Ubuntu 24.04 with a Docker of its own, so the stack inside
# has the default name and the default ports and touches nothing on this computer. In that container
# github.com and ghcr.io lead to a local web server (Caddy, with an authority of its own that only the
# container trusts). It has the files of the release and passes ghcr.io on to a local registry.
# Nothing is uploaded anywhere. Postgres and ClickHouse come from Docker Hub as they do for everybody.
#
# Usage: dev/release-rehearsal.sh <releases> <old version> <new version>
#   <releases>/v<version>/  the files as release.yml attaches them: install.sh, SHA256SUMS and
#                           wrapt-<version>-<target>.tar.gz for the Linux of this machine
#   REGISTRY       the name of a running registry:2 container that has wrapt-sh/wrapt,
#                  wrapt-sh/wrapt-web and wrapt-sh/wrapt-dbt with the two versions as tags
#   REGISTRY_PUSH  where this computer reaches that registry, for example localhost:15055
#   KEEP=1         leave the stranger's computer running at the end
# It needs about 6 GB of memory for Docker and 15 GB of disk. Fictional data only.
# shellcheck disable=SC2016 # the single quotes keep $ for the shell on the other computer
set -euo pipefail

usage="usage: $0 <releases> <old version> <new version>"
releases="$(cd "${1:?$usage}" && pwd)"
old="${2:?$usage}"
new="${3:?$usage}"
: "${REGISTRY:?the name of the registry container}"
: "${REGISTRY_PUSH:?where this computer reaches the registry}"
here="$(cd "$(dirname "$0")" && pwd)"
name=wrapt-rel
broken="$new.broken" # a version whose server changes the database and then stops
noweb="$new.noweb"   # a version without its web image

work="$(mktemp -d)"
remove_all() {
  docker rm -f -v "$name-stranger" "$name-front" >/dev/null 2>&1 || true
  docker volume rm "$name-stranger-docker" >/dev/null 2>&1 || true
  docker network disconnect "$name-internet" "$REGISTRY" >/dev/null 2>&1 || true
  docker network rm "$name-internet" >/dev/null 2>&1 || true
}
cleanup() {
  code=$?
  if [ "${KEEP:-}" != 1 ]; then remove_all; rm -rf "$work"; fi
  exit "$code"
}
trap cleanup EXIT
remove_all # what an earlier run with KEEP=1 left

say() { printf '\n== %s\n' "$*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }

# On the stranger's computer, as an ordinary person in the home folder.
on() { docker exec -i -u sam -w /home/sam -e HOME=/home/sam "$name-stranger" bash -c "$1"; }
# The same with what it printed in $work/out, for a command that has to fail.
on_fails() {
  if on "$1" > "$work/out" 2>&1; then cat "$work/out"; fail "this should have failed: $1"; fi
  cat "$work/out"
}
printed() { grep -qF -- "$1" "$work/out" || fail "the command did not say: $1"; }
# Runs a command that the last message told the person to run; first checks that it did.
as_told() { printed "$1"; echo "\$ $1"; on "$1" 2>&1 | tail -3; }

say "Two more versions that must not work"
docker build -q -t "$REGISTRY_PUSH/wrapt-sh/wrapt:$broken" - >/dev/null <<DOCKERFILE
FROM $REGISTRY_PUSH/wrapt-sh/wrapt:$new
USER 0:0
RUN mv /usr/local/bin/wrapt-server /usr/local/bin/wrapt-server.real \\
 && printf '%s\\n' '#!/bin/sh' '[ "\$1" = serve ] || exec wrapt-server.real "\$@"' 'wrapt-server.real migrate; echo "stopped on purpose" >&2; exit 1' > /usr/local/bin/wrapt-server \\
 && chmod 755 /usr/local/bin/wrapt-server
USER 10001:10001
DOCKERFILE
docker push -q "$REGISTRY_PUSH/wrapt-sh/wrapt:$broken" >/dev/null
again() { docker buildx imagetools create -t "$REGISTRY_PUSH/wrapt-sh/$1:$2" "$REGISTRY_PUSH/wrapt-sh/$1:$new" >/dev/null 2>&1; }
again wrapt-web "$broken"
again wrapt-dbt "$broken"
again wrapt "$noweb"
again wrapt-dbt "$noweb"
ok "$broken and $noweb are in the registry"

say "The internet: github.com with the release $old, and ghcr.io"
docker network create "$name-internet" >/dev/null
docker network connect "$name-internet" "$REGISTRY"
# As on GitHub, "latest" is a redirect to the release that is marked so.
cat > "$work/Caddyfile" <<CADDY
{
	local_certs
	skip_install_trust
}
github.com {
	handle_path /wrapt-sh/wrapt/releases/latest/download/* {
		redir * /wrapt-sh/wrapt/releases/download/v{file./latest/version}{path} 302
	}
	handle_path /wrapt-sh/wrapt/releases/download/* {
		root * /releases
		file_server
	}
}
ghcr.io {
	reverse_proxy $REGISTRY:5000
}
CADDY
mkdir "$work/latest"
chmod 755 "$work" "$work/latest"
publish() { printf '%s' "$1" > "$work/latest/version"; }
publish "$old"
docker run -d --name "$name-front" --network "$name-internet" \
  -v "$releases:/releases:ro" -v "$work/latest:/latest:ro" -v "$work/Caddyfile:/etc/caddy/Caddyfile:ro" \
  caddy:2.10.2 >/dev/null
for _ in $(seq 1 30); do
  docker exec "$name-front" cat /data/caddy/pki/authorities/local/root.crt > "$work/root.crt" 2>/dev/null && break
  sleep 1
done
[ -s "$work/root.crt" ] || { docker logs "$name-front" | tail -5; fail "the local web server has no authority"; }
front="$(docker inspect -f "{{(index .NetworkSettings.Networks \"$name-internet\").IPAddress}}" "$name-front")"

say "The stranger's computer: Ubuntu 24.04 with Docker, and nothing of Wrapt"
docker build -q -t "$name-machine" - >/dev/null <<'DOCKERFILE'
FROM ubuntu:24.04
RUN apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends ca-certificates curl jq openssl iproute2 iptables procps >/dev/null \
 && install -m 0755 -d /etc/apt/keyrings \
 && curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc \
 && echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" > /etc/apt/sources.list.d/docker.list \
 && apt-get update -qq \
 && apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-compose-plugin >/dev/null \
 && useradd -m -s /bin/bash -G docker sam \
 && find /home/sam -mindepth 1 -delete
# A Docker inside a container: its processes leave the root of the control groups first.
CMD ["sh", "-c", "mkdir -p /sys/fs/cgroup/init && for p in $(cat /sys/fs/cgroup/cgroup.procs); do echo $p > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null; done; sed -e 's/ / +/g' -e 's/^/+/' /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control; update-ca-certificates >/dev/null 2>&1; exec dockerd"]
DOCKERFILE

# What the checks below run inside that computer. The two documents name the folder.
mkdir "$work/bin"
cat > "$work/bin/dc" <<'SH'
#!/bin/sh
s=$HOME/.workplace/server
exec docker compose --project-directory "$s" -f "$s/compose.selfhost.yaml" --env-file "$s/.env" "$@"
SH
# What was made on the old version, asked for as the same signed-in person.
cat > "$work/bin/has-everything" <<'SH'
#!/bin/bash
set -euo pipefail
base=http://localhost:8080
get() { curl -fsS -H "Cookie: wrapt_session=$(cat ~/session)" "$base$1" "${@:2}"; }
no() { echo "FAIL: $*" >&2; exit 1; }
[ "$(get /api/v1/bootstrap | jq -r .role)" = admin ] || no "the administrator is signed out"
[ "$(get /api/v1/tasks | jq '[.items[] | select(.title == "Boot check task")] | length')" = 1 ] || no "the task is gone"
id="$(dc exec -T postgres psql -U workplace -d workplace -tAc "select id from files.object where filename = 'logo.png' and status = 'ready'")"
size="$(get "/api/v1/files/$id/content" -L | wc -c)"
[ "$size" -eq 150 ] || no "the file has $size bytes"
parts=
for _ in $(seq 1 30); do
  parts="$(get /api/v1/analytics/parts)"
  jq -e '.store == "ready" and .revenue == "ready" and .collector == "ready"' <<< "$parts" >/dev/null && break
  sleep 2
done
jq -e '.store == "ready" and .revenue == "ready" and .collector == "ready"' <<< "$parts" >/dev/null || no "the analytics parts: $parts"
csrf="$(get /api/v1/bootstrap | jq -r .csrf_token)"
namespace="$(get /api/v1/analytics/properties | jq -r '[.. | objects | select(.slug? // "" | startswith("shop-")) | .slug][0]')"
report="$(curl -fsS -H "Cookie: wrapt_session=$(cat ~/session)" -H "X-CSRF-Token: $csrf" -H "Origin: $base" -H 'Content-Type: application/json' \
  -X POST "$base/api/v1/analytics:query" --data "$(jq -n --arg n "$namespace" \
    '{kind:"web_stats", namespace:$n, range:{from:(now - 86400 | floor | todate), to:(now + 86400 | floor | todate)}}')")"
[ "$(jq '[.series[].pageviews] | add' <<< "$report")" = 1 ] || no "the visit is not in the report: $report"
curl -fsS "$base/" | grep -q '<div id=' || no "the web app is not there"
echo "ok: the administrator, the task, the file, the analytics parts, the visit and the web app are there"
SH
chmod 755 "$work/bin" "$work/bin"/*

docker run -d --privileged --cgroupns private --tmpfs /run --name "$name-stranger" --hostname stranger \
  --network "$name-internet" --add-host "github.com:$front" --add-host "ghcr.io:$front" \
  -e PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/rehearsal \
  -v "$name-stranger-docker:/var/lib/docker" -v "$here:/checks:ro" -v "$work/bin:/rehearsal:ro" \
  -v "$work/root.crt:/usr/local/share/ca-certificates/rehearsal.crt:ro" "$name-machine" >/dev/null
docker_answers() { for _ in $(seq 1 60); do on 'docker info >/dev/null 2>&1' && return; sleep 1; done; fail "no Docker"; }
docker_answers
on 'docker version -f "Docker {{.Server.Version}}, {{.Server.Os}}/{{.Server.Arch}}, image store: "; docker info -f "{{.DriverStatus}}"; docker compose version'
on '! command -v wrapt >/dev/null && [ -z "$(ls -A ~)" ] && [ -z "$(docker images -q)" ]' || fail "the computer is not empty"
ok "no wrapt, an empty home folder, no images"

install='curl -fsSL https://github.com/wrapt-sh/wrapt/releases/latest/download/install.sh | sh -s -- --cli'
path='export PATH="$HOME/.local/bin:$PATH"'
for doc in "$here/../docs/self-hosting.md" "$here/../README.md"; do
  { grep -qF "$install" "$doc" && grep -qF "$path" "$doc"; } || fail "$doc has other commands than this rehearsal"
done
runs() { # runs <version>: the server is ready, and it says so itself
  on 'curl -fsS -o /dev/null http://localhost:8080/api/health/ready' || fail "the server is not ready"
  local got
  got="$(on 'curl -fsS -H "Cookie: wrapt_session=$(cat ~/session)" http://localhost:8080/api/v1/version' | jq -r '.. | .server_version? // empty' | head -1)"
  [ "$got" = "$1" ] || fail "the server says it is $got, expected $1"
  on "dc exec -T server grep -rqF '$1' /app/dist/assets" || fail "the web app is not the one of $1"
  ok "the server is ready and says it is $1, and so does the web app"
}
settings() { on 'sha256sum ~/.workplace/server/.env ~/.workplace/server/*.env ~/.workplace/server/compose.selfhost.yaml'; }

say "Install $old and start it, as docs/self-hosting.md says"
on "$install"
on "$path; wrapt --version; time wrapt server up --with-analytics > ~/up.out" 
on "grep -v 'setup link\|setup code' ~/up.out; docker images"

say "The first administrator signs in, and makes a task, a file, a site and a visit"
on 'EXPECT_ANALYTICS=1 SESSION_FILE=~/session bash /checks/selfhost-boot-check.sh ~/up.out local'
on 'dc exec -T revenue-dbt python - < /checks/selfhost-revenue-check.py'
runs "$old"
on has-everything
before="$(settings)"

say "An upgrade to a version that does not exist"
on_fails "$path; wrapt server upgrade --version 99.0.0"
printed "Nothing has changed: $old keeps running"
[ "$(settings)" = "$before" ] || fail "a settings file changed"
runs "$old"
on has-everything

say "An upgrade to a version without its web image"
on_fails "$path; wrapt server upgrade --version $noweb"
printed "wrapt-web:$noweb"
printed "Nothing has changed: $old keeps running"
[ "$(settings)" = "$before" ] || fail "a settings file changed"
runs "$old"

say "$new is released: the same command installs the newer wrapt"
publish "$new"
on "$install"
on "$path; [ \"\$(wrapt --version)\" = 'wrapt $new' ]" || fail "wrapt is not $new"

say "An upgrade that changes the database and does not come up, and the way back as printed"
on_fails "$path; wrapt server upgrade --version $broken --timeout 60"
printed "did not come up"
on 'dc logs --tail 3 server' || true
s='docker compose --project-directory /home/sam/.workplace/server -f /home/sam/.workplace/server/compose.selfhost.yaml --env-file /home/sam/.workplace/server/.env'
dump="$(sed -n 's/^backup: //p' "$work/out")"
roles="$(sed -n 's/^roles: //p' "$work/out")"
as_told "$s stop server"
as_told "$s up -d postgres"
as_told "$s exec -T postgres dropdb -U workplace --if-exists workplace && $s exec -T postgres createdb -U workplace workplace"
as_told "$s exec -T postgres psql -U workplace -d postgres -f - < $roles"
as_told "$s exec -T postgres pg_restore -U workplace -d workplace --exit-on-error < $dump"
as_told "$s exec -T postgres wrapt-pg-roles provision"
as_told "$s exec -T postgres wrapt-pg-roles verify"
printed "Set WRAPT_VERSION back to $old in /home/sam/.workplace/server/.env"
on "sed -i 's/^WRAPT_VERSION=.*/WRAPT_VERSION=$old/' ~/.workplace/server/.env"
as_told "$s run --rm server wrapt-server privacy restore-tombstones"
printed "Start again: wrapt server up"
on "$path; wrapt server up" | grep -v 'setup link\|setup code'
runs "$old"
on has-everything

say "The upgrade to $new"
on "$path; time wrapt server upgrade" | tee "$work/out"
printed "upgraded: $old -> $new"
runs "$new"
on has-everything
on 'dc exec -T revenue-dbt python - < /checks/selfhost-revenue-check.py'

say "Going back with a command is refused, and the same version says so"
on_fails "$path; wrapt server upgrade --version $old"
printed "$old is older than $new"
runs "$new"
on "$path; wrapt server upgrade" | tee "$work/out"
printed "version: $new (as before)"
runs "$new"

say "The computer restarts, and nobody types a command"
docker restart "$name-stranger" >/dev/null
docker_answers
on 'for _ in $(seq 1 90); do curl -fsS -o /dev/null http://localhost:8080/api/health/ready 2>/dev/null && break; sleep 2; done'
runs "$new"
on has-everything
on "$path; wrapt server up" | grep -v 'setup link\|setup code'
runs "$new"

say "Stop and start"
on "$path; wrapt server down && wrapt server up" | grep -v 'setup link\|setup code'
runs "$new"
on has-everything
on 'docker images; docker system df'
say "The rehearsal of $old and $new passed"
