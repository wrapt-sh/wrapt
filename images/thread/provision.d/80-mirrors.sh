#!/usr/bin/env bash
# 80-mirrors: bare git mirrors of the frequently used repositories (/opt/wrapt/mirrors/<name>.git) and
# package caches warmed from their lockfiles (/opt/wrapt/cache/{pnpm-store,go-mod,cargo}); ADR-0051
# "Caches", plan D11.
#
# The step needs a read credential for the (private) repositories: the BuildKit secret `github_token`
# (RUN --mount=type=secret,id=github_token,required=false, mounted at /run/secrets/github_token). The token
# reaches git only through environment-supplied configuration (GIT_CONFIG_COUNT/KEY/VALUE) for the one clone
# command, so it never lands in a repository config, a file or a layer. Without the secret the step records
# the skip in an image.d fragment and does nothing else.
#
# Overrides (the contract test u-50 uses them with a fixture repository and no network):
#   WRAPT_MIRROR_URL_TEMPLATE  clone URL with {repo} (owner/name) and {name}; setting it enables the step
#                                without a token
#   WRAPT_MIRROR_REPOS         space-separated repository list instead of [mirrors] repos (the Docker build
#                                argument of the same name; empty in the repository, so by default the step
#                                records "no repositories configured")
#   WRAPT_MIRROR_TOKEN_FILE    token file (default /run/secrets/github_token)
#   WRAPT_MIRROR_DIR, WRAPT_CACHE_DIR   output directories
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"

mirror_dir="${WRAPT_MIRROR_DIR:-/opt/wrapt/mirrors}"
cache_dir="${WRAPT_CACHE_DIR:-/opt/wrapt/cache}"
token_file="${WRAPT_MIRROR_TOKEN_FILE:-/run/secrets/github_token}"
template="${WRAPT_MIRROR_URL_TEMPLATE:-}"

token=""
if [ -s "$token_file" ]; then token="$(tr -d '[:space:]' <"$token_file")"; fi

if [ -z "$token" ] && [ -z "$template" ]; then
  log "no build credential (BuildKit secret github_token): no mirrors, no warmed caches"
  # shellcheck disable=SC2016  # jq variable, not shell
  image_fragment 80-mirrors '{mirrors: [], mirrors_skipped: $why}' --arg why "no build credential"
  exit 0
fi

[ -n "$template" ] || template="$(version mirrors.url_template)"
if [ -n "${WRAPT_MIRROR_REPOS:-}" ]; then
  read -r -a repos <<<"$WRAPT_MIRROR_REPOS"
else
  mapfile -t repos < <(version mirrors.repos)
fi
if [ "${#repos[@]}" -eq 0 ]; then
  log "no repositories configured (WRAPT_MIRROR_REPOS, [mirrors] repos): no mirrors, no warmed caches"
  # shellcheck disable=SC2016  # jq variable, not shell
  image_fragment 80-mirrors '{mirrors: [], mirrors_skipped: $why}' --arg why "no repositories configured"
  exit 0
fi

# The credential applies to the https origin of the template and nothing else.
git_env=()
if [ -n "$token" ]; then
  case "$template" in
    https://*)
      origin="$(printf '%s' "$template" | sed -E 's#^(https://[^/]+/).*#\1#')"
      header="AUTHORIZATION: basic $(printf 'x-access-token:%s' "$token" | base64 | tr -d '\n')"
      git_env=(GIT_CONFIG_COUNT=1 "GIT_CONFIG_KEY_0=http.${origin}.extraheader" "GIT_CONFIG_VALUE_0=$header" GIT_TERMINAL_PROMPT=0)
      ;;
    *) log "template is not https: the token is not used" ;;
  esac
fi

install -d -m 0755 "$mirror_dir" "$cache_dir"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export HOME="$work/home"
install -d "$HOME"

# Warm one ecosystem from one lockfile directory; a failure is reported and counted, not fatal (a lockfile
# that needs a private registry must not stop the image build).
warm_failures=0
warm() { # <label> <dir> <command...>
  local label="$1" dir="$2"
  shift 2
  log "warm $label in ${dir#"$work"/}"
  if ! (cd "$dir" && "$@") >"$work/warm.log" 2>&1; then
    log "WARNING: warming $label failed in ${dir#"$work"/}:"
    sed 's/^/    /' "$work/warm.log" >&2
    warm_failures=$((warm_failures + 1))
  fi
}

install -d -m 0755 "$cache_dir/pnpm-store" "$cache_dir/go-mod" "$cache_dir/cargo"
done_repos=()
for repo in "${repos[@]}"; do
  name="${repo##*/}"
  url="${template//\{repo\}/$repo}"
  url="${url//\{name\}/$name}"
  dest="$mirror_dir/$name.git"
  rm -rf "$dest"
  log "mirror $repo"
  env ${git_env[@]+"${git_env[@]}"} git clone --quiet --mirror "$url" "$dest"

  # No credential may remain in the mirror: no user info in the URL, no header, no helper.
  if git config --file "$dest/config" --get-regexp '^(remote\..*\.url|http\..*|credential\..*)$' |
    grep -E '@|extraheader|credential\.' >/dev/null; then
    die "credential-like configuration in $dest/config"
  fi
  if [ -n "$token" ] && grep -rqF -- "$token" "$dest"; then die "the token is present in $dest"; fi

  # Lockfiles come from a throwaway checkout of the default branch.
  co="$work/co-$name"
  git clone --quiet --no-hardlinks "$dest" "$co" 2>/dev/null || git clone --quiet "$dest" "$co"
  while IFS= read -r -d '' lock; do
    d="$co/$(dirname "$lock")"
    case "$(basename "$lock")" in
      pnpm-lock.yaml) warm pnpm "$d" pnpm fetch --store-dir "$cache_dir/pnpm-store" ;;
      go.sum | go.mod)
        [ -e "$d/go.mod" ] || continue
        [ "$(basename "$lock")" = go.mod ] && [ -e "$d/go.sum" ] && continue
        warm go "$d" env GOMODCACHE="$cache_dir/go-mod" GOFLAGS=-modcacherw go mod download ;;
      Cargo.lock) warm cargo "$d" env CARGO_HOME="$cache_dir/cargo" cargo fetch --locked ;;
    esac
  done < <(git -C "$co" ls-files -z -- '*pnpm-lock.yaml' '*go.sum' '*go.mod' '*Cargo.lock' | grep -zv 'node_modules/')
  rm -rf "$co"
  done_repos+=("$name")
done

chown -R root:root "$mirror_dir" "$cache_dir"
chmod -R go-w "$mirror_dir" "$cache_dir" 2>/dev/null || true

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 80-mirrors '{mirrors: $m, cache_warm_failures: $f}' \
  --argjson m "$(printf '%s\n' "${done_repos[@]}" | jq -R . | jq -s .)" --argjson f "$warm_failures"
log "mirrored ${done_repos[*]}; $warm_failures cache warm-up failure(s)"
