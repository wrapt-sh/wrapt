#!/usr/bin/env bash
# u-50-mirrors: the shipped image records that mirrors were skipped (no build credential, plan D11); the
# installed 80-mirrors.sh, run against a fixture bare repository with the network disabled, creates a bare
# mirror, warms the caches from the fixture's lockfiles and leaves no credential in the mirror.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

c="$(u_start mirrors --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

# --- the image as shipped ---------------------------------------------------------------------------------
t_eq "image.json mirrors is []" "[]" "$(docker exec "$c" jq -c .mirrors /etc/wrapt/image.json)"
t_eq "image.json mirrors_skipped" "no build credential" "$(docker exec "$c" jq -r .mirrors_skipped /etc/wrapt/image.json)"
t_check "no mirror is baked without a credential" docker exec "$c" sh -c '! ls /opt/wrapt/mirrors/*.git >/dev/null 2>&1'
t_check "the step is installed, root-owned and executable" docker exec "$c" sh -c 'test -x /usr/local/lib/wrapt/provision.d/80-mirrors.sh && test "$(stat -c %U /usr/local/lib/wrapt/provision.d/80-mirrors.sh)" = root'
# The token can only reach git through the environment of one command (no `git config`, no URL user info).
t_check "the step passes the credential only through GIT_CONFIG_* environment" docker exec "$c" sh -c '
  f=/usr/local/lib/wrapt/provision.d/80-mirrors.sh
  grep -q GIT_CONFIG_VALUE_0 "$f" && ! grep -nE "git config( --global| --system)? [^-]*(extraheader|credential)|x-access-token:[^%]*@" "$f"'

# --- the credentialed path, against a fixture --------------------------------------------------------------
docker cp "$TESTS_DIR/fixtures/make-mirror-fixture.sh" "$c:/tmp/make-mirror-fixture.sh" || t_fail "copy the fixture script"
t_check "create the fixture bare repository" docker exec "$c" bash /tmp/make-mirror-fixture.sh /tmp/fixture
# A fictional token file must not appear anywhere in the output.
token="fictional-token-$RUNID-not-a-secret"
docker exec "$c" sh -c "printf '%s' '$token' >/tmp/fixture-token"

# The shipped list is empty (ADR-0121, N4, N5): with a credential and no configured repositories the step
# records the skip and succeeds instead of failing the build.
out="$(docker exec -e WRAPT_MIRROR_URL_TEMPLATE='file:///tmp/fixture/{repo}.git' -e WRAPT_MIRROR_REPOS= \
  -e WRAPT_MIRROR_TOKEN_FILE=/tmp/fixture-token "$c" /usr/local/lib/wrapt/provision.d/80-mirrors.sh 2>&1)"
rc=$?
if [ "$rc" = 0 ]; then t_ok "80-mirrors.sh with a credential and an empty list exits 0"; else t_fail "80-mirrors.sh with an empty list exits 0 (exit $rc)" "$out"; fi
t_eq "an empty repository list is recorded as a skip" "no repositories configured" "$(docker exec "$c" jq -r .mirrors_skipped /etc/wrapt/image.d/80-mirrors.json)"
t_eq "an empty repository list mirrors nothing" "[]" "$(docker exec "$c" jq -c .mirrors /etc/wrapt/image.d/80-mirrors.json)"
t_eq "the shipped versions.toml lists no repository" "0" "$(docker exec "$c" bash -c 'source /usr/local/lib/wrapt/lib/common.sh; version mirrors.repos | wc -l')"

out="$(docker exec -e WRAPT_MIRROR_URL_TEMPLATE='file:///tmp/fixture/{repo}.git' -e WRAPT_MIRROR_REPOS=fixture-app \
  -e WRAPT_MIRROR_TOKEN_FILE=/tmp/fixture-token "$c" /usr/local/lib/wrapt/provision.d/80-mirrors.sh 2>&1)"
rc=$?
if [ "$rc" = 0 ]; then t_ok "80-mirrors.sh succeeds with no network"; else t_fail "80-mirrors.sh succeeds with no network (exit $rc)" "$out"; fi
printf '%s\n' "$out" | sed 's/^/  | /' | tail -15

m=/opt/wrapt/mirrors/fixture-app.git
t_eq "the mirror is a bare repository" "true" "$(docker exec "$c" git -C "$m" rev-parse --is-bare-repository 2>&1)"
t_eq "the mirror has the fixture's branch" "refs/heads/main" "$(docker exec "$c" git -C "$m" for-each-ref --format='%(refname)' refs/heads 2>&1)"
t_eq "the mirror is root-owned" "root:root" "$(docker exec "$c" stat -c %U:%G "$m")"
t_eq "no mirror file is owned by anyone else" "" "$(docker exec "$c" find /opt/wrapt/mirrors /opt/wrapt/cache ! -user root)"

# caches warmed from the lockfiles, offline
t_check "the pnpm store was created" docker exec "$c" test -d /opt/wrapt/cache/pnpm-store
t_check "the Go module cache was created" docker exec "$c" test -d /opt/wrapt/cache/go-mod
t_check "the cargo home was created" docker exec "$c" test -d /opt/wrapt/cache/cargo
t_check "the warm-up did not report a failure" bash -c '! grep -q WARNING <<<"$1"' _ "$out"
t_eq "image.json fragment lists the mirror" '["fixture-app"]' "$(docker exec "$c" jq -c .mirrors /etc/wrapt/image.d/80-mirrors.json)"
t_eq "image.json fragment has no warm-up failures" "0" "$(docker exec "$c" jq .cache_warm_failures /etc/wrapt/image.d/80-mirrors.json)"

# no credential anywhere in a mirror
t_eq "remote URL has no user info" "file:///tmp/fixture/fixture-app.git" "$(docker exec "$c" git config --file "$m/config" remote.origin.url)"
t_eq "no extraheader, credential helper or url rewrite in the mirror config" "" "$(docker exec "$c" git config --file "$m/config" --get-regexp '(extraheader|credential|insteadof|^http\.)' 2>&1)"
t_check "the token is not in the mirror" docker exec "$c" sh -c "! grep -rqF '$token' $m"
t_check "the token is not in the cache directories" docker exec "$c" sh -c "! grep -rqF '$token' /opt/wrapt/cache /etc/wrapt"
t_check "no mirror config contains @ or a header" docker exec "$c" sh -c '! grep -rE "@|extraheader|Authorization" /opt/wrapt/mirrors/*/config'

# the use the thread makes of a mirror: a reference clone by the dev user (the fixture, standing in for the
# remote, is dev's: git refuses a local remote owned by another user)
docker exec "$c" chown -R dev /tmp/fixture
t_check "dev can clone with --reference from the root-owned mirror" docker exec -u dev "$c" sh -c \
  'git clone -q --reference /opt/wrapt/mirrors/fixture-app.git --dissociate file:///tmp/fixture/fixture-app.git /tmp/ref-clone && test -f /tmp/ref-clone/web/pnpm-lock.yaml'

t_done
