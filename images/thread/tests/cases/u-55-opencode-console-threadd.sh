#!/usr/bin/env bash
# u-55-opencode-console-threadd (ADR-0118, OS5c-2): the console of an OpenCode thread on the real wrapt-threadd, the real
# agent driver, tmux and the pinned OpenCode, with the network off (the stub model server listens on the container's
# loopback). Chat, console and chat in one conversation; a switch in the middle of a turn; the driver killed in a turn;
# threadd killed and started again while the console is open. Every message is in the thread once, every turn has one
# end, the terminal has no key of the account, and no process is left. A u- case like u-45: threadd needs only the
# runtime directories that u_prepare creates. u-56 covers what the terminal may do.
# Stand-in: tests/driver/control-standin.mjs --opencode-console <container>.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # container scripts; helpers may be invoked indirectly
source "$(dirname "$0")/../lib.sh"

require_opencode
c="$(u_start console55 --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || { t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"; t_done; }
docker exec "$c" mkdir -p /tmp/driver
docker cp "$TESTS_DIR/driver/model-stub.mjs" "$c:/tmp/driver/model-stub.mjs" || { t_fail "copy the stub"; t_done; }
docker exec -d "$c" node /tmp/driver/model-stub.mjs "$MOCK_PORT"
t_check "the stub model server answers" docker exec "$c" timeout 30 sh -c "until curl -sf http://127.0.0.1:$MOCK_PORT/api/version; do sleep 0.2; done"
# A test-only user config: the catalog's Anthropic provider, sent to the stub.
docker exec -i -u dev "$c" sh -c 'mkdir -p /data/home/.config/opencode && cat > /data/home/.config/opencode/opencode.json' <<JSON || t_fail "opencode.json"
{"providers": {"anthropic": {"settings": {"baseURL": "http://127.0.0.1:$MOCK_PORT/v1"}}}}
JSON
# The locale systemd gives its services (/etc/default/locale): without UTF-8, tmux changes the tabs threadd reads.
t_check "start the real wrapt-threadd" docker exec -d -u root -e LANG=C.UTF-8 "$c" sh -c 'exec wrapt-threadd serve >/tmp/threadd.log 2>&1'
t_check "threadd's control socket" docker exec "$c" timeout 30 sh -c 'until test -S /run/wrapt/threadd/control.sock; do sleep 0.2; done'

if out="$(timeout 480 node "$TESTS_DIR/driver/control-standin.mjs" --opencode-console "$c" 2>&1)"; then rc=0; else rc=$?; fi
printf '%s\n' "$out"
t_eq "the scripted control plane's console run passes" "0" "$rc"
if [ "$rc" != 0 ]; then
  printf '\n--- wrapt-threadd log ---\n'
  docker exec "$c" tail -60 /tmp/threadd.log 2>&1 | sed -E 's/fictional-[A-Za-z0-9._~+\/=-]+/[redacted]/g'
  printf '\n--- the window ---\n'
  docker exec -u dev "$c" tmux -S /run/wrapt/tmux.sock capture-pane -p -t th-20:agent 2>&1 | head -45
  printf '\n--- the windows before, from their recordings ---\n'
  docker exec "$c" sh -c 'find /run/wrapt -path "*spool*" -name "*.gz" | while read -r f; do echo "== $f"; gzip -dc "$f" | head -c 4000 | LC_ALL=C tr -cd "\\12\\40-\\176" | cut -c1-400; done' 2>&1 |
    sed -E 's/fictional-[A-Za-z0-9._~+\/=-]+/[redacted]/g' | head -80
fi
docker rm -fv "$c" >/dev/null 2>&1 || true
t_done
