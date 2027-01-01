#!/bin/bash
# Runs only inside the guest; the template embeds this exact script.
set -eux -o pipefail
command -v docker >/dev/null 2>&1 && exit 0
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y ca-certificates curl gnupg
install -m 0755 -d /etc/apt/keyrings
curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
# Trust only Docker's expected signing key, scoped to this apt repository.
gpg --show-keys --with-colons /etc/apt/keyrings/docker.asc | grep -q '^fpr:::::::::9DC858229FC7DD38854AE2D88D81803C0EBFCD88:'
echo "deb [arch=arm64 signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" > /etc/apt/sources.list.d/docker.list
apt-get update
V='5:29.10.2-1~ubuntu.24.04~noble'
# The versions of the thread image (images/thread/versions.toml); docker-versions.test.mjs compares them.
apt-get install -y "docker-ce=$V" "docker-ce-cli=$V" "containerd.io=2.4.3-1~ubuntu.24.04~noble" "docker-buildx-plugin=0.39.1-1~ubuntu.24.04~noble"
mkdir -p /etc/docker
# The label lets the provider reject other daemons. No TCP listener is added.
# Keep thread subnets away from Lima's 192.168.5.0/24; bound logs use local.
cat > /etc/docker/daemon.json <<'JSON'
{"labels": ["harness.threads-vm=true"], "default-address-pools": [{"base": "10.210.0.0/16", "size": 24}], "log-driver": "local"}
JSON
systemctl restart docker
