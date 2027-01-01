#!/usr/bin/env bash
# p-13-docker (privileged): dockerd runs with data-root /data/docker; dev runs containers; a
# compose stack comes up through the test registry mirror (registry:3 as a Docker Hub proxy).
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"
require_priv

mirror="$(ensure_mirror)" || { t_fail "start the test registry mirror"; t_done; }
c="$(p_start docker)" || { t_fail "start container"; t_done; }
if ! out="$(p_wait_running "$c" 240)"; then t_fail "systemd did not reach running" "$out"; t_done; fi

# Wait for the mirror from inside the thread container (same network).
ready=0
for _ in $(seq 1 30); do
  if docker exec "$c" curl -fsS "http://$mirror/v2/" >/dev/null 2>&1; then ready=1; break; fi
  sleep 2
done
t_eq "the test mirror answers /v2/" "1" "$ready"

# Point docker at the mirror through the start contract, then restart it (the caller's job).
jq -n --arg m "http://$mirror" --arg i "$mirror" '{version: 1, docker: {registry_mirrors: [$m], insecure_registries: [$i]}}' |
  docker exec -i "$c" /usr/local/sbin/wrapt-apply-environment || t_fail "apply-environment with the mirror"
docker exec "$c" systemctl restart docker.service || t_fail "restart docker" "$(p_diag "$c")"
for _ in $(seq 1 30); do docker exec "$c" docker info >/dev/null 2>&1 && break; sleep 2; done

t_check "dockerd is active" docker exec "$c" systemctl is-active docker.service
t_eq "data-root is /data/docker" "/data/docker" "$(docker exec "$c" docker info --format '{{.DockerRootDir}}' 2>&1)"
t_check "data-root is on the /data volume" docker exec "$c" sh -c 'test "$(df --output=target /data/docker | tail -1)" = /data'
t_eq "daemon uses the configured mirror" "http://$mirror/" "$(docker exec "$c" docker info --format '{{index .RegistryConfig.Mirrors 0}}' 2>&1)"
t_eq "a registry on localhost may use plain HTTP, as without a mirror" "true true" "$(docker exec "$c" docker info --format '{{json .RegistryConfig.InsecureRegistryCIDRs}}' 2>&1 | jq -r '"\(index("127.0.0.0/8") != null) \(index("::1/128") != null)"')"
t_eq "docker server version matches versions.toml" "$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version docker.engine')" "$(docker exec "$c" docker version --format '{{.Server.Version}}' 2>&1)"
t_eq "compose version matches versions.toml" "$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version docker.compose')" "$(docker exec -u dev "$c" docker compose version --short 2>&1 | sed 's/^v//')"
t_check "buildx version matches versions.toml" docker exec -u dev "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; docker buildx version | grep -F "$(version docker.buildx)"'

img=busybox@sha256:bdf57e528e45e4433820e045b29b4597825a1c9e38353532d90a01445013f82e
t_eq "dev runs a container (docker group, no sudo)" "hello-from-dev" "$(docker exec -u dev "$c" docker run --rm "$img" echo hello-from-dev 2>&1 | tail -1)"

docker cp "$TESTS_DIR/fixtures/compose-sample" "$c:/tmp/compose-sample" && docker exec "$c" chown -R dev:dev /tmp/compose-sample
t_check "docker compose up -d" docker exec -u dev "$c" docker compose -f /tmp/compose-sample/compose.yaml up -d
t_eq "the compose service is running" "1" "$(docker exec -u dev "$c" docker compose -f /tmp/compose-sample/compose.yaml ps --status running -q | wc -l | tr -d ' ')"
sleep 2
t_check "the service printed its marker" docker exec -u dev "$c" sh -c 'docker compose -f /tmp/compose-sample/compose.yaml logs web | grep -q sample-ready'
catalog="$(docker exec "$c" curl -fsS "http://$mirror/v2/_catalog" 2>&1)"
t_check "the mirror's catalog lists library/busybox (pulled through the mirror): $catalog" jq -e '.repositories | index("library/busybox")' <<<"$catalog"
t_check "docker compose down" docker exec -u dev "$c" docker compose -f /tmp/compose-sample/compose.yaml down

t_done
