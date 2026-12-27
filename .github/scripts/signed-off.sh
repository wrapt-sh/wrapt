#!/usr/bin/env bash
# Every commit of a range has a sign-off line (CONTRIBUTING.md, "Sign off your commits").
# usage: signed-off.sh <base>..<head>
set -euo pipefail

missing="$(git log --no-merges --format='%h %s%x09%(trailers:key=Signed-off-by,valueonly,separator=%x20)' "$1" |
  awk -F'\t' '$NF !~ /<[^<> ]+@[^<> ]+>/ { sub(/\t[^\t]*$/, ""); print }')"
[ -z "$missing" ] && exit 0

echo "::error::These commits have no Signed-off-by line. See CONTRIBUTING.md."
printf '%s\n' "$missing"
echo "To add it to all of them: git rebase --signoff <the branch you started from> && git push --force-with-lease"
exit 1
