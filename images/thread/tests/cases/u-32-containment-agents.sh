#!/usr/bin/env bash
# u-32-containment-agents: no credential lives in the image or on /data (plan G3, ADR-0054 D1,
# M1): the installed plugin delegates auth to threadd's loopback forwarder; git and gh get a token only from
# wrapt-threadd (proven with a fake that returns a fictional one) and the daemon returns none; a
# fictional Codex seat login placed on tmpfs is used through the symlink and found nowhere else.
# The Claude half (a fictional CLAUDE_CODE_OAUTH_TOKEN passed to `claude -p`) is in u-40-claude.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

# The Codex seat directory is a real tmpfs, as the runtime makes it (uid 1000 = dev).
c="$(u_start containment-agents --network none --tmpfs /run/wrapt/codex-auth:rw,uid=1000,gid=1000,mode=0700)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
as_dev() { docker exec -u dev -w /data/workspace "$c" "$@"; }

# --- the installed plugin delegates auth to threadd -------------------------------------------------
t_eq "Wrapt MCP config contains only transport and loopback URL" \
  '{"wrapt":{"type":"http","url":"http://127.0.0.1:874/mcp"}}' \
  "$(as_dev jq -cS . /opt/wrapt/plugins/wrapt/.mcp.json)"
t_check "the unused installed auth helper is absent" docker exec "$c" test ! -e /opt/wrapt/plugins/wrapt/bin/auth-headers

# --- the real binary without a running daemon (plan D10) --------------------------------------------
threadd_version="$(as_dev wrapt-threadd --version)"
t_check "wrapt-threadd reports its crate version" grep -qE '^[0-9]+\.[0-9]+\.[0-9]+$' <<<"$threadd_version"
t_check "the daemon socket is absent in this unbooted container" docker exec "$c" test ! -S /run/wrapt/threadd/threadd.sock
t_eq "git-credential get returns nothing without a daemon/credential" "" "$(printf 'protocol=https\nhost=github.com\n\n' | docker exec -i -u dev "$c" wrapt-threadd git-credential get)"
t_check "git-credential exits 0" bash -c "printf 'host=github.com\n\n' | docker exec -i -u dev '$c' wrapt-threadd git-credential get"
spool=/run/wrapt/threadd-stub/hooks.jsonl
docker exec -u dev "$c" rm -f "$spool"
echo '{"hook_event_name":"SessionStart","session_id":"s-1"}' | docker exec -i -u dev "$c" wrapt-threadd hook SessionStart
as_dev wrapt-threadd hook codex-notify '{"type":"agent-turn-complete","turn-id":"t-1"}'
echo 'not json' | docker exec -i -u dev "$c" wrapt-threadd hook Stop
spooled="$(docker exec "$c" cat "$spool" 2>/dev/null)"
t_eq "a Claude hook spools {event, payload} from stdin" "SessionStart|s-1" "$(jq -rs '.[0] | "\(.event)|\(.payload.session_id)"' <<<"$spooled")"
t_eq "codex-notify spools the last argument" "codex-notify|agent-turn-complete" "$(jq -rs '.[1] | "\(.event)|\(.payload.type)"' <<<"$spooled")"
t_eq "a payload that is not JSON is kept as text" "Stop|not json" "$(jq -rs '.[2] | "\(.event)|\(.payload)"' <<<"$spooled")"
docker exec "$c" rm -rf /run/wrapt/threadd-stub
t_check "the spool directory is created when it is missing (as root; tmpfiles makes it for dev)" bash -c "echo '{}' | docker exec -i '$c' wrapt-threadd hook Notification && docker exec '$c' test -s $spool"
# Boot restores ownership even when an earlier root hook had to create the fallback itself.
t_check "tmpfiles restores the shared fallback spool for dev" docker exec "$c" systemd-tmpfiles --create /etc/tmpfiles.d/wrapt.conf
echo '{}' | docker exec -i -u dev "$c" wrapt-threadd hook Notification
t_eq "dev can still append to the spool (2 lines)" "2" "$(docker exec "$c" sh -c "wc -l < $spool" | tr -d " ")"
elapsed_ms="$(docker exec -u dev "$c" bash -c 's=$(date +%s%N); echo "{}" | wrapt-threadd hook PreToolUse; echo $((($(date +%s%N) - s) / 1000000))')"
t_eq "a fallback hook is not blocked (under 2 s, not a latency gate)" "ok" "$([ "$elapsed_ms" -lt 2000 ] && echo ok || echo "took ${elapsed_ms} ms")"

# --- git and gh take their credential from wrapt-threadd ------------------------------------------------------
t_eq "git's system credential helper is wrapt-threadd" '!wrapt-threadd git-credential' "$(as_dev git config --system --get credential.helper)"
t_eq "git's default branch is main" "main" "$(as_dev git config --system --get init.defaultBranch)"
t_eq "gh on dev's PATH is the wrapper" "/usr/local/bin/gh" "$(as_dev bash -c 'command -v gh')"
t_check "the real gh runs (offline) through the wrapper" as_dev gh --version
t_fails "git credential fill gets nothing without credentials" as_dev env GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false SSH_ASKPASS=/bin/false bash -c "printf 'protocol=https\nhost=github.com\n\n' | git credential fill"
t_fails "gh auth token finds no token without credentials" as_dev env -u GH_TOKEN -u GITHUB_TOKEN gh auth token

# A fake daemon (a test file, copied in) that answers like the real one will for github.com.
fake="$(mktemp)"
cat >"$fake" <<'FAKE'
#!/bin/sh
# Fictional wrapt-threadd for the test: git-credential get answers for github.com only.
if [ "$1" = "git-credential" ] && [ "$2" = "get" ]; then
  input="$(cat)"
  case "$input" in
    *host=github.com*) printf 'username=x-access-token\npassword=fictional-github-token-0001\n' ;;
  esac
fi
exit 0
FAKE
docker exec "$c" cp /usr/local/bin/wrapt-threadd /tmp/wrapt-threadd.real
docker cp "$fake" "$c:/usr/local/bin/wrapt-threadd" && docker exec "$c" chmod 0755 /usr/local/bin/wrapt-threadd
rm -f "$fake"
t_eq "git credential fill (system helper) returns the fake's password" "fictional-github-token-0001" \
  "$(as_dev env GIT_TERMINAL_PROMPT=0 bash -c "printf 'protocol=https\nhost=github.com\n\n' | git credential fill" | sed -n 's/^password=//p')"
t_eq "...but not for another host" "" \
  "$(as_dev env GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false bash -c "printf 'protocol=https\nhost=git.other.example\n\n' | git credential fill" 2>/dev/null | sed -n 's/^password=//p')"
t_eq "gh auth token uses the token the helper returns" "fictional-github-token-0001" "$(as_dev env -u GH_TOKEN -u GITHUB_TOKEN gh auth token)"
t_eq "a GH_TOKEN already in the environment wins" "fictional-env-token" "$(as_dev env GH_TOKEN=fictional-env-token gh auth token)"
docker exec "$c" mv /tmp/wrapt-threadd.real /usr/local/bin/wrapt-threadd
t_eq "the real binary is restored" "$threadd_version" "$(as_dev wrapt-threadd --version)"

# --- the Codex seat login: on tmpfs, reached through the symlink, found nowhere else -----------------------------------
secret="$(jq -r .OPENAI_API_KEY "$TESTS_DIR/fixtures/seat/auth.json")"
t_eq "~/.codex/auth.json points into tmpfs" "/run/wrapt/codex-auth/auth.json" "$(docker exec "$c" readlink /data/home/.codex/auth.json)"
t_check "without the seat file, codex is not logged in" bash -c "! docker exec -u dev '$c' codex login status"
docker exec "$c" touch /tmp/before-login
docker exec -i -u dev "$c" sh -c 'umask 077; cat > /run/wrapt/codex-auth/auth.json' <"$TESTS_DIR/fixtures/seat/auth.json"
status="$(as_dev codex login status 2>&1)"
t_check "codex login status reports the login through the symlink" grep -q 'Logged in' <<<"$status"
t_eq "the status does not print the whole credential" "0" "$(grep -cF "$secret" <<<"$status" || true)"
t_eq "the config says: file store, not a keyring" 'cli_auth_credentials_store = "file"' "$(docker exec "$c" grep '^cli_auth_credentials_store' /etc/codex/config.toml)"
t_check "the symlink is still a symlink after codex ran" docker exec "$c" test -L /data/home/.codex/auth.json
t_eq "the credential file is on a tmpfs mount" "tmpfs" "$(docker exec "$c" df --output=fstype /run/wrapt/codex-auth | tail -1 | tr -d ' ')"
t_check "the seat file holds the credential" docker exec "$c" grep -qF "$secret" /run/wrapt/codex-auth/auth.json
# Nothing codex (or anything else) wrote to the image's filesystem since the login holds it; -xdev keeps
# the tmpfs out of the scan, and the fixed places are scanned whole.
t_eq "no file written since the login holds the credential" "" "$(docker exec "$c" sh -c "find / -xdev \\( -path /proc -o -path /sys \\) -prune -o -type f -newer /tmp/before-login -print0 | xargs -0 -r grep -lIF -e '$secret' 2>/dev/null")"
t_eq "no file under /data, /etc, /root, /home, /tmp, /var, /usr/local, /opt/wrapt/plugins holds it" "" "$(docker exec "$c" sh -c "grep -rIlF -e '$secret' /data /etc /root /home /tmp /var /usr/local /opt/wrapt/plugins 2>/dev/null")"
t_eq "no regular auth.json under /data" "0" "$(docker exec "$c" find /data -name auth.json -type f | wc -l | tr -d ' ')"

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
