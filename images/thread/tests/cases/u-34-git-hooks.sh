#!/usr/bin/env bash
# u-34-git-hooks: the system hooks directory stamps `Wrapt-Thread: <key>` on every commit and still
# runs a repository's own hooks (SV3 D22, ADR-0051). wrapt-threadd writes `harness.thread` into the
# dev user's git config at binding; this case writes a fictional key the same way.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016,SC2317,SC2329  # single-quoted scripts run inside the container; commit() runs via t_check
source "$(dirname "$0")/../lib.sh"

c="$(u_start git-hooks --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"
as_dev() { docker exec -u dev -w /data/workspace "$c" "$@"; }
hooks=/usr/local/lib/wrapt/git-hooks

t_eq "git's system hooks path is the dispatcher directory" "$hooks" "$(as_dev git config --system --get core.hooksPath)"
t_check "the dispatcher is executable" docker exec "$c" test -x "$hooks/dispatch"
t_eq "commit-msg is a link to the dispatcher" "dispatch" "$(docker exec "$c" readlink "$hooks/commit-msg")"
t_eq "every hook name in the directory resolves to the dispatcher" "0" "$(docker exec "$c" sh -c "for f in $hooks/*; do [ \"\$(readlink -f \"\$f\")\" = $hooks/dispatch ] || echo \"\$f\"; done | wc -l" | tr -d ' ')"

as_dev git init -q -b main hooks-demo
commit() { as_dev git -C hooks-demo -c user.name="Example Builder" -c user.email=builder@wrapt.example commit -q --allow-empty "$@"; }
trailer() { as_dev git -C hooks-demo log -1 --format='%(trailers:key=Wrapt-Thread,valueonly)' | tr -d '\n'; }

# --- a commit made with -m carries the trailer -------------------------------------------------------
t_check "no key, no trailer: the commit works" commit -m "First change"
t_eq "without harness.thread there is no trailer" "" "$(trailer)"
as_dev git config --global harness.thread TH-7
t_check "a commit with -m succeeds" commit -m "Second change"
t_eq "the commit has the Wrapt-Thread trailer" "TH-7" "$(trailer)"
t_eq "the message body is kept" "Second change" "$(as_dev git -C hooks-demo log -1 --format=%s)"
as_dev git config --global harness.thread TH-8
t_check "an amend replaces the trailer instead of adding a second" commit --amend -m "Second change"
t_eq "one trailer, the new key" "TH-8" "$(trailer)"

# --- the repository's own hooks still run --------------------------------------------------------------
as_dev git config --global harness.thread TH-7
docker exec -i -u dev -w /data/workspace "$c" sh -c 'cat > hooks-demo/.git/hooks/commit-msg' <<'HOOK'
#!/bin/sh
# Records that it ran and what the message looked like when it did (after the dispatcher's stamp).
{ echo "ran"; grep -c '^Wrapt-Thread: ' "$1" || true; } > "$(git rev-parse --git-dir)/hook-ran"
HOOK
as_dev chmod 0755 hooks-demo/.git/hooks/commit-msg
t_check "a commit with a repository commit-msg hook succeeds" commit -m "Third change"
t_eq "the repository hook ran, after the stamp" "ran 1" "$(as_dev cat hooks-demo/.git/hook-ran | tr '\n' ' ' | sed 's/ $//')"
t_eq "the trailer is on the commit" "TH-7" "$(trailer)"
as_dev sh -c 'printf "#!/bin/sh\nexit 1\n" > hooks-demo/.git/hooks/pre-commit; chmod 0755 hooks-demo/.git/hooks/pre-commit'
t_fails "a failing repository pre-commit hook still blocks the commit" commit -m "Blocked change"
as_dev rm hooks-demo/.git/hooks/pre-commit
as_dev sh -c 'printf "#!/bin/sh\nexit 0\n" > hooks-demo/.git/hooks/post-commit; chmod 0644 hooks-demo/.git/hooks/post-commit'
t_check "a hook that is not executable is ignored, as git does" commit -m "Fourth change"

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
