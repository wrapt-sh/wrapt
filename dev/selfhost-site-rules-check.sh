#!/usr/bin/env bash
# The rules we hand out for a site's own web server, in a real nginx and a real Caddy, behind the
# installed Caddy, into the real collector (ADR-0133). The texts are the ones the setup shows: they
# come from apps/web/src/shell/plugin-setup/forwarding.ts. Visitors have addresses in the United
# States, Germany and France; what counts is what is stored, and which consent rule the scripts say.
# Usage: dev/selfhost-site-rules-check.sh <domain> <session-file> [stack-home]
#   The stack is up with `--with-analytics --domain <domain> --home-network`. The session file is
#   the one dev/selfhost-boot-check.sh wrote (SESSION_FILE): the check adds three sites.
#   SITE_CHECK_NAME names its containers and networks (default: one of its own per run).
#   COMPOSE_PROJECT_NAME is read by Compose, for a stack that has another project name.
# Needs Docker with Compose, jq and a Node.js that reads TypeScript (.node-version). It publishes no
# port, and removes its containers and networks. Fictional data only.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
domain="${1:-}"
session="${2:-}"
home="${3:-${WRAPT_SERVER_HOME:-}}"
[ -n "$domain" ] && [ -s "$session" ] && [ -f "$home/compose.selfhost.yaml" ] \
  || { echo "usage: $0 <domain> <session-file> [stack-home]" >&2; exit 2; }
fail() { echo "FAIL: $*" >&2; exit 1; }
for tool in docker jq node openssl; do command -v "$tool" >/dev/null || fail "$tool is required"; done

name="${SITE_CHECK_NAME:-wrapt-site-check-$$}"
run="$(openssl rand -hex 4)"
base="https://$domain"
nginx_image=nginx:1.29.8-alpine
caddy_image="$(sed -n 's/^    image: \(caddy:.*\)$/\1/p' "$root/compose.selfhost.yaml")"
[ -n "$caddy_image" ] || fail "compose.selfhost.yaml names no Caddy image"
compose=(docker compose --project-directory "$home" -f "$home/compose.selfhost.yaml" --env-file "$home/.env")

# Addresses of universities, which keep them: Stanford, the Technical University of Berlin and the
# École normale supérieure in Paris. No person is behind them. The networks stay inside Docker.
US=171.64.64.64
DE=130.149.7.201
FR=129.199.96.32

tmp="$(mktemp -d)"
cleanup() {
  docker rm -f "$name-us" "$name-de" "$name-fr" "$name-direct" "$name-nginx" "$name-caddy" >/dev/null 2>&1 || true
  docker network rm "$name-us" "$name-de" "$name-fr" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

caddy_id="$("${compose[@]}" ps -q caddy)"
[ -n "$caddy_id" ] || fail "the stack in $home has no running Caddy"
read -r network caddy_ip < <(docker inspect "$caddy_id" \
  | jq -r '.[0].NetworkSettings.Networks | to_entries[0] | "\(.key) \(.value.IPAddress)"')
"${compose[@]}" exec -T caddy cat /data/caddy/pki/authorities/local/root.crt > "$tmp/ca.crt" \
  || fail "Caddy has no local authority: the stack was not started with --home-network"

# The computers of the visitors, and one that reaches the installed Caddy without any site.
limits=(--memory 128m --add-host "$domain:$caddy_ip")
idle() { docker run -d --name "$name-$1" "${limits[@]}" "${@:2}" --entrypoint sleep "$nginx_image" infinity >/dev/null; }
idle direct --network "$network"
for where in "us $US" "de $DE" "fr $FR"; do
  read -r net ip <<<"$where"
  docker network create --internal --subnet "${ip%.*}.0/24" "$name-$net" >/dev/null
  idle "$net" --network "$name-$net" --ip "$ip"
done

# api <path> <body>: a call of the administrator; the session never becomes an argument.
api() {
  printf 'Cookie: __Host-wrapt_session=%s\n%s' "$(cat "$session")" "${csrf:+X-CSRF-Token: $csrf}" \
    | docker exec -i "$name-direct" curl -sSk --max-time 20 -H @- -H "Origin: $base" \
      -H 'Content-Type: application/json' ${2:+--data-raw "$2"} "$base$1"
}
csrf=""
csrf="$(api /api/v1/bootstrap "" | jq -r '.csrf_token // empty')"
[ -n "$csrf" ] || fail "the session of the boot check is not signed in at $base"
parts="$(api /api/v1/analytics/parts "")"
jq -e '.collector == "ready"' <<<"$parts" >/dev/null || fail "the server takes no visits: $parts"
if jq -e '.country == "none"' <<<"$parts" >/dev/null; then
  echo "NOTE: this image has no country table (only a release has to have one); nothing was checked"
  exit 0
fi

# Two sites behind one nginx, and one behind Caddy. The second one asks every visitor: with the first
# version of the policy a site has the usual rules, so the version tells whose answer it is.
sites=(shop blog cafe)
host_of() { echo "www.$1-$run.example"; }
for site in "${sites[@]}"; do
  answer="$(api /api/v1/analytics/properties "$(jq -cn --arg s "$site-$run" --arg h "$(host_of "$site")" \
    '{slug:$s, name:"Example site", kind:"web", hosts:[{host:$h}]}')")"
  jq -r '.property.browser_keys[0].key // empty' <<<"$answer" > "$tmp/$site.key"
  [ -s "$tmp/$site.key" ] || fail "the site $site was not made: $(head -c 300 <<<"$answer")"
  jq -r '.property.id' <<<"$answer" > "$tmp/$site.id"
done
key_of() { cat "$tmp/$1.key"; }
answer="$(api "/api/v1/analytics/properties/blog-$run/consent-policies" '{"default_mode":"consent_required","modes":{}}')"
jq -e 'tostring | contains("consent_required")' <<<"$answer" >/dev/null || fail "no policy for the blog: $(head -c 300 <<<"$answer")"

# rule <nginx|caddy> <site>: the text the setup shows for it.
rule() {
  node --no-warnings --input-type=module -e '
    const [file, host, site, to] = process.argv.slice(1);
    const { forwardingRule } = await import(file);
    console.log(forwardingRule(host, { site, to }));
  ' "$root/apps/web/src/shell/plugin-setup/forwarding.ts" "$1" "$(host_of "$2")" "$base"
}
for text in "nginx shop" "nginx blog" "caddy cafe"; do
  read -r server site <<<"$text"
  rule "$server" "$site" > "$tmp/$site.rule" || fail "forwarding.ts gives no rule for $server (Node.js $(node --version))"
  grep -q '/_hx/' "$tmp/$site.rule" || fail "the rule for $server does not name /_hx/"
done

# An nginx that keeps every answer it passes on, and has a rule of its own for scripts. On port 81
# the rule lacks the line that turns the cache off: what the line is for.
{
  cat <<'NGINX'
proxy_cache_path /tmp/cache keys_zone=site:10m;
proxy_cache site;
proxy_cache_valid any 10m;
proxy_ignore_headers Cache-Control Expires Set-Cookie Vary;
NGINX
  for site in shop blog; do
    printf 'server {\n  listen 80;\n  server_name %s;\n  location ~* \\.js$ { return 410; }\n%s\n}\n' \
      "$(host_of "$site")" "$(cat "$tmp/$site.rule")"
  done
  printf 'server {\n  listen 81;\n%s\n}\n' "$(grep -v 'proxy_cache off;' "$tmp/shop.rule")"
} > "$tmp/nginx.conf"
# A single-page app, as the note under the rule says: everything else in a `handle` of its own.
printf 'http://%s {\n%s\nhandle {\n  root * /usr/share/caddy\n  try_files {path} /index.html\n  file_server\n}\n}\n' \
  "$(host_of cafe)" "$(cat "$tmp/cafe.rule")" > "$tmp/Caddyfile"
chmod 644 "$tmp"/{ca.crt,nginx.conf,Caddyfile}

docker create --name "$name-nginx" "${limits[@]}" --network "$network" \
  -v "$tmp/nginx.conf:/etc/nginx/conf.d/default.conf:ro" "$nginx_image" >/dev/null
docker create --name "$name-caddy" "${limits[@]}" --network "$network" -e SSL_CERT_FILE=/ca.crt \
  -v "$tmp/ca.crt:/ca.crt:ro" -v "$tmp/Caddyfile:/etc/caddy/Caddyfile:ro" "$caddy_image" >/dev/null
for net in us de fr; do
  docker network connect --alias "$(host_of shop)" --alias "$(host_of blog)" "$name-$net" "$name-nginx"
  docker network connect --alias "$(host_of cafe)" "$name-$net" "$name-caddy"
done
docker start "$name-nginx" "$name-caddy" >/dev/null
sleep 1
for server in nginx caddy; do
  [ "$(docker inspect -f '{{.State.Running}}' "$name-$server")" = true ] \
    || fail "$server does not take the rule: $(docker logs "$name-$server" 2>&1 | tail -n 3)"
done

# fetch <visitor> <url> [curl args...]: a request of that visitor.
fetch() { docker exec "$name-$1" curl -sSk --max-time 20 "${@:3}" "$2"; }
# visit <visitor> <url> <site> <path> <granted|undecided> [curl args...]: one page view, as the
# tracker sends it. The head of the answer is in $tmp/head.
visit() {
  local now body
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  body="$(jq -cn --arg k "$(key_of "$3")" --arg now "$now" --arg id "$(openssl rand -hex 16)" \
    --arg host "$(host_of "$3")" --arg path "$4" --arg consent "$5" \
    '{writeKey:$k, sentAt:$now, batch:[{type:"page", messageId:$id, timestamp:$now, anonymousId:$id,
      context:({library:{name:"site-check", version:"1"},
        page:{path:$path, url:("https://" + $host + $path), title:"Page"}}
        + (if $consent == "granted" then {consent:{analytics:"granted"}} else {} end))}]}')"
  fetch "$1" "$2/_hx/e" -o /dev/null -D - -X POST -H 'Content-Type: text/plain' --data-raw "$body" \
    -A 'Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0' "${@:6}" > "$tmp/head"
}
taken() { grep -q '^HTTP/[0-9.]* 202' "$tmp/head" || fail "$1: the visit was not taken: $(head -n 1 "$tmp/head")"; }
# stored <paths as SQL>: the visits of this run, one a line, with the site they were counted for.
stored() {
  "${compose[@]}" exec -T clickhouse sh -c \
    'clickhouse-client --user "$CLICKHOUSE_USER" --password "$CLICKHOUSE_PASSWORD" -q "$0"' \
    "select transform(property_id, [$(cat "$tmp"/{blog,cafe,shop}.id | paste -sd, -)], ['blog', 'cafe', 'shop'], 'other') as site,
       path, country, consent_analytics, id_mode
     from analytics.events where endsWith(host, '-$run.example') and $1 order by site, path" | tr '\t' ' '
}
# after <path>: waits for the last visit of a group.
after() {
  local rows
  for _ in $(seq 1 45); do
    rows="$(stored "path = '$1'")" || fail "the stored visits cannot be read"
    [ -n "$rows" ] && return 0
    sleep 1
  done
  fail "the visit to $1 was not stored"
}

# rule_in <visitor> <url> [curl args...]: the consent rule a script starts with, and its version.
rule_in() {
  fetch "$@" | sed -n '1s/^self\.__hxp=\({.*}\);$/\1/p' | jq -r '"\(.mode) \(.version)"' || true
}
says() {
  local got
  got="$(rule_in "${@:2}")"
  [ "$got" = "$1" ] || fail "$2 asks for $3 and is told '$got', expected '$1'"
}
# The collector hears of new sites and policies after a few seconds.
for want in "shop consent_required 1" "blog consent_required 2" "cafe consent_required 1"; do
  read -r site rule <<<"$want"
  got=""
  for _ in $(seq 1 45); do
    got="$(rule_in direct "$base/_hx/s.js" -H "X-Wrapt-Site-Host: $(host_of "$site")")"
    [ "$got" = "$rule" ] && break
    sleep 1
  done
  [ "$got" = "$rule" ] || fail "the script of the new site $site says '$got' to an unknown visitor, expected '$rule'"
done

# The table in the image is the one of this month, so its answers are looked at first.
for at in "US $US" "DE $DE" "FR $FR"; do
  read -r country ip <<<"$at"
  visit direct "$base" shop "/table-$country" granted \
    -H "X-Wrapt-Site-Host: $(host_of shop)" -H "X-Wrapt-Visitor-Address: $ip"
  taken "the look at the table"
done
after /table-FR
for at in "US $US" "DE $DE" "FR $FR"; do
  read -r country ip <<<"$at"
  says="$(stored "path = '/table-$country'" | cut -d' ' -f3)"
  [ "$says" = "$country" ] || fail "the country table of this image puts $ip in '${says:-nothing}', and this \
check needs an address in $country. The rules may be fine: choose another address in ${0##*/}"
done
echo "ok: the country table knows the three addresses"

# Every case through both servers. What a visitor may be stored with is in the list below.
for site in shop cafe; do
  url="http://$(host_of "$site")"
  visit us "$url" "$site" /us undecided
  taken "a visitor from the United States through $site"
  grep -qi '^set-cookie: _hx_id=' "$tmp/head" || fail "$site: a visitor who may be measured gets no cookie"
  visit de "$url" "$site" /de undecided
  taken "a visitor from Germany through $site"
  visit de "$url" "$site" /de-agreed granted
  visit fr "$url" "$site" /fr undecided
  taken "a visitor from France through $site"
  if grep -qi '^set-cookie:' "$tmp/head"; then fail "$site: a visitor from France gets a cookie before consent"; fi
  # The site stands behind a proxy in the United States that the rule takes for the visitor. The
  # proxy names the German visitor, as Cloudflare does and as others do.
  visit us "$url" "$site" /de-behind-cloudflare undecided -H "CF-Connecting-IP: $DE" -H "X-Forwarded-For: $DE"
  visit us "$url" "$site" /de-behind-a-proxy undecided -H "X-Forwarded-For: $DE"
  # The visitor names another address and another site.
  forged=(-H "X-Wrapt-Visitor-Address: $US" -H "X-Wrapt-Site-Host: $(host_of blog)")
  visit de "$url" "$site" /de-forged undecided "${forged[@]}"
  visit de "$url" "$site" /de-forged-agreed granted "${forged[@]}"
done
# Without a rule at a site: nobody says who visits. With consent it counts, from an unknown country.
visit direct "$base" shop /nobody-named undecided
site_only=(-H "X-Wrapt-Site-Host: $(host_of shop)")
visit direct "$base" shop /no-address undecided "${site_only[@]}"
visit direct "$base" shop /no-address-agreed granted "${site_only[@]}"
taken "a visit without an address"
after /no-address-agreed
# Batches are written side by side, so an earlier one may still be on its way.
sleep 3

cat > "$tmp/expected" <<'LIST'
cafe /de-agreed DE granted cookie
cafe /de-forged-agreed DE granted cookie
cafe /fr FR exempt cookieless
cafe /us US not_required cookie
shop /de-agreed DE granted cookie
shop /de-forged-agreed DE granted cookie
shop /fr FR exempt cookieless
shop /no-address-agreed ZZ granted cookie
shop /us US not_required cookie
LIST
stored "not startsWith(path, '/table-')" | sed 's/^www //' > "$tmp/stored"
diff "$tmp/expected" "$tmp/stored" >&2 || fail "what is stored (>) is not what the visitors allow (<); shop is behind nginx, cafe behind Caddy"
echo "ok: nginx and Caddy name the right site, visitor and country, and nobody is counted before consent"

shop="http://$(host_of shop)" blog="http://$(host_of blog)" cafe="http://$(host_of cafe)"
for file in s.js sx.js; do
  # One after the other through the nginx that keeps every answer, twice.
  for _ in 1 2; do
    says "full 1" us "$shop/_hx/$file"
    says "consent_required 2" us "$blog/_hx/$file"
    says "consent_required 1" de "$shop/_hx/$file"
    says "exempt_measurement 1" fr "$shop/_hx/$file"
    says "consent_required 2" fr "$blog/_hx/$file"
  done
  says "full 1" us "$cafe/_hx/$file"
  says "consent_required 1" de "$cafe/_hx/$file" "${forged[@]}"
  says "exempt_measurement 1" fr "$cafe/_hx/$file"
  says "consent_required 1" direct "$base/_hx/$file" "${site_only[@]}"
done
# The signed policy, which a site's own server reads: also the one of the site.
version_in() { node -e 'console.log(JSON.parse(Buffer.from(process.argv[1].split(".")[1], "base64url")).version)' "$(fetch "$@")"; }
for want in "1 $shop" "2 $blog" "1 $cafe"; do
  read -r version url <<<"$want"
  got="$(version_in de "$url/_hx/policy")"
  [ "$got" = "$version" ] || fail "$url/_hx/policy is version ${got:-none}, expected $version"
done
[ "$(fetch direct "$base/_hx/s.js" -o /dev/null -w '%{http_code}')" = 404 ] || fail "a script for no site"
echo "ok: each visitor of each site gets the right answer, also through an nginx that keeps every answer"

says "full 1" us "$shop:81/_hx/s.js"
[ "$(rule_in de "$shop:81/_hx/s.js")" = "full 1" ] \
  || fail "nginx keeps no answers here even without 'proxy_cache off': the check above proves nothing"
echo "ok: without the line 'proxy_cache off' it would hand on the answer of another visitor"
echo "ok: the rules for a site's own web server passed"
