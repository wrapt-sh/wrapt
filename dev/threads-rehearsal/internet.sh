#!/usr/bin/env bash
# The internet of dev/threads-rehearsal.sh. Runs as root on each of the stranger's computers, once.
# Usage: internet.sh [<name>/<address>...]: names of the stranger's own computers
#
# A few names lead to programs in /opt/internet, in a network of their own (203.0.113.10, an address
# for documentation): github.com has the release and passes everything else on to the real one,
# ghcr.io is a registry with the images, and api.openai.com and api.anthropic.com are the stand-in of
# images/thread/tests. Every other name is the real one. It is done by the name server and not in
# /etc/hosts, so that containers get the same answers. It gives no IPv6 address, which would lead past
# the stand-ins.
set -euo pipefail
dir=/opt/internet
# The name server this computer had. Asked once, because the next lines replace it.
[ -s "$dir/upstream" ] || resolvectl dns | grep -oE '[0-9]+(\.[0-9]+){3}' | head -n 1 > "$dir/upstream"
upstream="$(cat "$dir/upstream")"

install -m 0644 "$dir/root.crt" /usr/local/share/ca-certificates/rehearsal.crt
update-ca-certificates >/dev/null 2>&1
command -v dnsmasq >/dev/null || { apt-get update -qq; DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1 apt-get install -y -qq dnsmasq-base >/dev/null; }

cat > "$dir/up.sh" <<UP
#!/bin/sh
# At every start of the computer, before Docker.
set -e
ip netns add internet
ip link add internet0 type veth peer name eth0 netns internet
ip addr add 203.0.113.1/24 dev internet0
ip link set internet0 up
ip -n internet link set lo up
ip -n internet addr add 203.0.113.10/24 dev eth0
ip -n internet link set eth0 up
ip -n internet route add default via 203.0.113.1
sysctl -q net.ipv4.ip_forward=1
iptables -t nat -A POSTROUTING -s 203.0.113.0/24 ! -d 203.0.113.0/24 -j MASQUERADE
# Docker lets through what this chain accepts, and keeps the chain when it is there already.
iptables -N DOCKER-USER 2>/dev/null || true
iptables -I DOCKER-USER -i internet0 -j ACCEPT
iptables -I DOCKER-USER -o internet0 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
UP
# What runs in that network asks the real name server.
mkdir -p /etc/netns/internet
echo "nameserver $upstream" > /etc/netns/internet/resolv.conf

cat > "$dir/Caddyfile" <<'CADDY'
{
	admin off
	storage file_system /opt/internet/caddy
	skip_install_trust
	pki {
		ca local {
			root {
				cert /opt/internet/root.crt
				key /opt/internet/root.key
			}
		}
	}
	local_certs
}
github.com {
	handle_path /wrapt-sh/wrapt/releases/latest/download/* {
		redir * /wrapt-sh/wrapt/releases/download/v{file./opt/internet/latest}{path} 302
	}
	handle_path /wrapt-sh/wrapt/releases/download/* {
		root * /opt/internet/releases
		file_server
	}
	handle {
		reverse_proxy https://github.com {
			header_up Host github.com
		}
	}
}
ghcr.io {
	reverse_proxy 127.0.0.1:5000
}
api.openai.com, api.anthropic.com {
	# The stand-in speaks plain HTTP; this is the answer on which Codex goes on without WebSockets.
	@websocket header Upgrade websocket
	respond @websocket 426
	reverse_proxy 127.0.0.1:8080 {
		flush_interval -1
	}
}
CADDY
cat > "$dir/registry.yml" <<'REGISTRY'
version: 0.1
storage:
  filesystem:
    rootdirectory: /opt/internet/registry
http:
  addr: 127.0.0.1:5000
REGISTRY

# From now on this computer, and every container on it, asks the name server below. Written before the
# services start: each of them gets the real one mounted over this file.
rm -f /etc/resolv.conf
echo 'nameserver 203.0.113.10' > /etc/resolv.conf
# The name of the computer itself came from the server that is not asked any more; sudo looks it up.
echo "127.0.1.1 $(hostname)" >> /etc/hosts

service() { # service <name> <command>
  cat > "/etc/systemd/system/internet-$1.service" <<UNIT
[Unit]
Description=Rehearsal, the internet: $1
Requires=internet.service
After=internet.service
[Service]
NetworkNamespacePath=/run/netns/internet
BindReadOnlyPaths=/etc/netns/internet/resolv.conf:/etc/resolv.conf
ExecStart=$2
Restart=on-failure
[Install]
WantedBy=multi-user.target
UNIT
}
cat > /etc/systemd/system/internet.service <<UNIT
[Unit]
Description=Rehearsal, the internet
After=network-online.target
Wants=network-online.target
Before=docker.service
[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh $dir/up.sh
[Install]
WantedBy=multi-user.target
UNIT
service names "$(command -v dnsmasq) --keep-in-foreground --conf-file=/dev/null --no-hosts --no-resolv --filter-AAAA --listen-address=203.0.113.10 --bind-interfaces --server=$upstream --address=/github.com/ghcr.io/api.openai.com/api.anthropic.com/203.0.113.10${*/#/ --address=/}"
service web "$dir/bin/caddy run --adapter caddyfile --config $dir/Caddyfile"
service registry "$dir/bin/registry serve $dir/registry.yml"
service vendors "$dir/bin/node $dir/mock-llm/server.mjs --port 8080 --record $dir/requests.jsonl --scenarios $dir/scenarios"
systemctl daemon-reload
systemctl enable -q --now internet.service internet-names internet-web internet-registry internet-vendors
