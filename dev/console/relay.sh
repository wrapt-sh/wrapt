#!/usr/bin/env bash
# Shared by plane-up and console-gateway.sh relay-up through threads-vm.sh.
# Uses AG2's require_docker, vm_docker, ensure_plane_network and resolve_host_ip.

relay_up() {
    local networks attached network config
    local image='haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b'
    local alias="tunnel.${WRAPT_THREADS_VM_DOMAIN:-sb.wrapt.example}"
    require_docker
    ensure_plane_network
    if vm_docker container inspect workplace-tunnel >/dev/null 2>&1; then
        vm_docker start workplace-tunnel
    else
        resolve_host_ip
        config=$(cat <<'HAPROXY'
global
    log stdout format raw local0
defaults
    mode tcp
    timeout connect 10s
    timeout client 1h
    timeout server 1h
frontend tunnel
    bind :443
    default_backend gateway
backend gateway
    server mac host.lima.internal:8091
HAPROXY
        )
        # A detached Docker run does not attach stdin. Pass the public config as
        # one argument, without interpolation into shell code or a Mac mount.
        # shellcheck disable=SC2016 # $1 belongs to the container's shell.
        vm_docker run --detach --name workplace-tunnel --restart unless-stopped \
            --label harness.managed=true --label harness.kind=plane \
            --network name=harness-plane-out,gw-priority=10 --network-alias "$alias" \
            --sysctl net.ipv4.ip_unprivileged_port_start=443 \
            --add-host "host.lima.internal:$HOST_IP" --entrypoint /bin/sh "$image" \
            -ec 'printf "%s\n" "$1" > /tmp/haproxy.cfg; exec haproxy -W -db -f /tmp/haproxy.cfg' sh "$config"
    fi
    # AG2 labels per-machine internal networks harness.kind=machine. New
    # networks use the local provider's configurable plane attachment hook.
    networks=$(vm_docker network ls --filter label=harness.managed=true --filter label=harness.kind=machine --format '{{.Name}}')
    # shellcheck disable=SC2016 # Docker Go template, not shell expansion.
    attached=$(vm_docker container inspect workplace-tunnel --format '{{range $name, $_ := .NetworkSettings.Networks}}{{println $name}}{{end}}')
    while IFS= read -r network; do
        [ -n "$network" ] || continue
        if ! grep -Fxq -- "$network" <<< "$attached"; then
            vm_docker network connect --alias "$alias" "$network" workplace-tunnel
        fi
    done <<< "$networks"
}

relay_down() {
    require_docker
    if vm_docker container inspect workplace-tunnel >/dev/null 2>&1; then
        vm_docker rm --force --volumes workplace-tunnel
    fi
}
