#!/usr/bin/env bash
# u-57-add-layers: /usr/local/lib/wrapt/add-layers.sh of the image, called the way the runner's installer calls it (taken
# out of the image, run on this computer), adds what only its makers hand out.
#   image without a layer: a failed download leaves the name where it was; without Claude, then with Claude on top of
#     that; the result keeps version, commit, channel and entry point, its programs run as dev, and nothing is left behind.
#     This half downloads from Anthropic and GitHub.
#   image with the layers: nothing to add, the name is the same image. No download.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

lib=/usr/local/lib/wrapt
work="$(mktemp -d)"
tag="$PREFIX-layers"
images=("$tag:result" "$tag:claude" "$tag:broken" "$tag:before")
trap 'docker rmi -f "${images[@]}" >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

id() { docker image inspect -f '{{.Id}}' "$1" 2>/dev/null; }
about() { docker run --rm --pull=never --network none --entrypoint jq "$1" -r "$2" /etc/wrapt/image.json; }
inside() { local i="$1"; shift; docker run --rm "${LBL[@]}" --pull=never --network none --entrypoint sh "$i" -c "$1"; }
add() { # add <args...>: the call; sets rc, and writes $work/out and $work/err
  rc=0
  bash "$work/step" "$@" >"$work/out" 2>"$work/err" || rc=$?
}

t_check "the script comes out of the image" sh -c "docker run --rm --pull=never --network none --entrypoint cat '$IMAGE' $lib/add-layers.sh > '$work/step' && test -s '$work/step'"
t_eq "...where it is root's and executable" "root:root 755" "$(inside "$IMAGE" "stat -c '%U:%G %a' $lib/add-layers.sh")"

if image_has_tool claude && image_has_tool opencode; then
  add --from "$IMAGE" --tag "$tag:result"
  t_eq "nothing to add: exit 0" "0" "$rc"
  t_eq "...the name is the same image" "$(id "$IMAGE")" "$(id "$tag:result")"
  t_check "...and it says so" grep -q '^Nothing to add' "$work/out"
  t_done
fi
if image_has_tool claude || image_has_tool opencode; then t_skip "the image has one of the two layers"; fi

# --- a failed download ---------------------------------------------------------------------------------------------
docker build -q -t "$tag:broken" --build-arg "FROM_IMAGE=$IMAGE" - >/dev/null <<'DOCKERFILE' || t_fail "the image with a broken address"
ARG FROM_IMAGE=scratch
FROM ${FROM_IMAGE}
ENV WRAPT_FETCH_RETRIES=0
RUN sed -i 's#https://github.com/#https://nowhere.invalid/#' /usr/local/lib/wrapt/layers/upstream/harness.json
DOCKERFILE
docker tag "$IMAGE" "$tag:result"
add --from "$tag:broken" --tag "$tag:result" --without-claude
t_eq "a failed download: exit 1" "1" "$rc"
t_eq "...the name is still the downloaded image" "$(id "$IMAGE")" "$(id "$tag:result")"
t_check "...with a line that says so" grep -qxF "add-layers: The agents could not be added. $tag:result is what it was before." "$work/err"
t_fails "...and no word of success" grep -q '^Added' "$work/out"

# --- without Claude ------------------------------------------------------------------------------------------------
add --from "$IMAGE" --tag "$tag:result" --without-claude
t_eq "without Claude: exit 0" "0" "$rc"
[ "$rc" = 0 ] || { t_fail "the build" "$(tail -30 "$work/err")"; t_done; }
t_fails "...Anthropic is not named" grep -qi anthropic "$work/out"
t_eq "...the image has the upstream layer only" "opencode cargo-binstall" "$(about "$tag:result" '[.harness_tools[].id] | join(" ")')"
t_check "...and no claude" inside "$tag:result" '! command -v claude && ! test -e /opt/wrapt/agent-sdk'

# --- Claude on top of that: the other layer is there already ---------------------------------------------------------
add --from "$tag:result" --tag "$tag:claude"
t_eq "with Claude: exit 0" "0" "$rc"
[ "$rc" = 0 ] || { t_fail "the build" "$(tail -30 "$work/err")"; t_done; }
t_check "...it names Anthropic and its terms before the download" grep -q "Claude Code and the Claude Agent SDK, from Anthropic, under Anthropic's terms" "$work/out"
t_fails "...and does not download the layer that is there" grep -q OpenCode "$work/out"
t_check "...the last line names the result" sh -c "tail -1 '$work/out' | grep -qF '$tag:claude'"
t_eq "the image lists the tools of both layers" "opencode cargo-binstall claude" "$(about "$tag:claude" '[.harness_tools[].id] | join(" ")')"
same='"\(.image) \(.version) \(.channel) \(.commit) \(.threadd)"'
t_eq "it keeps version, channel and commit" "$(about "$IMAGE" "$same")" "$(about "$tag:claude" "$same")"
config='{{json .Config}}'
t_eq "it keeps entry point, environment and labels" "$(docker image inspect -f "$config" "$IMAGE" | jq -S .)" "$(docker image inspect -f "$config" "$tag:claude" | jq -S .)"
t_eq "COMPONENTS.md names what was added" "bun cargo-binstall claude-agent-sdk claude-code opencode" \
  "$(inside "$tag:claude" 'sed -n "s/^- Id: //p" /usr/share/doc/wrapt/COMPONENTS.md' | grep -E '^(bun|cargo-binstall|claude-.*|opencode)$' | sort | paste -sd' ' -)"
# 90-config empties /tmp when an image is built. What a step leaves there belongs to root, and dev could not use it.
t_eq "nothing is left in /tmp" "" "$(inside "$tag:claude" 'ls -A /tmp /var/tmp | grep -v ":$"')"
t_eq "the programs run as dev" "$(layer_pin anthropic claude) $(layer_pin upstream opencode) $(layer_pin upstream cargo-binstall)" \
  "$(docker run --rm "${LBL[@]}" --pull=never --network none --user dev -e HOME=/tmp --entrypoint sh "$tag:claude" -c \
    '{ claude --version; opencode --version; cargo binstall -V; } | grep -oE "[0-9]+\.[0-9]+\.[0-9]+"' | paste -sd' ' -)"

before="$(id "$tag:claude")"
add --from "$tag:result" --tag "$tag:claude"
t_eq "a second call gives the same image" "0 $before" "$rc $(id "$tag:claude")"
t_done
