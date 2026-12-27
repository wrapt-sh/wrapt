#!/usr/bin/env bash
# u-11-layout: OS layer, dev user, /data layout after wrapt-data-init, OS tools on PATH.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

c="$(u_start layout)" || { t_fail "start container"; t_done; }

t_eq "Ubuntu 24.04" "24.04" "$(docker exec "$c" sh -c '. /etc/os-release; echo $VERSION_ID')"
t_eq "arch is arm64 or amd64" "ok" "$(docker exec "$c" sh -c 'case $(dpkg --print-architecture) in arm64|amd64) echo ok;; esac')"

# dev user
t_eq "dev uid:gid 1000:1000" "1000:1000" "$(docker exec "$c" id -u dev):$(docker exec "$c" id -g dev)"
t_eq "dev home is /data/home" "/data/home" "$(docker exec "$c" getent passwd dev | cut -d: -f6)"
t_eq "dev shell is bash" "/bin/bash" "$(docker exec "$c" getent passwd dev | cut -d: -f7)"
t_check "dev is in group docker" docker exec "$c" sh -c 'id -nG dev | tr " " "\n" | grep -qx docker'
t_check "Ubuntu's ubuntu user is gone" docker exec "$c" sh -c '! getent passwd ubuntu && ! getent group ubuntu'
t_check "dev has passwordless sudo" docker exec -u dev "$c" sudo -n true
t_eq "sudo makes dev root" "0" "$(docker exec -u dev "$c" sudo -n id -u)"
t_check "root login is not password-based (no usable password hash for dev)" docker exec "$c" sh -c '[ "$(getent shadow dev | cut -d: -f2)" = "*" ]'

# /workspace and /data layout
t_eq "/workspace -> /data/workspace" "/data/workspace" "$(docker exec "$c" readlink /workspace)"
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare (tmpfiles + wrapt-data-init)" "$(u_prepare "$c" 2>&1)"
t_eq "/data/workspace owner dev:dev" "dev:dev" "$(docker exec "$c" stat -c '%U:%G' /data/workspace)"
t_eq "/data/home owner dev:dev" "dev:dev" "$(docker exec "$c" stat -c '%U:%G' /data/home)"
t_eq "/data/docker exists, owner root" "root:root" "$(docker exec "$c" stat -c '%U:%G' /data/docker)"
t_eq "codex auth.json is a symlink into /run/wrapt/codex-auth" "/run/wrapt/codex-auth/auth.json" "$(docker exec "$c" readlink /data/home/.codex/auth.json)"
t_check "no credential was written (auth.json target absent)" docker exec "$c" sh -c '! test -e /run/wrapt/codex-auth/auth.json'
t_eq "/run/wrapt/codex-auth is dev 0700" "dev:dev 700" "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt/codex-auth)"
t_check "/run/wrapt/ssh and threadd-stub exist" docker exec "$c" sh -c 'test -d /run/wrapt/ssh && test -d /run/wrapt/threadd-stub'
t_eq "/run/wrapt permits dev's tmux socket, with sticky ownership" "root:dev 1775" "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt)"
t_eq "threadd runtime directory is root:dev 0750" "root:dev 750" "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt/threadd)"
t_eq "tunnel credentials directory is root 0700" "root:root 700" "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt/tunnel)"
for f in /usr/local/bin/wrapt-threadd /usr/local/lib/wrapt/ssh-session /usr/local/lib/wrapt/shims/claude /usr/local/lib/wrapt/shims/codex; do
  t_eq "$f is root-owned 0755" "root:root 755" "$(docker exec "$c" stat -c '%U:%G %a' "$f")"
done
t_eq "the daemon is an ELF binary, with the shell stub removed" "7f454c46" "$(docker exec "$c" od -An -tx1 -N4 /usr/local/bin/wrapt-threadd | tr -d ' \n')"
t_check "threadd unit is installed and enabled" docker exec "$c" systemctl is-enabled wrapt-threadd.service
t_eq "threadd uses serve defaults" "ExecStart=/usr/local/bin/wrapt-threadd serve" "$(docker exec "$c" grep '^ExecStart=' /etc/systemd/system/wrapt-threadd.service)"
t_fails "no early EnvironmentFile dependency" docker exec "$c" grep -q '^EnvironmentFile=' /etc/systemd/system/wrapt-threadd.service
t_check "dev can write to /workspace" dev_exec "$c" sh -c 'touch /workspace/.w && rm /workspace/.w'
t_check "wrapt-data-init is idempotent" docker exec "$c" /usr/local/sbin/wrapt-data-init
t_eq "symlink still intact after the second run" "/run/wrapt/codex-auth/auth.json" "$(docker exec "$c" readlink /data/home/.codex/auth.json)"
# A regular auth.json on /data (a leaked credential) is replaced by the symlink, never kept.
docker exec "$c" sh -c 'rm /data/home/.codex/auth.json; echo FICTIONAL > /data/home/.codex/auth.json'
docker exec "$c" /usr/local/sbin/wrapt-data-init >/dev/null 2>&1
t_check "a regular auth.json is scrubbed back to the symlink" docker exec "$c" sh -c 'test -L /data/home/.codex/auth.json'

# tmux and the OS tools
tmux_v="$(docker exec -u dev "$c" tmux -V | awk '{print $2}')"
t_check "tmux >= 3.4 (found $tmux_v)" sh -c "[ \"\$(printf '%s\n3.4\n' '$tmux_v' | sort -V | head -1)\" = 3.4 ]"
for t in systemctl tmux sshd ssh git git-lfs gh jq yq rg fd curl make just gcc g++ cmake pkg-config unzip chronyd docker sudo; do
  t_check "$t on PATH for dev" docker exec -u dev "$c" sh -c "command -v $t"
done
t_check "libssl-dev installed" docker exec "$c" sh -c 'pkg-config --exists openssl'
t_check "docker compose plugin" docker exec -u dev "$c" docker compose version
t_check "docker buildx plugin" docker exec -u dev "$c" docker buildx version

# versions.toml vs what is installed vs image.json
for pair in "gh:tools.gh.version:gh --version" "yq:tools.yq.version:yq --version" "just:tools.just.version:just --version"; do
  IFS=: read -r tool key cmd <<<"$pair"
  want="$(docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version $key")"
  t_check "$tool $want is installed" docker exec "$c" bash -c "$cmd | grep -F '$want'"
  t_eq "image.json records $tool" "$want" "$(docker exec "$c" jq -r ".tools.$tool" /etc/wrapt/image.json)"
done
dv="$(docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version docker.engine")"
t_check "docker engine package $dv installed" docker exec "$c" sh -c "dpkg-query -W -f='\${Version}' docker-ce | grep -F ':$dv-'"
t_eq "image.json records docker" "$dv" "$(docker exec "$c" jq -r '.tools.docker' /etc/wrapt/image.json)"
t_eq "image.json image name" "wrapt-thread" "$(docker exec "$c" jq -r '.image' /etc/wrapt/image.json)"
t_check "image.json has version, channel, arch, commit, base, apt_snapshot" docker exec "$c" jq -e '.version and .channel and .arch and .commit and .base and .apt_snapshot' /etc/wrapt/image.json
t_eq "apt snapshot is the pinned one" "$(docker exec "$c" bash -c '. /usr/local/lib/wrapt/lib/common.sh; version image.apt_snapshot')" "$(docker exec "$c" jq -r .apt_snapshot /etc/wrapt/image.json)"
t_check "apt sources use the snapshot" docker exec "$c" sh -c 'grep -rq snapshot.ubuntu.com/ubuntu/ /etc/apt/sources.list.d/'

# --- container-only masks ---------------------------------------------------------
lib=/usr/local/lib/wrapt/lib/common.sh
units_vm="$(docker exec "$c" env -u container bash -c ". $lib; units_to_mask")"
units_ct="$(docker exec "$c" env container=docker bash -c ". $lib; units_to_mask")"
t_eq "outside a container the mask list keeps apt-daily.timer, motd-news.timer and e2scrub_all.timer" "3" "$(grep -cxE 'apt-daily.timer|motd-news.timer|e2scrub_all.timer' <<<"$units_vm")"
for u in systemd-networkd.service systemd-udevd.service systemd-remount-fs.service getty@.service; do
  t_eq "outside a container $u is not masked" "0" "$(grep -cxF "$u" <<<"$units_vm")"
  t_eq "in a container $u is masked" "1" "$(grep -cxF "$u" <<<"$units_ct")"
done
t_eq "every unit masked outside a container is masked in a container too" "" "$(comm -23 <(sort <<<"$units_vm") <(sort <<<"$units_ct"))"
for u in systemd-networkd.service systemd-udevd.service systemd-remount-fs.service getty@.service apt-daily.timer; do
  t_eq "the image (an OCI build) has $u masked" "/dev/null" "$(docker exec "$c" readlink "/etc/systemd/system/$u")"
done

# Pre-rename names resolve for one release (ADR-0113, ADR-0124, removed in WR3): the directories are
# the `wrapt` ones and the old names are links to them. CI runs this case; it cannot run without an
# image build.
t_eq "the old CLI name is a link to wrapt" "wrapt" "$(docker exec "$c" readlink /usr/local/bin/harness)"
t_eq "the second old CLI name is a link to wrapt" "wrapt" "$(docker exec "$c" readlink /usr/local/bin/wp)"
for d in /usr/local/lib /etc; do
  t_check "$d/wrapt is a real directory" docker exec "$c" sh -c "test -d $d/wrapt && ! test -L $d/wrapt"
  t_eq "$d/workplace resolves to the directory the image uses" "$(docker exec "$c" readlink -f "$d/wrapt")" "$(docker exec "$c" readlink -f "$d/workplace")"
  t_eq "$d/harness resolves to the directory the image uses" "$(docker exec "$c" readlink -f "$d/wrapt")" "$(docker exec "$c" readlink -f "$d/harness")"
done
t_check "the versions file is reachable through the old library path" docker exec "$c" test -f /usr/local/lib/workplace/versions.toml
t_eq "/run/workplace is a link to the runtime directory" "/run/wrapt" "$(docker exec "$c" readlink /run/workplace)"
t_check "dev's tmux socket directory is reachable through /run/workplace" docker exec "$c" sh -c 'test -d /run/workplace/threadd'

t_done
