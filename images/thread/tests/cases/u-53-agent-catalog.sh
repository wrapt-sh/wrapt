#!/usr/bin/env bash
# u-53-agent-catalog (plan OS5b-1 D1, "the image catalog"): inside the built image and with no network, the driver's
# catalog mode (`node /opt/wrapt/agent-driver/src/main.ts --catalog <agent>`) prints one JSON line per agent and lists
# exactly the models of the committed image catalog crates/modules/threads/impl/src/service/catalog/pinned.json
# (its retired entries ignored): same version, default model, ids, labels, efforts, default efforts and fast mode. So
# a pin bump that changes what an agent lists cannot ship without regenerating the file, like the sha256 pins:
# images/thread/agent-driver/scripts/pinned-catalog.sh. Claude Code and OpenCode are checked when the image has
# their layer; without it, the listing is `cli_not_found`. No login and no key: the catalog mode gives every agent a fresh
# home, and OpenCode placeholder keys only. The committed file is read on the host, like layer manifests (layer_pin).
# shellcheck source=../lib.sh
source "$(dirname "$0")/../lib.sh"

pinned="$TESTS_DIR/../../../crates/modules/threads/impl/src/service/catalog/pinned.json"
if ! jq -e '.v == 1 and (.agents | length) == 3' "$pinned" >/dev/null 2>&1; then
  t_fail "the committed image catalog is readable" "$pinned"
  t_done
fi

c="$(u_start agent-catalog --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

# catalog <agent>: the catalog mode's stdout, run as dev like a thread's driver; its exit status is the function's.
catalog() {
  docker exec -u dev -w /data/workspace -e HOME=/data/home "$c" \
    node --disable-warning=ExperimentalWarning /opt/wrapt/agent-driver/src/main.ts --catalog "$1" 2>/dev/null
}
# One line per field that matters, so a mismatch shows as a short diff.
summary='"agent \(.agent) version \(.version) default \(.default_model)",
  (.models[] | select(.retired != true) | {id, label, efforts, default_effort, fast} | tojson)'

agents="codex"
missing=""
for agent in claude opencode; do
  if image_has_tool "$agent"; then agents="$agents $agent"; else missing="$missing $agent"; fi
done
for agent in $agents; do
  if out="$(catalog "$agent")"; then rc=0; else rc=$?; fi
  t_eq "$agent: the catalog mode exits 0" "0" "$rc"
  t_eq "$agent: it prints exactly one line" "1" "$(printf '%s\n' "$out" | grep -c .)"
  t_eq "$agent: it lists models (no error)" "null" "$(jq -c '.error' <<<"$out" 2>&1 || true)"
  want="$(jq -r --arg a "$agent" ".agents[] | select(.agent == \$a) | $summary" "$pinned" 2>&1 || true)"
  got="$(jq -r "$summary" <<<"$out" 2>&1 || true)"
  if [ -n "$want" ] && [ "$want" = "$got" ]; then
    t_ok "$agent: the image lists the committed catalog ($(($(grep -c . <<<"$want") - 1)) models)"
  else
    t_fail "$agent: the image lists other models than pinned.json; run images/thread/agent-driver/scripts/pinned-catalog.sh and commit it" \
      "$(diff <(printf '%s\n' "$want") <(printf '%s\n' "$got") || true)"
  fi
done
for agent in $missing; do
  if out="$(catalog "$agent")"; then rc=0; else rc=$?; fi
  t_eq "$agent without its layer: exit 0 and cli_not_found" "0 cli_not_found" \
    "$rc $(jq -r '.error.code' <<<"$out" 2>&1 || true)"
done

t_eq "no listing left a home behind" "" "$(docker exec "$c" sh -c 'ls -d /tmp/wrapt-catalog-* 2>/dev/null || true')"
docker rm -f "$c" >/dev/null 2>&1 || true
t_done
