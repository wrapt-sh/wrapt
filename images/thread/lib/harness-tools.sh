#!/usr/bin/env bash
# Harness tools builder (sourced by provision.d/50-harness-tools.sh and by the host tests).
#
# A harness manifest (a JSON file shaped like a plugin manifest, ADR-0115) lists `harness.tools[]`:
#   {id, url, sha256, version, command, arch?, member?}
# This library installs the entries of this image's architecture into /usr/local/bin: it downloads each
# `url` (https only; file:// only when WRAPT_HARNESS_ALLOW_FILE=1, which the host tests set), checks
# `sha256`, and installs the file, or the archive `member` (default `command`) of a .tar.gz/.tgz, as
# <command>, root-owned and 0755. Every entry is validated before anything is installed.
#
# Inputs (environment):
#   WRAPT_HARNESS_MANIFESTS  space-separated manifest paths relative to $WRAPT_LIB_DIR/layers/ (default empty)
#   WRAPT_BIN_DIR            destination (default /usr/local/bin); tests point it at a scratch directory
#   WRAPT_ARCH               arm64 or amd64 (default: this machine, common.sh `arch`); tests only
# Requires lib/common.sh to be sourced first.

# ht_arch: the architecture used to select entries.
ht_arch() {
  case "${WRAPT_ARCH:-}" in
    arm64 | amd64) echo "$WRAPT_ARCH" ;;
    '') arch ;;
    *) die "WRAPT_ARCH must be arm64 or amd64" ;;
  esac
}

# ht_manifest_file <relative path>: the absolute path of a manifest under layers/; refuses anything else.
ht_manifest_file() {
  local rel="$1"
  case "$rel" in
    /* | *..* | *//*) die "manifest path $rel must be relative to layers/ and free of '..'" ;;
    *.json) ;;
    *) die "manifest $rel must be a .json file" ;;
  esac
  local f="$WRAPT_LIB_DIR/layers/$rel"
  [ -f "$f" ] || die "manifest $rel not found under $WRAPT_LIB_DIR/layers"
  jq -e '.harness' "$f" >/dev/null 2>&1 || die "manifest $rel has no harness section"
  printf '%s\n' "$f"
}

# ht_safe_member <path>: success for a relative path with no '..' segment and no empty segment.
ht_safe_member() {
  local m="$1" seg
  [ -n "$m" ] || return 1
  case "$m" in /* | */ | *//* | *$'\n'*) return 1 ;; esac
  local IFS=/
  for seg in $m; do
    case "$seg" in '' | . | ..) return 1 ;; esac
  done
  return 0
}

# ht_entries <manifest file>: the entries for this architecture, one compact JSON object per line.
ht_entries() {
  local a
  a="$(ht_arch)"
  jq -c --arg a "$a" '(.harness.tools // [])[] | select((.arch // $a) == $a) | .command //= .id' "$1"
}

# ht_validate <entry json> <manifest label>: prints the command on success, dies otherwise.
ht_validate() {
  local e="$1" label="$2" id command member url sha version arch
  id="$(jq -r '.id // empty' <<<"$e")"
  [ -n "$id" ] || die "$label: a tool has no id"
  arch="$(jq -r '.arch // "any"' <<<"$e")"
  command="$(jq -r '.command // empty' <<<"$e")"
  [ -n "$command" ] || die "$label: tool $id has no command"
  [[ "$command" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]] || die "$label: tool $id has an unsafe command name"
  version="$(jq -r '.version // empty' <<<"$e")"
  [ -n "$version" ] || die "$label: tool $id has no version"
  sha="$(jq -r '.sha256 // empty' <<<"$e")"
  [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || die "$label: tool $id has no valid sha256"
  url="$(jq -r '.url // empty' <<<"$e")"
  case "$url" in
    https://?*) ;;
    file://?*) [ "${WRAPT_HARNESS_ALLOW_FILE:-0}" = 1 ] || die "$label: tool $id: the URL must be https" ;;
    *) die "$label: tool $id: the URL must be https" ;;
  esac
  case "$url" in *.tar.gz | *.tgz)
    member="$(jq -r '.member // .command' <<<"$e")"
    ht_safe_member "$member" || die "$label: tool $id has an unsafe member path"
    ;;
  esac
  [ "$arch" = any ] || [ "$arch" = arm64 ] || [ "$arch" = amd64 ] || die "$label: tool $id has an unknown arch"
  printf '%s\n' "$command"
}

# ht_install <entry json>: download, verify and install one validated entry.
ht_install() {
  local e="$1" id url sha command member bindir work owner=()
  id="$(jq -r .id <<<"$e")"
  url="$(jq -r .url <<<"$e")"
  sha="$(jq -r .sha256 <<<"$e")"
  command="$(jq -r .command <<<"$e")"
  bindir="${WRAPT_BIN_DIR:-/usr/local/bin}"
  if [ "$(id -u)" = 0 ]; then owner=(-o root -g root); fi
  work="$(mktemp -d)"
  fetch "$url" "$sha" "$work/download"
  install -d -m 0755 "$bindir"
  case "$url" in
    *.tar.gz | *.tgz)
      member="$(jq -r '.member // .command' <<<"$e")"
      install -d "$work/x"
      tar -xzf "$work/download" -C "$work/x" -- "$member" || die "tool $id: member $member is not in the archive"
      if [ ! -f "$work/x/$member" ] || [ -L "$work/x/$member" ]; then die "tool $id: member $member is not a regular file"; fi
      install -m 0755 "${owner[@]}" "$work/x/$member" "$bindir/$command"
      ;;
    *) install -m 0755 "${owner[@]}" "$work/download" "$bindir/$command" ;;
  esac
  rm -rf "$work"
  log "installed $id as $bindir/$command"
}

# harness_tools_build: the whole step. Validates every entry, installs them, writes the image fragment
# 50-harness-tools, then runs each manifest directory's executable post-install.sh (the layer hook).
harness_tools_build() {
  local manifests=() rel f e command seen=" " selected=() labels=()
  # shellcheck disable=SC2206  # the variable is a space-separated list by contract
  manifests=(${WRAPT_HARNESS_MANIFESTS:-})
  local files=()
  for rel in "${manifests[@]}"; do
    f="$(ht_manifest_file "$rel")" || exit 1
    files+=("$f")
    while IFS= read -r e; do
      [ -n "$e" ] || continue
      command="$(ht_validate "$e" "$rel")" || exit 1
      case "$seen" in *" $command "*) die "$rel: duplicate command $command" ;; esac
      seen="$seen$command "
      selected+=("$e")
      labels+=("$rel")
    done < <(ht_entries "$f")
  done
  for e in "${selected[@]}"; do ht_install "$e"; done

  # In a finished image (add-layers.sh) the fragment has the tools that are there already: they stay, unless this run
  # installed the same one again.
  local list='[]' before
  before="$(jq -c '.harness_tools // []' "${WRAPT_IMAGE_D:-/etc/wrapt/image.d}/50-harness-tools.json" 2>/dev/null || echo '[]')"
  if [ "${#selected[@]}" -gt 0 ]; then
    list="$(printf '%s\n' "${selected[@]}" | jq -s '[.[] | {id, version, command}]')"
  fi
  list="$(jq -nc --argjson before "$before" --argjson new "$list" \
    '($new | map(.command)) as $again | ($before | map(select(.command as $c | $again | index($c) == null))) + $new')"
  # shellcheck disable=SC2016  # a jq variable, not shell
  image_fragment 50-harness-tools '{harness_tools: $l}' --argjson l "$list"

  for f in "${files[@]}"; do
    if [ -x "$(dirname "$f")/post-install.sh" ]; then
      log "layer hook $(dirname "$f")/post-install.sh"
      "$(dirname "$f")/post-install.sh"
    fi
  done
}
