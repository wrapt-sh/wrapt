#!/usr/bin/env bash
# u-12-containment-base: nothing secret or machine-specific is baked (plan G1).
# Program text that merely names a variable (a wrapper reading GH_TOKEN) is not a finding; files
# with credentials and configured environments with credential-like names or values are.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2088  # single-quoted scripts run inside the container; "~" in messages
source "$(dirname "$0")/../lib.sh"

c="$(u_start containment)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1

t_check "no SSH host keys in the image" docker exec "$c" sh -c '! ls /etc/ssh/ssh_host_* 2>/dev/null | grep -q .'
t_check "no id that gh made for the computer that built the image" docker exec "$c" test ! -e /root/.local/state/gh/device-id
t_check "/etc/machine-id exists and is empty" docker exec "$c" sh -c 'test -e /etc/machine-id && ! test -s /etc/machine-id'
t_check "dbus machine-id is not a separate baked id" docker exec "$c" sh -c '! test -s /var/lib/dbus/machine-id'

# credential files
cred_find='find / -xdev \( -path /proc -o -path /sys -o -path /dev -o -path /run \) -prune -o -type f \( -name .git-credentials -o -name .netrc -o -name .credentials.json -o -name .pypirc -o -name .npmrc -o -name auth.json -o -name credentials -o -name id_rsa -o -name id_ed25519 -o -name id_ecdsa \) -print'
t_eq "no credential files (.git-credentials, .netrc, .credentials.json, auth.json, ...)" "" "$(docker exec "$c" sh -c "$cred_find" | grep -v -e '^/usr/share/doc' -e '^/opt/mise/installs/node/[^/]*/lib/node_modules/npm/\.npmrc$' || true)"
t_check "~/.codex/auth.json is not a regular file" docker exec "$c" sh -c '! test -f /data/home/.codex/auth.json || test -L /data/home/.codex/auth.json'
t_eq "no .npmrc/.pypirc with auth lines" "" "$(docker exec "$c" sh -c 'find / -xdev \( -path /proc -o -path /sys \) -prune -o -type f \( -name .npmrc -o -name .pypirc -o -name npmrc \) -print0 | xargs -0 -r grep -lE "(_authToken|_auth=|_password|password *=)"; true')"
# Private keys outside third-party test fixtures (toolchain trees are excluded as they arrive).
t_eq "no private key material outside toolchain fixtures" "" "$(docker exec "$c" sh -c 'find / -xdev \( -path /proc -o -path /sys -o -path /dev -o -path /run -o -path /opt/wrapt -o -path /opt/mise -o -path /opt/cargo -o -path /opt/rustup -o -path /opt/corepack -o -path /usr/local/share/mise -o -path /usr/local/lib/node_modules -o -path /usr/lib/python3 -o -path /usr/share/doc \) -prune -o -type f -size -64k -print0 | xargs -0 -r grep -lE -e "-----BEGIN ([A-Z]+ )?PRIVATE KEY-----" 2>/dev/null' || true)"
t_check "no authorized_keys anywhere" docker exec "$c" sh -c '! find / -xdev \( -path /proc -o -path /sys \) -prune -o -name authorized_keys -print | grep -q .'
t_check "no docker config with auths" docker exec "$c" sh -c '! test -s /data/home/.docker/config.json || ! grep -q "\"auths\"" /data/home/.docker/config.json'

# credential values and names in configured environments
name_re='(TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|PRIVATE_?KEY|API_?KEY|ACCESS_?KEY|AUTH_?KEY|_KEY)$'
value_re='(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{20,}|sk-ant-[A-Za-z0-9_-]{10,}|sk-[A-Za-z0-9]{32,}|AKIA[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|-----BEGIN [A-Z ]*PRIVATE KEY|eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,})'
env_json="$(docker image inspect -f '{{json .Config.Env}}' "$IMAGE")"
t_eq "image Env has no credential-named variable" "" "$(jq -r '.[] | split("=")[0]' <<<"$env_json" | grep -iE "$name_re" || true)"
t_eq "image Env has no credential-looking value" "" "$(jq -r '.[]' <<<"$env_json" | grep -E "$value_re" || true)"
t_eq "image Env has container=docker" "container=docker" "$(jq -r '.[] | select(startswith("container="))' <<<"$env_json")"
t_eq "image has no Cmd/Entrypoint carrying secrets" "" "$(docker image inspect -f '{{json .Config.Entrypoint}}{{json .Config.Cmd}}' "$IMAGE" | grep -E "$value_re" || true)"
t_eq "/etc/environment has no credential-named variable" "" "$(docker exec "$c" sh -c 'cat /etc/environment' | sed 's/=.*//' | grep -iE "$name_re" || true)"
t_eq "/etc/environment has no credential-looking value" "" "$(docker exec "$c" sh -c 'cat /etc/environment' | grep -E "$value_re" || true)"
t_eq "/etc/profile.d has no credential-named export" "" "$(docker exec "$c" sh -c 'cat /etc/profile.d/*.sh' | grep -E '^[[:space:]]*(export[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*=' | sed -E 's/^[[:space:]]*(export[[:space:]]+)?//; s/=.*//' | grep -iE "$name_re" || true)"
t_eq "/etc/profile.d has no credential-looking value" "" "$(docker exec "$c" sh -c 'cat /etc/profile.d/*.sh' | grep -E "$value_re" || true)"
t_eq "systemd Environment= lines have no credential-named variable" "" "$(docker exec "$c" sh -c 'grep -rhE "^Environment(File)?=" /etc/systemd /usr/lib/systemd/system /lib/systemd/system 2>/dev/null' | sed -E 's/^Environment(File)?=//; s/^[-"]//' | tr ' ' '\n' | sed 's/=.*//' | grep -iE "$name_re" || true)"
t_eq "systemd units have no credential-looking value" "" "$(docker exec "$c" sh -c 'grep -rhE "^Environment(File)?=" /etc/systemd /usr/lib/systemd/system 2>/dev/null' | grep -E "$value_re" || true)"
t_check "managed settings env (when present) has no credential" docker exec "$c" sh -c '
  f=/etc/claude-code/managed-settings.json
  [ -f "$f" ] || exit 0
  ! jq -r ".env // {} | to_entries[] | .key" "$f" | grep -iE "'"$name_re"'"'
t_check "no credential-looking value anywhere under /etc" docker exec "$c" sh -c '! grep -rIlE -e "'"$value_re"'" /etc 2>/dev/null | grep -v -e "^/etc/ssl/certs" | grep -q .'

t_done
