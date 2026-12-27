#!/usr/bin/env bash
# Regenerate the golden vectors of wrapt-ab-stats (DT8, plan D5, ADR-0072).
#
# What it does: builds a throwaway virtualenv under <repo>/target/ab-stats-golden
# (git-ignored), installs the pinned oracles into it, runs generate.py to write
# compare/sequential/srm/power/multiple .json, then deletes the environment.
# Nothing is installed globally or with --user.
#
# Prerequisites: python3 >= 3.9 with the venv module, git, and network access to
# PyPI and GitHub. This is NOT run in per-PR CI: the committed vectors are used
# there. The nightly workflow (ab-stats-nightly.yml) runs it into a temporary
# directory and checks the Rust tests against the result.
#
# Pins (plan D5):
#   gbstats   growthbook/growthbook@bddb270089b9a6238a1259e859d164827487db53,
#             directory packages/stats, with GrowthBook's own hashed
#             packages/stats/requirements.txt (numpy 1.26.4, scipy 1.13.1,
#             pandas 2.3.1, pydantic 2.11.7). PyPI's gbstats 0.8.0 is older code
#             and is not used.
#   ssrm-test 0.1.5 and toolz 0.10.0 from requirements-extra.txt (hashed,
#             installed with --no-deps).
#
# Usage: regenerate.sh [--out DIR] [--keep-venv]
#   --out DIR     where to write the JSON (default: ../tests/golden)
#   --keep-venv   keep target/ab-stats-golden afterwards (default: delete it)
set -euo pipefail

GROWTHBOOK_URL="https://github.com/growthbook/growthbook.git"
GROWTHBOOK_COMMIT="bddb270089b9a6238a1259e859d164827487db53"

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../../../../.." && pwd)"
WORK="$ROOT/target/ab-stats-golden"
OUT="$HERE/../tests/golden"
KEEP=0

while [ $# -gt 0 ]; do
  case "$1" in
    --out)
      [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 2; }
      OUT="$2"
      shift 2
      ;;
    --keep-venv)
      KEEP=1
      shift
      ;;
    -h | --help)
      sed -n '2,/^set -euo/p' "$0" | sed '$d'
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

cleanup() {
  if [ "$KEEP" -eq 0 ]; then
    rm -rf "$WORK"
  fi
}
trap cleanup EXIT

rm -rf "$WORK"
mkdir -p "$WORK/growthbook" "$OUT"
OUT="$(cd "$OUT" && pwd)"

echo ">> fetching growthbook packages/stats at $GROWTHBOOK_COMMIT"
(
  cd "$WORK/growthbook"
  git init -q
  git remote add origin "$GROWTHBOOK_URL"
  git sparse-checkout set packages/stats
  git fetch -q --depth 1 --filter=blob:none origin "$GROWTHBOOK_COMMIT"
  git checkout -q FETCH_HEAD
  test "$(git rev-parse HEAD)" = "$GROWTHBOOK_COMMIT"
)

echo ">> creating the virtualenv"
python3 -m venv "$WORK/venv"
PIP="$WORK/venv/bin/pip"
PY="$WORK/venv/bin/python"
"$PIP" install -q --disable-pip-version-check --require-hashes \
  -r "$WORK/growthbook/packages/stats/requirements.txt"
"$PIP" install -q --disable-pip-version-check --no-deps "$WORK/growthbook/packages/stats"
"$PIP" install -q --disable-pip-version-check --require-hashes --no-deps \
  -r "$HERE/requirements-extra.txt"

echo ">> generating into $OUT"
"$PY" -I "$HERE/generate.py" --out "$OUT"
echo ">> done"
