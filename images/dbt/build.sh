#!/usr/bin/env bash
# Build the wrapt-dbt image from the repository root context and print its tag
# (plan DT7b D6). Works from any directory. Tag: wrapt-dbt:<12-char git sha>, or
# WRAPT_DBT_IMAGE when set.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SHA="$(git -C "$ROOT" rev-parse --short=12 HEAD)"
TAG="${WRAPT_DBT_IMAGE:-wrapt-dbt:$SHA}"
docker build -f "$ROOT/images/dbt/Dockerfile" --build-arg "GIT_SHA=$SHA" -t "$TAG" "$ROOT" >&2
echo "$TAG"
