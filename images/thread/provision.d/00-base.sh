#!/usr/bin/env bash
# 00-base: apt from a pinned Ubuntu snapshot, OS packages, the dev user, /data and /workspace.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"
export DEBIAN_FRONTEND=noninteractive

snapshot="$(version image.apt_snapshot)"
log "apt snapshot $snapshot, architecture $(arch)"

# --- apt: snapshot.ubuntu.com serves amd64 and the ports architectures under one URL ----------
rm -f /etc/apt/sources.list /etc/apt/sources.list.d/ubuntu.sources
cat >/etc/apt/sources.list.d/ubuntu.sources <<SRC
Types: deb
URIs: https://snapshot.ubuntu.com/ubuntu/${snapshot}
Suites: noble noble-updates noble-security noble-backports
Components: main restricted universe multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
SRC
cat >/etc/apt/apt.conf.d/90-wrapt <<'CONF'
Acquire::Retries "20";
Acquire::Retries::Delay "true";
Acquire::Retries::Delay::Maximum "60";
Acquire::http::Timeout "60";
Acquire::https::Timeout "60";
APT::Install-Recommends "false";
APT::Install-Suggests "false";
CONF

# The base image has no CA bundle, and the snapshot only serves https. Bootstrap ca-certificates
# without peer verification; every package is still verified by apt's GPG signatures.
if [ ! -s /etc/ssl/certs/ca-certificates.crt ]; then
  apt_retry apt-get update -o APT::Update::Error-Mode=any -o Acquire::https::Verify-Peer=false -o Acquire::https::Verify-Host=false
  apt_retry apt-get install -y --no-install-recommends -o Acquire::https::Verify-Peer=false -o Acquire::https::Verify-Host=false ca-certificates
fi
apt_update
apt_retry apt-get dist-upgrade -y --no-install-recommends

mapfile -t packages < <(version apt.packages)
apt_install "${packages[@]}"

# fd-find installs `fdfind`; the ADR names the tool `fd`.
ln -sfn /usr/bin/fdfind /usr/local/bin/fd

# UTC, and a UTF-8 locale that needs no locale-gen.
ln -sfn /usr/share/zoneinfo/Etc/UTC /etc/localtime
echo Etc/UTC >/etc/timezone
printf 'LANG=C.UTF-8\n' >/etc/default/locale

# --- dev user: uid 1000, home on the /data volume, passwordless sudo (plan D6) -------------------
if getent passwd ubuntu >/dev/null; then userdel -r ubuntu 2>/dev/null || userdel ubuntu; fi
if getent group ubuntu >/dev/null; then groupdel ubuntu; fi
getent group dev >/dev/null || groupadd -g 1000 dev
# -M: the home directory lives on the /data volume and is created by wrapt-data-init.
getent passwd dev >/dev/null || useradd -u 1000 -g 1000 -d /data/home -M -s /bin/bash -c 'Wrapt dev' dev
# "*" locks password logins but, unlike "!", does not make sshd refuse key and certificate logins.
usermod -p '*' dev
install -m 0440 /dev/null /etc/sudoers.d/90-harness-dev
echo 'dev ALL=(ALL) NOPASSWD:ALL' >/etc/sudoers.d/90-harness-dev
visudo -cf /etc/sudoers.d/90-harness-dev >/dev/null

# --- /data is a mount point supplied at start; /workspace points into it -------------------------
install -d -m 0755 /data
ln -sfn /data/workspace /workspace

# --- SSH: host keys never ship; they are generated at boot (wrapt-ssh-hostkeys.service) --------
rm -f /etc/ssh/ssh_host_*
# sshd is started as a service (see files/etc/ssh/sshd_config.d/00-wrapt.conf), not by socket
# activation, so that ListenAddress 127.0.0.1 applies.

apt_clean
log finished
