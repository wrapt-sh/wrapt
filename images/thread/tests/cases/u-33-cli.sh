#!/usr/bin/env bash
# u-33-cli: the wrapt CLI reaches the endpoint of the environment document with no token, no
# keychain entry and no --server at rest; the wrapper reads refreshed tmpfs credentials at each call. It checks the
# mock server itself refuses what the gateway refuses (plan D12).
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

mock="$(start_mock mock33)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
# seccomp=unconfined: the CLI reads the Linux kernel keyring (keyctl) for a stored token, and Docker's
# default seccomp profile blocks keyctl, which makes the CLI fail instead of finding no token (a
# follow-up for the CLI). Sandboxes are privileged and have no such filter. No capability or mount is added.
c="$(u_start cli --network "$NET" --security-opt seccomp=unconfined --tmpfs /run/wrapt:rw,uid=1000,gid=1000,mode=0755)" || { t_fail "start container"; t_done; }
t_check "u_prepare" u_prepare "$c"

# --- the mock's wire contract ---------------------------------------------------------------------
V2026=2026-07-28
mcurl() { docker exec "$mock" curl -s -H 'accept: application/json, text/event-stream' -H 'content-type: application/json' "$@" "http://127.0.0.1:$MOCK_PORT/mcp"; }
meta='"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}'
# In variables: the bash of macOS takes such a text apart at its commas when it stands in the call itself.
discover="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server/discover\",\"params\":{$meta}}"
list="{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\",\"params\":{$meta}}"
t_eq "2026-07-28: server/discover lists the version" "true" \
  "$(mcurl -H "MCP-Protocol-Version: $V2026" -H 'Mcp-Method: server/discover' -d "$discover" | jq -r '.result.supportedVersions | index("2026-07-28") != null')"
t_eq "2026-07-28: tools/list has wrapt_whoami with ttlMs" "wrapt_whoami|30000" \
  "$(mcurl -H "MCP-Protocol-Version: $V2026" -H 'Mcp-Method: tools/list' -d "$list" | jq -r '.result.tools[0].name + "|" + (.result.ttlMs | tostring)')"
call="{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"wrapt_whoami\",\"arguments\":{},$meta}}"
t_eq "2026-07-28: tools/call returns structuredContent" "@maya" \
  "$(mcurl -H "MCP-Protocol-Version: $V2026" -H 'Mcp-Method: tools/call' -H 'Mcp-Name: wrapt_whoami' -d "$call" | jq -r '.result.structuredContent.user.handle')"
t_eq "2026-07-28: a missing Mcp-Name is -32020" "-32020" \
  "$(mcurl -H "MCP-Protocol-Version: $V2026" -H 'Mcp-Method: tools/call' -d "$call" | jq -r '.error.code')"
t_eq "2026-07-28: a header/_meta version mismatch is -32020" "-32020" \
  "$(mcurl -H 'MCP-Protocol-Version: 2025-11-25' -H 'Mcp-Method: tools/list' -d "$list" | jq -r '.error.code')"
t_eq "2026-07-28: a missing _meta version is -32602" "-32602" \
  "$(mcurl -H "MCP-Protocol-Version: $V2026" -H 'Mcp-Method: tools/list' -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}' | jq -r '.error.code')"
init='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fictional","version":"1"}}}'
t_eq "2025-11-25: initialize answers the version" "2025-11-25" "$(mcurl -d "$init" | jq -r '.result.protocolVersion')"
t_eq "2025-11-25: no session header is issued" "0" "$(mcurl -i -d "$init" | grep -ci '^mcp-session-id' || true)"
t_eq "2025-11-25: notifications/initialized is accepted (202)" "202" \
  "$(docker exec "$mock" curl -s -o /dev/null -w '%{http_code}' -H 'accept: application/json, text/event-stream' -H 'content-type: application/json' -d '{"jsonrpc":"2.0","method":"notifications/initialized"}' "http://127.0.0.1:$MOCK_PORT/mcp")"
t_eq "2025-11-25: tools/list and tools/call with no session" "wrapt_whoami|@maya" \
  "$(mcurl -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | jq -r '.result.tools[0].name')|$(mcurl -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"wrapt_whoami","arguments":{}}}' | jq -r '.result.structuredContent.user.handle')"
t_eq "an unknown method is -32601" "-32601" "$(mcurl -d '{"jsonrpc":"2.0","id":2,"method":"resources/list"}' | jq -r '.error.code')"
t_eq "an unknown tool is -32602 unknown tool" "-32602 unknown tool" "$(mcurl -d '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"wrapt.whoami","arguments":{}}}' | jq -r '"\(.error.code) \(.error.message)"')"
t_eq "a session header is refused (400)" "400" \
  "$(docker exec "$mock" curl -s -o /dev/null -w '%{http_code}' -H 'accept: application/json, text/event-stream' -H 'content-type: application/json' -H 'Mcp-Session-Id: abc' -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' "http://127.0.0.1:$MOCK_PORT/mcp")"
t_eq "a missing Accept is a malformed_request problem (400)" "400 malformed_request" \
  "$(docker exec "$mock" curl -s -w ' %{http_code}' -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' "http://127.0.0.1:$MOCK_PORT/mcp" | jq -Rr 'capture("(?<j>\\{.*\\}) (?<s>[0-9]+)$") | "\(.s) \(.j | fromjson | .code)"')"
t_eq "GET /mcp is 405" "405" "$(docker exec "$mock" curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$MOCK_PORT/mcp")"
rejected="$(mock_requests "$mock" | jq -s '[.[] | select(.rejected)] | length')"
t_eq "the refusals above are recorded as rejected" "8" "$rejected"
mark="$(mock_requests "$mock" | jq -s 'length')"

# --- the wrapt CLI against the mock ---------------------------------------------------------------
doc="$(jq -nc --arg u "$url" '{version: 1, endpoints: {wrapt_url: $u}}')"
t_check "apply an environment whose wrapt_url is the mock" bash -c "printf '%s' '$doc' | docker exec -i '$c' /usr/local/sbin/wrapt-apply-environment"
t_eq "agent.env carries WRAPT_URL" "WRAPT_URL=$url" "$(docker exec "$c" grep '^WRAPT_URL=' /etc/wrapt/agent.env)"
t_eq "no WRAPT_TOKEN anywhere in dev's environment" "" "$(docker exec -u dev "$c" bash -lc 'env | grep -i "^WRAPT_TOKEN" || true')"
t_eq "wrapt auth status: signed out, from the keychain store" "false" "$(docker exec -u dev "$c" bash -lc 'wrapt auth status' | jq -r '.signed_in')"

# The agent path (agent.env, as threadd gives it) and the console path (a login shell; the wrapper reads the tmpfs file itself).
out="$(docker exec -u dev -w /data/workspace "$c" bash -c 'set -a; . /etc/wrapt/agent.env; set +a; wrapt whoami' 2>&1)"
t_eq "wrapt whoami (agent environment): the mock's actor" "@maya" "$(jq -r '.user.handle' <<<"$out" 2>/dev/null)"
out="$(docker exec -u dev -w /data/workspace "$c" bash -lc 'wrapt whoami' 2>&1)"
t_eq "wrapt whoami (login shell, no --server): the mock's actor" "@maya" "$(jq -r '.user.handle' <<<"$out" 2>/dev/null)"
t_eq "wrapt tools list reaches the same endpoint" "wrapt_whoami" "$(docker exec -u dev "$c" bash -lc 'wrapt tools list' | jq -r '.tools[0].name')"

reqs="$(mock_requests "$mock" | tail -n +$((mark + 1)) | jq -s '[.[] | select(.path == "/mcp")]')"
t_eq "the mock recorded the CLI's requests on /mcp" "true" "$(jq '(length >= 3)' <<<"$reqs")"
t_eq "none carried an Authorization header" "0" "$(jq '[.[] | select(.authorization_present)] | length' <<<"$reqs")"
t_eq "none was rejected" "0" "$(jq '[.[] | select(.rejected)] | length' <<<"$reqs")"
t_eq "the CLI speaks the 2026-07-28 envelope (and only it)" "2026-07-28" "$(jq -r '[.[].flow] | unique | join(",")' <<<"$reqs")"
t_eq "the envelope headers were sent" "true" "$(jq '[.[] | select(.method == "POST") | .header_names | (index("mcp-method") != null and index("mcp-protocol-version") != null and index("accept") != null)] | all' <<<"$reqs")"
t_eq "no session header" "0" "$(jq '[.[] | select(.header_names | index("mcp-session-id"))] | length' <<<"$reqs")"

# With no file, keep the caller's token. Then rewrite tmpfs between CLI calls while the
# agent's environment stays stale; each wrapper invocation must pick up the new value.
for launch in environment file-a file-b console; do
  mark="$(mock_requests "$mock" | jq -s 'length')"
  case "$launch" in
    environment) token=fictional-wrapt-environment ;;
    file-a|file-b)
      token="fictional-wrapt-$launch"
      t_check "root delivers $launch credentials" write_agent_credentials "$c" <<<"WRAPT_TOKEN=$token"
      t_eq "$launch credential file is dev 0600" "dev:dev 600" \
        "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt/agent-credentials.env)"
      ;;
    console) token=fictional-wrapt-file-b ;;
  esac
  if [ "$launch" = console ]; then
    out="$(docker exec -u dev -w /data/workspace "$c" env -i HOME=/data/home TERM=dumb WRAPT_TOKEN=fictional-stale bash -lc 'wrapt whoami' 2>&1)"
  else
    env_token=fictional-stale
    if [ "$launch" = environment ]; then env_token="$token"; fi
    out="$(docker exec -u dev -w /data/workspace "$c" env "WRAPT_TOKEN=$env_token" bash -c 'set -a; . /etc/wrapt/agent.env; set +a; wrapt whoami' 2>&1)"
  fi
  t_eq "wrapt whoami ($launch with current credentials)" "@maya" "$(jq -r '.user.handle' <<<"$out" 2>/dev/null)"
  reqs="$(mock_requests "$mock" | tail -n +$((mark + 1)) | jq -s '[.[] | select(.path == "/mcp")]')"
  t_eq "$launch: every CLI request carries the current bearer" "true" "$(jq --arg token "$token" 'length > 0 and all(.[]; .authorization_test_token == $token and (.rejected | not))' <<<"$reqs")"
done
t_check "root scrubs console credentials" docker exec -u root "$c" rm /run/wrapt/agent-credentials.env
t_eq "the Wrapt CLI never used the recording proxy" "0" "$(mock_requests "$mock" | jq -s '[.[] | select(.proxy)] | length')"
if [ "$T_FAIL" -gt 0 ]; then printf 'last CLI stdout/stderr:\n%s\n' "$out"; mock_requests "$mock"; fi

docker rm -f "$c" "$mock" >/dev/null 2>&1 || true
t_done
