#!/usr/bin/env bash
# u-14-apply-environment: wrapt-apply-environment renders every file of plan section 5.3 from
# one JSON document, is idempotent, and writes nothing for an invalid document.
# shellcheck source=../lib.sh
# shellcheck source-path=SCRIPTDIR
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

c="$(u_start applyenv)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare"
docker cp "$TESTS_DIR/fixtures" "$c:/tmp/fx" || { t_fail "docker cp fixtures"; t_done; }
apply=/usr/local/sbin/wrapt-apply-environment
fx=/tmp/fx

# Every path the start contract may write; a snapshot of content (and, for "touched", metadata).
paths='/etc/docker/daemon.json /etc/environment /etc/profile.d/wrapt.sh /etc/wrapt/agent.env /etc/wrapt/threadd.json /etc/codex/config.toml /run/wrapt/ssh/user_ca.pub /data/home/.docker/config.json'
snap_content() { docker exec "$c" sh -c "for p in $paths; do if [ -e \$p ]; then sha256sum \$p; else echo \"absent \$p\"; fi; done"; }
snap_meta() { docker exec "$c" sh -c "for p in $paths; do stat -c '%n %i %Y.%y %s' \$p 2>/dev/null || echo \"absent \$p\"; done"; }

# --- a valid, complete document ---------------------------------------------------------------
t_check "valid document applies (file argument, template from the fixture)" docker exec -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply $fx/environment.json
d="$(docker exec "$c" cat /etc/docker/daemon.json)"
t_eq "daemon.json keeps data-root from the base" "/data/docker" "$(jq -r '.["data-root"]' <<<"$d")"
t_eq "daemon.json keeps the log limits from the base" "json-file" "$(jq -r '.["log-driver"]' <<<"$d")"
t_eq "daemon.json registry-mirrors" '["https://mirror.sb.example"]' "$(jq -c '.["registry-mirrors"]' <<<"$d")"
# Docker drops its own default, this computer, as soon as the list is given (29.10).
t_eq "daemon.json insecure-registries: the given one, and as ever this computer" '["registry.sb.example:5000","127.0.0.0/8","::1/128"]' "$(jq -c '.["insecure-registries"]' <<<"$d")"
t_eq "daemon.json proxies http-proxy" "http://proxy.sb.example:3128" "$(jq -r '.proxies["http-proxy"]' <<<"$d")"
t_eq "daemon.json proxies https-proxy" "http://proxy.sb.example:3128" "$(jq -r '.proxies["https-proxy"]' <<<"$d")"
t_eq "daemon.json proxies no-proxy" "localhost,127.0.0.1,.sb.example" "$(jq -r '.proxies["no-proxy"]' <<<"$d")"

env_file="$(docker exec "$c" cat /etc/environment)"
for kv in WRAPT_URL=https://mcp.sb.example WRAPT_MCP_URL=https://mcp.sb.example/mcp; do
  k="${kv%%=*}"; v="${kv#*=}"
  t_eq "/etc/environment $k" "$v" "$(grep -E "^$k=" <<<"$env_file" | head -1 | sed -E 's/^[^=]+=//; s/^"//; s/"$//')"
  t_eq "profile.d/wrapt.sh exports $k" "$v" "$(docker exec "$c" bash -c ". /etc/profile.d/wrapt.sh; echo \"\${$k}\"")"
done
t_check "/etc/environment keeps the base PATH" grep -q '^PATH=' <<<"$env_file"
for path in /etc/environment /etc/profile.d/wrapt.sh /etc/wrapt/agent.env; do
  t_eq "$path has no proxy variables, even with the Docker proxy block" "" \
    "$(docker exec "$c" sh -c 'grep -iE "^(export )?[A-Za-z_]*_proxy=" "$1" || true' _ "$path")"
  t_eq "$path has no Acme runtime variables: the URL and token arrive together" "" \
    "$(docker exec "$c" sh -c 'grep -nE "^(export )?ACME_(API_URL|BASE_URL|API_TOKEN)=" "$1" || true' _ "$path")"
done
t_eq "OTel variables stay out of /etc/environment and profile.d" "" "$(docker exec "$c" sh -c 'grep -hE "OTEL|CLAUDE_CODE" /etc/environment /etc/profile.d/wrapt.sh || true')"

agent="$(docker exec "$c" cat /etc/wrapt/agent.env)"
for kv in WRAPT_URL=https://mcp.sb.example WRAPT_MCP_URL=https://mcp.sb.example/mcp \
  CLAUDE_CODE_ENABLE_TELEMETRY=1 OTEL_METRICS_EXPORTER=otlp OTEL_LOGS_EXPORTER=otlp OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf \
  OTEL_EXPORTER_OTLP_ENDPOINT=https://otel.sb.example; do
  t_check "agent.env has $kv" grep -qxF "$kv" <<<"$agent"
done
# No credential-like assignments at rest. The credentials profile reads only the tmpfs file at login.
cred_names() { docker exec "$c" sh -c "grep -hiE '^(export )?[A-Za-z_]*(token|secret|password|key|auth)[A-Za-z_]*=' /etc/wrapt/agent.env /etc/environment /etc/profile.d/*.sh | sort -u"; }
t_eq "no credential-like name in agent.env, /etc/environment or profile.d" "" "$(cred_names)"

dc="$(docker exec "$c" cat /data/home/.docker/config.json)"
t_eq "~/.docker/config.json proxies.default.httpProxy" "http://proxy.sb.example:3128" "$(jq -r '.proxies.default.httpProxy' <<<"$dc")"
t_eq "~/.docker/config.json proxies.default.noProxy" "localhost,127.0.0.1,.sb.example" "$(jq -r '.proxies.default.noProxy' <<<"$dc")"
t_eq "~/.docker is owned by dev" "dev:dev" "$(docker exec "$c" stat -c '%U:%G' /data/home/.docker /data/home/.docker/config.json | sort -u | tr '\n' ' ' | sed 's/ $//')"

cfg="$(docker exec "$c" cat /etc/codex/config.toml)"
t_check "codex config renders [mcp_servers.wrapt] url" grep -qxF 'url = "http://127.0.0.1:874/mcp"' <<<"$cfg"
t_eq "codex Wrapt MCP has no bearer or header settings" "" "$(grep -nE 'bearer_token_env_var|http_headers|env_http_headers' <<<"$cfg" || true)"
t_eq "codex never renders an environment table or literal credential assignment for an MCP server" "" "$(grep -nE '^\[mcp_servers\.[A-Za-z0-9_-]+\.env\]|^[[:space:]]*[A-Za-z_]*(TOKEN|SECRET)[A-Za-z_]*[[:space:]]*=' <<<"$cfg" || true)"
t_check "codex config renders [otel] with an endpoint" grep -q 'https://otel.sb.example' <<<"$cfg"
t_check "codex config has no unexpanded placeholder" bash -c '! grep -q "{{" <<<"$1"' _ "$cfg"

t_eq "user_ca.pub matches the document" "$(jq -r .ssh_user_ca "$TESTS_DIR/fixtures/environment.json")" "$(docker exec "$c" cat /run/wrapt/ssh/user_ca.pub)"
t_eq "user_ca.pub is root 0644" "root:root 644" "$(docker exec "$c" stat -c '%U:%G %a' /run/wrapt/ssh/user_ca.pub)"
t_check "no threadd block: no tunnel settings file" docker exec "$c" sh -c '! test -e /etc/wrapt/threadd.json'
t_check "document with threadd applies" docker exec -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply $fx/environment-threadd.json
t_eq "threadd.json contains exactly the given settings" "$(jq -Sc .threadd "$TESTS_DIR/fixtures/environment-threadd.json")" "$(docker exec "$c" jq -Sc . /etc/wrapt/threadd.json)"
t_eq "threadd.json is root 0644" "root:root 644" "$(docker exec "$c" stat -c '%U:%G %a' /etc/wrapt/threadd.json)"
t_eq "threadd settings preserve the SSH CA" "$(jq -r .ssh_user_ca "$TESTS_DIR/fixtures/environment-threadd.json")" "$(docker exec "$c" cat /run/wrapt/ssh/user_ca.pub)"
t_eq "no stray temp files next to the outputs" "" "$(docker exec "$c" find /etc/docker /etc/wrapt /etc/profile.d /etc/codex /run/wrapt/ssh /data/home/.docker -name '.*' -type f)"

# --- idempotence: second run (stdin this time) gives the same bytes ------------------------------
before="$(snap_content)"
meta_before="$(snap_meta)"
if docker exec -i -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply <"$TESTS_DIR/fixtures/environment-threadd.json"; then t_ok "second run reads the document from stdin"; else t_fail "second run (stdin) failed"; fi
t_eq "second run leaves byte-identical files" "$before" "$(snap_content)"
t_eq "second run leaves file metadata unchanged" "$meta_before" "$(snap_meta)"

# --- invalid documents change nothing ----------------------------------------------------------
before="$(snap_content)"
meta_before="$(snap_meta)"
for f in "$TESTS_DIR"/fixtures/environment-invalid/*.json; do
  n="$(basename "$f")"
  if out="$(docker exec -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply "$fx/environment-invalid/$n" 2>&1)"; then
    rc=0
  else
    rc=$?
  fi
  t_eq "$n is rejected with exit status 2" "2" "$rc"
  if [ "$rc" != 2 ]; then printf 'invalid document %s returned %s:\n%s\n' "$n" "$rc" "$out"; fi
  if [ "$n" = acme-url-in-document.json ]; then
    t_check "$n uses the unknown-field validation path" grep -F 'unknown field endpoints.acme_api_url' <<<"$out"
    if ! grep -qF 'unknown field endpoints.acme_api_url' <<<"$out"; then printf 'rejection output:\n%s\n' "$out"; fi
  fi
done
t_eq "invalid documents leave every file byte-identical" "$before" "$(snap_content)"
t_eq "invalid documents touch no file (inode, mtime, size)" "$meta_before" "$(snap_meta)"
t_fails "a missing document argument file fails" docker exec "$c" $apply /tmp/fx/does-not-exist.json
t_fails "an empty stdin fails" bash -c "docker exec -i '$c' $apply </dev/null"

# --- a minimal document resets the optional outputs ------------------------------------------------
t_check "minimal document applies" docker exec -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply $fx/environment-minimal.json
t_eq "minimal: daemon.json equals the base" "$(docker exec "$c" jq -S . /etc/docker/daemon.base.json)" "$(docker exec "$c" cat /etc/docker/daemon.json)"
t_check "minimal: no proxy in /etc/environment" docker exec "$c" sh -c '! grep -qi proxy /etc/environment'
t_check "minimal: no proxy in profile.d" docker exec "$c" sh -c '! grep -qi proxy /etc/profile.d/wrapt.sh'
t_eq "minimal: no Acme runtime variables and no WRAPT_MCP_URL anywhere" "" "$(docker exec "$c" sh -c 'grep -hE "^(export )?(ACME_(API_URL|BASE_URL|API_TOKEN)|WRAPT_MCP_URL)=" /etc/environment /etc/profile.d/wrapt.sh /etc/wrapt/agent.env || true')"
t_check "minimal: no telemetry in agent.env" docker exec "$c" sh -c '! grep -q OTEL /etc/wrapt/agent.env'
t_check "minimal: the docker client proxy is gone" docker exec "$c" sh -c '! jq -e ".proxies.default" /data/home/.docker/config.json >/dev/null'
t_check "minimal: no [otel] in the codex config" docker exec "$c" sh -c '! grep -q otel /etc/codex/config.toml'
t_check "minimal: user_ca.pub removed" docker exec "$c" sh -c '! test -e /run/wrapt/ssh/user_ca.pub'
t_check "minimal: stale threadd.json removed" docker exec "$c" sh -c '! test -e /etc/wrapt/threadd.json'
t_check "minimal: the base PATH survives" docker exec "$c" grep -q '^PATH=' /etc/environment

t_check "minimal: no Wrapt MCP block without an upstream" docker exec "$c" sh -c '! grep -qF "[mcp_servers.wrapt]" /etc/codex/config.toml'

# --- each optional threadd setting can stand alone; an empty object stays empty -----------------
for block in '{"tunnel_addr":"tunnel.sb.wrapt.example:443"}' '{"tunnel_server_name":"tunnel.sb.wrapt.example"}' '{}'; do
  t_check "partial threadd block applies: $block" docker exec -i -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply <<<"{\"version\":1,\"threadd\":$block}"
  t_eq "partial threadd block omits absent keys" "$(jq -Sc . <<<"$block")" "$(docker exec "$c" jq -Sc . /etc/wrapt/threadd.json)"
done
t_check "minimal document clears an empty threadd config too" docker exec -e WRAPT_CODEX_TEMPLATE=$fx/codex-config.toml.tmpl "$c" $apply $fx/environment-minimal.json
t_check "minimal: threadd.json remains absent" docker exec "$c" sh -c '! test -e /etc/wrapt/threadd.json'

t_done
