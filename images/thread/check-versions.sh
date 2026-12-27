#!/usr/bin/env bash
# Manifest checks (CI lint job): every downloaded artefact has sha256 for both architectures, the
# base digest and apt snapshot are well formed, and the Dockerfile pins the same base image.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export VERSIONS_TOML="$here/versions.toml"
# shellcheck source=lib/common.sh
source "$here/lib/common.sh"
# die() inside a $(...) would only leave the subshell; collect and report instead.
bad=0
fail() { echo "check-versions: $*" >&2; bad=1; }

tools="$(awk '/^\[tools\.[A-Za-z0-9_-]+\]/ {gsub(/^\[tools\.|\]$/, ""); print}' "$VERSIONS_TOML")"
[ -n "$tools" ] || fail "no [tools.*] tables found"
for t in $tools; do
  for a in arm64 amd64; do
    sha="$(version "tools.$t.sha256.$a" 2>/dev/null || true)"
    [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || fail "tools.$t.sha256.$a is missing or not a sha256"
  done
  [ -n "$(version "tools.$t.version" 2>/dev/null || true)" ] || fail "tools.$t.version is missing"
done

# Company layers (layers/*/harness.json): every tool has a valid https URL, version, command and sha256 for
# both architectures.
for m in "$here"/layers/*/harness.json; do
  [ -f "$m" ] || continue
  rel="${m#"$here"/}"
  for id in $(jq -r '.harness.tools[].id' "$m" | sort -u); do
    for a in arm64 amd64; do
      sha="$(jq -r --arg id "$id" --arg a "$a" '[.harness.tools[] | select(.id == $id and .arch == $a)][0].sha256 // empty' "$m")"
      [[ "$sha" =~ ^[0-9a-f]{64}$ ]] || fail "$rel: $id has no sha256 for $a (every entry needs arch arm64 and amd64)"
      url="$(jq -r --arg id "$id" --arg a "$a" '[.harness.tools[] | select(.id == $id and .arch == $a)][0].url // empty' "$m")"
      [[ "$url" =~ ^https:// ]] || fail "$rel: $id has no https url for $a"
    done
  done
  [ "$(jq '[.harness.tools[] | select((.command // "") == "" or (.version // "") == "")] | length' "$m")" = 0 ] || fail "$rel: a tool has no command or version"
  layers=$((${layers:-0} + 1))
done

base="$(version image.base)"
[[ "$base" =~ ^ubuntu:24\.04@sha256:[0-9a-f]{64}$ ]] || fail "image.base must be ubuntu:24.04@sha256:<digest>"
[[ "$(version image.apt_snapshot)" =~ ^[0-9]{8}T[0-9]{6}Z$ ]] || fail "image.apt_snapshot must look like 20261024T000000Z"
[[ "$(version docker.gpg_sha256)" =~ ^[0-9a-f]{64}$ ]] || fail "docker.gpg_sha256 is not a sha256"
[[ "$(version docker.engine)" =~ ^29\.[0-9]+\.[0-9]+$ ]] || fail "docker.engine must be 29.x.y"
# npm 11 and pnpm 11: no npm 10 or pnpm 10 release bundles a fixed cross-spawn (GHSA-ghv9-86vm-4v8m).
[[ "$(version tools.npm.version)" =~ ^11\.[0-9]+\.[0-9]+$ ]] || fail "tools.npm.version must be 11.x.y"
[[ "$(version tools.npm.integrity)" =~ ^sha512-[A-Za-z0-9+/]{86}==$ ]] || fail "tools.npm.integrity must be a sha512 integrity string"
[[ "$(version corepack.pnpm)" =~ ^11\.[0-9]+\.[0-9]+$ ]] || fail "corepack.pnpm must be 11.x.y"
[ "$(version wrapt.cli)" = "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$here/../../crates/apps/cli/Cargo.toml" | head -1)" ] || fail "wrapt.cli differs from crates/apps/cli/Cargo.toml"
# The Anthropic fragment (OS7d-3b): the SDK pin (layers/anthropic/versions.toml, sdk/package.json) pairs with the claude
# pin (layers/anthropic/harness.json): SDK 0.3.N <-> Claude Code 2.1.N. Both architectures are checksummed by the
# layer loop above.
anth="$here/layers/anthropic"
sdk_pin="$(VERSIONS_TOML="$anth/versions.toml" version agents.claude_agent_sdk 2>/dev/null || true)"
cc_pin="$(jq -r '[.harness.tools[] | select(.id == "claude")][0].version // empty' "$anth/harness.json")"
[[ "$sdk_pin" =~ ^0\.3\.[0-9]+$ ]] || fail "layers/anthropic/versions.toml: agents.claude_agent_sdk is missing or not 0.3.N"
[[ "$cc_pin" =~ ^2\.1\.[0-9]+$ ]] || fail "layers/anthropic/harness.json: claude is missing or not 2.1.N"
[ "${sdk_pin##*.}" = "${cc_pin##*.}" ] || fail "agents.claude_agent_sdk ($sdk_pin) must pair with claude ($cc_pin): 0.3.N <-> 2.1.N"
[ "$(jq -r '.packages[""].dependencies["@anthropic-ai/claude-agent-sdk"]' "$anth/sdk/package-lock.json")" = "$sdk_pin" ] || fail "layers/anthropic/sdk/package-lock.json root differs from agents.claude_agent_sdk"
[ "$(jq -r '.dependencies["@anthropic-ai/claude-agent-sdk"]' "$anth/sdk/package.json")" = "$sdk_pin" ] || fail "layers/anthropic/sdk/package.json differs from agents.claude_agent_sdk"
grep -qF "ARG BASE_IMAGE=$base" "$here/Dockerfile" || fail "Dockerfile ARG BASE_IMAGE differs from image.base"

[ "$bad" = 0 ] && echo "check-versions: ok ($(wc -w <<<"$tools" | tr -d ' ') artefacts and ${layers:-0} layer manifests, both architectures)"
exit "$bad"
