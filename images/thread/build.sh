#!/usr/bin/env bash
# Build wrapt-thread with the default Docker builder (layers are stored once; no --load copy).
# WRAPT_THREAD_PLATFORM selects linux/arm64 (the default: the Mac's Lima threads VM) or linux/amd64
# (a remote x86 threads host, dev/threads-remote.sh; ADR-0092 amendment 2026-10-28). Both are built and
# contract-tested natively in CI. Run from anywhere. Tags: wrapt-thread:<YYYY.MM.DD>[.n] and wrapt-thread:canary.
#
# WRAPT_THREAD_HARNESS_MANIFESTS is the space-separated list of fragment manifests under images/thread/layers/ that
# the image is built with (the Docker build argument WRAPT_HARNESS_MANIFESTS, OS7d-3b). Unset, it defaults to
# anthropic/harness.json browsers/harness.json: the image keeps Claude Code, the Claude Agent SDK and Playwright's Chromium
# (OS1c-4: the browsers layer downloads them from Playwright's servers), as before the move out of the base.
# Set to the empty string it builds the plain base image (no proprietary component, no browsers: the publishable base);
# CI builds the base and the default image this way. To turn browser testing on for a base build: WRAPT_THREAD_HARNESS_MANIFESTS=browsers/harness.json.
#
# Refuses to start unless Docker's VM has at least WRAPT_THREAD_MIN_FREE_GB free (plan D5).
# The constant below is the full image's peak disk growth measured on the CI arm64 runner (about 7.3 GB,
# images-thread build-test job, df sampled every 5 s) plus 5 GB of headroom for
# the other lanes, rounded up: 13 GB. Set the variable to 0 to skip the check on an isolated host (CI does).
set -euo pipefail

MIN_FREE_GB="${WRAPT_THREAD_MIN_FREE_GB:-13}"
GUARD_IMAGE="${WRAPT_THREAD_GUARD_IMAGE:-alpine}"
CHANNEL="${WRAPT_THREAD_CHANNEL:-canary}"
PLATFORM="${WRAPT_THREAD_PLATFORM:-linux/arm64}"
# `-` (not `:-`): an empty value is a request for the plain base, an unset one for the default fragment.
MANIFESTS="${WRAPT_THREAD_HARNESS_MANIFESTS-anthropic/harness.json browsers/harness.json}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

# --- free-space guard ---------------------------------------------------------------------------
if [ "$MIN_FREE_GB" != 0 ]; then
  # df inside any throwaway container reports the filesystem of Docker's VM (the image store).
  if ! avail_kb="$(docker run --rm --pull=never "$GUARD_IMAGE" df -Pk / 2>/dev/null | awk 'NR==2 {print $4}')" || [ -z "$avail_kb" ]; then
    echo "build.sh: cannot measure Docker's free space (needs a local '$GUARD_IMAGE' image; set WRAPT_THREAD_GUARD_IMAGE or WRAPT_THREAD_MIN_FREE_GB=0)" >&2
    exit 1
  fi
  avail_gb=$((avail_kb / 1024 / 1024))
  if [ "$avail_gb" -lt "$MIN_FREE_GB" ]; then
    echo "build.sh: refusing to build: Docker has ${avail_gb} GB free, WRAPT_THREAD_MIN_FREE_GB is ${MIN_FREE_GB}." >&2
    echo "          Build in CI instead (push the branch; workflow images-thread), or free space and retry." >&2
    exit 1
  fi
  echo "build.sh: Docker has ${avail_gb} GB free (guard ${MIN_FREE_GB} GB)"
fi

# --- tags -----------------------------------------------------------------------------------------
day="$(date +%Y.%m.%d)"
version="$day"
n=1
while docker image inspect "wrapt-thread:$version" >/dev/null 2>&1; do
  n=$((n + 1))
  version="$day.$n"
done
commit="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
if [ -n "$(git status --porcelain -- images/thread sdks/agent-plugin 2>/dev/null)" ]; then commit="$commit-dirty"; fi

echo "build.sh: building wrapt-thread:$version ($PLATFORM, channel $CHANNEL, commit $commit, harness manifests: ${MANIFESTS:-none})"
# shellcheck disable=SC2086  # WRAPT_THREAD_BUILD_ARGS is deliberately word-split
docker build \
  --platform "$PLATFORM" \
  --file images/thread/Dockerfile \
  --target image \
  --build-arg "IMAGE_VERSION=wrapt-$version" \
  --build-arg "CHANNEL=$CHANNEL" \
  --build-arg "COMMIT=$commit" \
  --build-arg "WRAPT_HARNESS_MANIFESTS=$MANIFESTS" \
  --tag "wrapt-thread:$version" \
  --tag "wrapt-thread:$CHANNEL" \
  ${WRAPT_THREAD_BUILD_ARGS:-} \
  .

size="$(docker image inspect -f '{{.Size}}' "wrapt-thread:$version")"
printf 'build.sh: built wrapt-thread:%s and wrapt-thread:%s, image size %s bytes (%s MB)\n' \
  "$version" "$CHANNEL" "$size" "$((size / 1000 / 1000))"
