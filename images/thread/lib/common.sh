#!/usr/bin/env bash
# Shared helpers for the provisioning steps (sourced, never executed).
# Steps run unchanged under `docker build` and, later, Packer on stock Ubuntu 24.04 (plan D3),
# so nothing here assumes the Docker build context; inputs are versions.toml and this lib.

WRAPT_LIB_DIR="${WRAPT_LIB_DIR:-/usr/local/lib/wrapt}"
VERSIONS_TOML="${VERSIONS_TOML:-$WRAPT_LIB_DIR/versions.toml}"

log() { printf '[%s] %s\n' "$(basename "${0:-step}")" "$*" >&2; }
die() { log "ERROR: $*"; exit 1; }

# units_mask_everywhere: units that are safe to mask on any Ubuntu 24.04 (container or VM): unattended
# apt timers, the MOTD news fetch and the filesystem-check timers.
units_mask_everywhere() {
  printf '%s\n' \
    e2scrub_all.timer e2scrub_reap.service \
    apt-daily.timer apt-daily-upgrade.timer apt-daily.service apt-daily-upgrade.service \
    motd-news.timer
}

# units_mask_container_only: units that fail or do nothing in a container but that a VM needs on every
# boot (consoles, networking, udev, remounting, kernel pseudo-filesystems). Never mask these on a VM.
units_mask_container_only() {
  printf '%s\n' \
    getty@.service serial-getty@.service console-getty.service container-getty@.service getty.target \
    systemd-networkd.service systemd-networkd.socket systemd-networkd-wait-online.service \
    systemd-remount-fs.service systemd-modules-load.service systemd-binfmt.service \
    systemd-udevd.service systemd-udevd-control.socket systemd-udevd-kernel.socket systemd-udev-trigger.service \
    systemd-journald-audit.socket systemd-pstore.service \
    sys-kernel-debug.mount sys-kernel-tracing.mount sys-kernel-config.mount sys-fs-fuse-connections.mount \
    dev-hugepages.mount dev-mqueue.mount
}

# units_to_mask: the list for the machine being provisioned. The OCI build (Dockerfile: ENV container=docker)
# gets both lists; a stock Ubuntu VM (Packer) gets only the portable one.
units_to_mask() {
  units_mask_everywhere
  if [ -n "${container:-}" ]; then units_mask_container_only; fi
}

# arch: arm64 or amd64 (the names used in versions.toml and by Debian).
arch() {
  local m
  m="$(uname -m)"
  case "$m" in
    aarch64 | arm64) echo arm64 ;;
    x86_64 | amd64) echo amd64 ;;
    *) die "unsupported architecture $m" ;;
  esac
}

# version <dotted.key>: print the value of a key in versions.toml (arrays print one item per
# line). Handles the subset the manifest uses: [a.b] tables, `key = "string"`, bare scalars,
# dotted keys, and (multi-line) arrays of strings. Fails when the key is missing.
version() {
  local key="$1" out
  out="$(awk -v want="$key" '
    function trim(s) { sub(/^[ \t]+/, "", s); sub(/[ \t]+$/, "", s); return s }
    # Print every "..." string in s (when matching); return 1 if a closing ] was seen.
    function strings(s,    v, c) {
      while (length(s) > 0) {
        c = substr(s, 1, 1)
        if (c == "\"") {
          s = substr(s, 2); v = ""
          while (length(s) > 0 && substr(s, 1, 1) != "\"") {
            if (substr(s, 1, 1) == "\\") { v = v substr(s, 2, 1); s = substr(s, 3) }
            else { v = v substr(s, 1, 1); s = substr(s, 2) }
          }
          s = substr(s, 2)
          if (matching) { print v; found = 1 }
        } else if (c == "]") { return 1 }
        else if (c == "#") { return 0 }
        else { s = substr(s, 2) }
      }
      return 0
    }
    BEGIN { sec = ""; inarr = 0; matching = 0; found = 0 }
    {
      if (inarr) { if (strings($0)) { inarr = 0; if (matching) { found = 1; exit } } ; next }
      t = trim($0)
      if (t == "" || substr(t, 1, 1) == "#") next
      if (substr(t, 1, 1) == "[") { sec = t; sub(/^\[+/, "", sec); sub(/\].*$/, "", sec); sec = trim(sec); next }
      eq = index(t, "="); if (!eq) next
      key = trim(substr(t, 1, eq - 1)); val = trim(substr(t, eq + 1))
      full = (sec == "" ? key : sec "." key)
      matching = (full == want)
      if (substr(val, 1, 1) == "[") {
        if (strings(substr(val, 2))) { if (matching) { found = 1; exit } } else { inarr = 1 }
        next
      }
      if (matching) {
        if (substr(val, 1, 1) == "\"") { strings(val) } else { sub(/[ \t]*#.*$/, "", val); print val; found = 1 }
        exit
      }
    }
    END { exit found ? 0 : 1 }
  ' "$VERSIONS_TOML")" || die "key $key not found in $VERSIONS_TOML"
  # An empty array prints nothing (not an empty line), so mapfile yields no elements.
  [ -z "$out" ] || printf '%s\n' "$out"
}

# fetch <url> <sha256> <dest>: download and verify; the file is removed on a mismatch. curl also reads
# file:// URLs, which the host tests of the harness-tools builder use. --retry-all-errors: curl's --retry
# alone retries only timeouts, 408, 429 and 5xx, and GitHub's release download answered HTTP 618 on CI
# runs (2026-12-01), which failed whole image builds; the completed download is still verified against the sha256.
# GitHub's release host also answered 500 six times in ten seconds (syft, grype), so the window is 20 retries (an outage of 66 s was seen),
# 10 s apart (about three minutes); WRAPT_FETCH_RETRIES and WRAPT_FETCH_RETRY_DELAY override it (tests use a delay
# of 1: curl treats 0 as exponential backoff).
fetch() {
  local url="$1" sha="$2" dest="$3"
  curl -fsSL --retry "${WRAPT_FETCH_RETRIES:-20}" --retry-delay "${WRAPT_FETCH_RETRY_DELAY:-10}" --retry-connrefused --retry-all-errors -o "$dest" "$url"
  if ! printf '%s  %s\n' "$sha" "$dest" | sha256sum -c --quiet -; then
    rm -f "$dest"
    die "sha256 mismatch for $url"
  fi
}

# tool_sha256 <tool>: the checksum of [tools.<tool>] for this architecture.
tool_sha256() { version "tools.$1.sha256.$(arch)"; }

# apt_retry <command...>: run an apt-based command, retrying a failure up to APT_RETRY_ATTEMPTS times
# (default 4), APT_RETRY_PAUSE seconds apart (default 60). snapshot.ubuntu.com answers 500/503 for
# minutes at a time; apt's own Acquire::Retries (90-wrapt, 00-base.sh) rides out short blips and this
# loop rides out longer outages. Each failed attempt is logged; the last exit code is returned.
apt_retry() {
  local attempts="${APT_RETRY_ATTEMPTS:-4}" pause="${APT_RETRY_PAUSE:-60}" n=1 rc
  while :; do
    rc=0
    "$@" || rc=$?
    [ "$rc" -ne 0 ] || return 0
    log "attempt $n of $attempts failed (exit code $rc): $*"
    [ "$n" -lt "$attempts" ] || return "$rc"
    sleep "$pause"
    n=$((n + 1))
  done
}
# Acquire::Retries and its backoff come from /etc/apt/apt.conf.d/90-wrapt. Error-Mode=any makes
# `apt-get update` exit non-zero when any index fails to download (the default only fails when an index
# has never been fetched), so a half-failed update is retried instead of silently continuing.
apt_update() { apt_retry apt-get update -o APT::Update::Error-Mode=any; }
apt_install() { apt_retry apt-get install -y --no-install-recommends "$@"; }
apt_clean() { apt-get clean; rm -rf /var/lib/apt/lists/*; }

# --- toolchain locations (G2) ----------------------------------------------------------------------
# Toolchains are system-wide under /opt and owned by dev, so the dev user can install more versions,
# crates and browsers at run time. The dev home is a /data volume mounted at run time: nothing is
# installed there at build time. The Dockerfile ENV block repeats these values (u-20 checks both).
export MISE_DATA_DIR=/opt/mise
export CARGO_HOME=/opt/cargo
export RUSTUP_HOME=/opt/rustup
export COREPACK_HOME=/opt/corepack
export PLAYWRIGHT_BROWSERS_PATH=/opt/wrapt/ms-playwright
toolchain_path() { printf '%s' "$MISE_DATA_DIR/shims:$CARGO_HOME/bin"; }
# Steps that run tools put the toolchains on PATH the same way the image does.
case ":$PATH:" in *":$MISE_DATA_DIR/shims:"*) ;; *) PATH="$(toolchain_path):$PATH" ;; esac
export PATH

# env_base_set <NAME> <value>: set a variable in /etc/wrapt/environment.base (the base that
# wrapt-apply-environment copies to /etc/environment) and in /etc/environment itself, so a sandbox
# started without applying an environment document still has it. The base starts as a copy of
# Ubuntu's /etc/environment (the PATH line); 90-config.sh keeps an existing base.
env_base_set() {
  local name="$1" value="$2" f
  install -d -m 0755 /etc/wrapt
  if [ ! -e /etc/wrapt/environment.base ]; then
    if [ -f /etc/environment ]; then cp /etc/environment /etc/wrapt/environment.base; else : >/etc/wrapt/environment.base; fi
  fi
  for f in /etc/wrapt/environment.base /etc/environment; do
    touch "$f"
    sed -i -e "/^${name}=/d" "$f"
    # shellcheck disable=SC1003
    sed -i -e '$a\' "$f"
    printf '%s=%s\n' "$name" "$value" >>"$f"
  done
}
# env_base_path_prepend <dir>...: put directories in front of PATH in both files (idempotent).
env_base_path_prepend() {
  local f cur d new
  for f in /etc/wrapt/environment.base /etc/environment; do
    [ -f "$f" ] || continue
    cur="$(sed -n 's/^PATH=//p' "$f" | head -1 | tr -d '"')"
    [ -n "$cur" ] || cur="/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
    for d in "$@"; do
      case ":$cur:" in *":$d:"*) ;; *) cur="$d:$cur" ;; esac
    done
    new="$cur"
    sed -i -e '/^PATH=/d' "$f"
    # shellcheck disable=SC1003
    sed -i -e '$a\' "$f"
    printf 'PATH="%s"\n' "$new" >>"$f"
  done
}
# image_fragment <name> <jq filter producing an object>: write /etc/wrapt/image.d/<name>.json,
# merged into image.json by 99-metadata.sh. The filter gets its arguments as jq options.
# WRAPT_IMAGE_D (default /etc/wrapt/image.d) lets the host tests write elsewhere.
image_fragment() {
  local name="$1" filter="$2" dir="${WRAPT_IMAGE_D:-/etc/wrapt/image.d}"
  shift 2
  install -d -m 0755 "$dir"
  jq -n "$@" "$filter" >"$dir/$name.json"
}
