#!/usr/bin/env bash
# Adds to a downloaded thread image what only its makers hand out: Claude Code with the Claude Agent SDK,
# and OpenCode, Bun and cargo-binstall (the layers in /usr/local/lib/wrapt/layers of the image).
#
#   add-layers.sh --from REF --tag NAME:TAG [--without-claude]
#
#   --from REF        the image to build on. It has to be on this computer already
#   --tag NAME:TAG    the name of the result
#   --without-claude  leaves out Claude Code and the Claude Agent SDK
#
# Runs on the computer that runs the threads, not in a container, and needs only docker. The runner's
# installer takes it out of the image:
#   docker run --rm --network none --entrypoint cat REF /usr/local/lib/wrapt/add-layers.sh
# Exit status: 0 the name is the image with the layers (one that REF has already is left out);
# 1 something failed and the name is what it was before; 2 wrong arguments, nothing was done.
# stdout is for the person, stderr has the output of the build.
set -euo pipefail

usage() { sed -n '5,9p' "$0" | sed 's/^# \{0,1\}//'; }
wrong() { printf 'add-layers: %s\n' "$1" >&2; usage >&2; exit 2; }
failed() { printf 'add-layers: %s %s is what it was before.\n' "$1" "$tag" >&2; exit 1; }

from='' tag='' claude=1
while [ $# -gt 0 ]; do
  case "$1" in
    --from | --tag)
      if [ $# -lt 2 ] || [ -z "$2" ]; then wrong "$1 needs a value"; fi
      if [ "$1" = --from ]; then from="$2"; else tag="$2"; fi
      shift 2
      ;;
    --without-claude) claude=0; shift ;;
    -h | --help) usage; exit 0 ;;
    *) wrong "unknown argument $1" ;;
  esac
done
[ -n "$from" ] || wrong '--from is required'
[ -n "$tag" ] || wrong '--tag is required'

# What the image says about itself. The result keeps its version, channel and commit.
about() { docker run --rm --pull=never --network none --entrypoint jq "$from" -r "$1" /etc/wrapt/image.json; }
if ! version="$(about .version)" || ! channel="$(about .channel)" || ! commit="$(about .commit)" ||
  ! has="$(about '" \([(.harness_tools // [])[].id] | join(" ")) "')"; then
  failed "Cannot read the image $from."
fi

layers=''
say=''
if [ "$claude" = 1 ] && [ "${has#* claude }" = "$has" ]; then
  layers='anthropic/harness.json'
  say="Claude Code and the Claude Agent SDK, from Anthropic, under Anthropic's terms
"
fi
if [ "${has#* opencode }" = "$has" ]; then
  layers="${layers:+$layers }upstream/harness.json"
  say="${say}OpenCode, from its makers (github.com/anomalyco/opencode)
Bun, from its makers (github.com/oven-sh/bun)
cargo-binstall, from its makers (github.com/cargo-bins/cargo-binstall)
"
fi
if [ -z "$layers" ]; then
  docker tag "$from" "$tag" || failed "Cannot name the image."
  printf 'Nothing to add: the image has the agents already. It is %s.\n' "$tag"
  exit 0
fi

printf 'This computer now downloads:\n%s' "$(printf '%s' "$say" | sed 's/^/  /')"
printf '\n'
# The steps are the image's own, the ones that build it with these layers, and the checksums of the files
# are in the image. What the programs leave in /tmp belongs to root, and the agents could not use it.
# Without the note on how it was built, which has the time in it, a second call gives the same image.
if ! BUILDX_NO_DEFAULT_ATTESTATIONS=1 docker build \
  --build-arg "FROM_IMAGE=$from" \
  --build-arg "WRAPT_HARNESS_MANIFESTS=$layers" \
  --build-arg "IMAGE_VERSION=$version" \
  --build-arg "CHANNEL=$channel" \
  --build-arg "COMMIT=$commit" \
  --tag "$tag" - >&2 <<'DOCKERFILE'; then
ARG FROM_IMAGE=scratch
FROM ${FROM_IMAGE}
ARG WRAPT_HARNESS_MANIFESTS
ARG IMAGE_VERSION
ARG CHANNEL
ARG COMMIT
RUN cd /usr/local/lib/wrapt/provision.d && ./50-harness-tools.sh && ./96-notices.sh && ./99-metadata.sh \
    && find /tmp /var/tmp -mindepth 1 -delete
DOCKERFILE
  failed 'The agents could not be added.'
fi
printf 'Added. The image with the agents is %s.\n' "$tag"
