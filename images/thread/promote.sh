#!/usr/bin/env bash
# promote.sh <version>: add the local `stable` tag to wrapt-thread:<version> (plan section 5.4).
# The thread shows the version; image.json is not rewritten.
set -euo pipefail
version="${1:-}"
if [ -z "$version" ]; then
  echo "usage: promote.sh <version>   (e.g. 2026.10.25 or 2026.10.25.2)" >&2
  exit 2
fi
version="${version#wrapt-}"
docker image inspect "wrapt-thread:$version" >/dev/null 2>&1 || {
  echo "promote.sh: wrapt-thread:$version does not exist" >&2
  exit 1
}
docker tag "wrapt-thread:$version" wrapt-thread:stable
echo "promote.sh: wrapt-thread:stable -> wrapt-thread:$version"
