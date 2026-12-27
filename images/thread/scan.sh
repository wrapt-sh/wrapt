#!/usr/bin/env bash
# Filesystem secret scan of the image (plan D17), run by the Dockerfile's `scan` stage.
# Downloads the pinned gitleaks (versions.toml [tools.gitleaks]) into /opt/scan, scans / with
# images/thread/gitleaks.toml (which excludes /proc, /sys, /dev and /opt/scan, the scanner itself) and
# fails on any finding. Findings are printed redacted.
set -euo pipefail
export WRAPT_LIB_DIR="${WRAPT_LIB_DIR:-/opt/scan}"
export VERSIONS_TOML="${VERSIONS_TOML:-$WRAPT_LIB_DIR/versions.toml}"
# shellcheck source=lib/common.sh
source "$WRAPT_LIB_DIR/lib/common.sh"

scan_dir="${SCAN_DIR:-/opt/scan}"
gv="$(version tools.gitleaks.version)"
case "$(arch)" in arm64) asset_arch=arm64 ;; amd64) asset_arch=x64 ;; esac
asset="gitleaks_${gv}_linux_${asset_arch}.tar.gz"
fetch "https://github.com/gitleaks/gitleaks/releases/download/v${gv}/${asset}" "$(tool_sha256 gitleaks)" "$scan_dir/$asset"
tar -xzf "$scan_dir/$asset" -C "$scan_dir" gitleaks
rm -f "$scan_dir/$asset"
"$scan_dir/gitleaks" version

# SCAN_ROOTS (default "/"): space-separated directories; u-51's negative control narrows it to the paths
# where it plants tokens. The allow-list matches absolute paths, so the result for those paths is the same.
start=$SECONDS
failed=0
n=0
for root in ${SCAN_ROOTS:-/}; do
  n=$((n + 1))
  report="$scan_dir/report-$n.json"
  # Files over 25 MB are toolchain binaries and archives, not places a credential is written.
  if ! "$scan_dir/gitleaks" dir "$root" --config "$scan_dir/gitleaks.toml" --no-banner --redact --verbose \
    --max-target-megabytes 25 --exit-code 1 --report-format json --report-path "$report"; then
    failed=1
    jq -r '[.[] | "FINDING \(.RuleID) \(.File)"] | unique | .[]' "$report" 2>/dev/null || true
  fi
done
echo "scan.sh: scanned ${SCAN_ROOTS:-/} in $((SECONDS - start)) s, failed=$failed"
exit "$failed"
