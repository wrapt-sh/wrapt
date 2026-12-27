#!/bin/sh
# Re-vendors GrowthBook's Go SDK core into internal/growthbook (plan D1).
#
#   scripts/vendor-growthbook.sh [version]      default: v0.6.0
#
# Downloads the module with the Go tool (checksum-database verified into a
# scratch module cache), copies the non-test .go files of the root package and
# of internal/condition and internal/value, omits datasource_sse.go, rewrites
# the internal import paths, and rewrites VENDOR.md with the manifest. Needs
# only Go, sed and shasum/sha256sum. Test files that this repository adds
# (internal/growthbook/*_test.go) are left alone.
set -eu

VERSION="${1:-v0.6.0}"
EXPECTED_SUM="h1:6PWRRr59lBme4gMOHCHoaqWrttb4nf8CiEHEwz2kPow="   # for v0.6.0
UPSTREAM=github.com/growthbook/growthbook-golang
NEW=github.com/wrapt-sh/flags-go/internal/growthbook/internal

here=$(cd "$(dirname "$0")/.." && pwd)
dest="$here/internal/growthbook"
scratch=$(mktemp -d)
trap 'chmod -R u+w "$scratch" 2>/dev/null; rm -rf "$scratch"' EXIT

sha() { if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi; }

info=$(cd "$scratch" && GOMODCACHE="$scratch/mc" GOFLAGS=-mod=mod GOTOOLCHAIN=local go mod download -json "$UPSTREAM@$VERSION")
src=$(printf '%s' "$info" | sed -n 's/.*"Dir": "\(.*\)",/\1/p')
sum=$(printf '%s' "$info" | sed -n 's/.*"Sum": "\(.*\)",/\1/p')
if [ "$VERSION" = v0.6.0 ] && [ "$sum" != "$EXPECTED_SUM" ]; then
  echo "unexpected module hash $sum" >&2; exit 1
fi

# Remove earlier vendored files (not this repository's own tests).
find "$dest" -name '*.go' ! -name '*_test.go' -delete
rm -f "$dest/LICENSE"

cp "$src/LICENSE" "$dest/LICENSE"
chmod u+w "$dest/LICENSE"
manifest="$scratch/manifest"
: > "$manifest"
for rel in $(cd "$src" && ls *.go internal/condition/*.go internal/value/*.go | grep -v '_test\.go$' | grep -v '^datasource_sse\.go$' | grep -v '^test_utils\.go$'); do
  mkdir -p "$dest/$(dirname "$rel")"
  up=$(sha "$src/$rel")
  sed "s#$UPSTREAM/internal/#$NEW/#g" "$src/$rel" > "$dest/$rel"
  chmod 644 "$dest/$rel"
  mine=$(sha "$dest/$rel")
  if [ "$mine" = "$up" ]; then up="="; fi
  printf '| `%s` | %s | %s |\n' "$rel" "$mine" "$up" >> "$manifest"
done

{
cat <<HDR
# Vendored: GrowthBook Go SDK

- Module: \`$UPSTREAM\` (MIT, see \`LICENSE\`)
- Version: \`$VERSION\`
- Module hash (\`go.sum\`): \`$sum\`
- Used for: the evaluation core of \`flags-go\` (ADR-0070, ADR-0071; plan D1).

## Changes against upstream (exactly two)

1. Internal import paths \`$UPSTREAM/internal/...\` are rewritten to \`$NEW/...\`.
2. \`datasource_sse.go\` is omitted (SSE streaming is "later" in ADR-0071 section 5), which drops the \`go-sse\` dependency.

Also not copied: all \`*_test.go\` files, \`test_utils.go\` (a test-only helper that imports \`testing\`), the module files, docs and \`cases.json\` (it lives in \`sdks/conformance/vectors/flags/growthbook/\`). \`*_test.go\` files in this directory are this repository's own.

## Manifest

SHA-256 of every vendored file as it is in this repository. The third column is the upstream hash for files the rewrite changed, \`=\` for byte-identical ones. \`vendor_manifest_test.go\` recomputes the first hash of every row.

| File | SHA-256 | Upstream SHA-256 |
|---|---|---|
HDR
cat "$manifest"
cat <<'FTR'

## Re-vendor

```sh
sdks/flags-go/scripts/vendor-growthbook.sh v0.6.0
cd sdks/flags-go && gofmt -l . && go vet ./... && go test -race -count=1 ./...
```

The script downloads the module into a scratch module cache, copies and rewrites the files, and rewrites this file. A new version needs its `h1:` hash checked (the script pins the hash of v0.6.0 only) and the conformance cases re-run.
FTR
} > "$dest/VENDOR.md"
echo "vendored $(wc -l < "$manifest" | tr -d ' ') files"
