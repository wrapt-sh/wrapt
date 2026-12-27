# GrowthBook SDK test vectors (vendored)

`cases.json` is GrowthBook's shared SDK test-vector file (`specVersion` 0.9.0), copied byte-identical from the
Go module `github.com/growthbook/growthbook-golang` **v0.6.0** (MIT), downloaded with `go mod download`
(checksum-database verified, module hash `h1:6PWRRr59lBme4gMOHCHoaqWrttb4nf8CiEHEwz2kPow=`). `LICENSE` is
that module's MIT licence. Do not edit either file; re-vendor from a newer release instead.

| File | SHA-256 |
|---|---|
| `cases.json` | `3084c98cd59db754e680e3f604e53f04dc0c4fffebc23212e25a0cd6205eecdb` |
| `LICENSE` | `75626edc709fcea5eeefb277e7507609f62648530c934835c664df1d943e9e24` |

Used by `wrapt-ab-stats` (`tests/assign.rs`), `@wrapt/flags-core` and `flags-go` (D1, D2).

Re-vendor:

```sh
tmp=$(mktemp -d)
GOMODCACHE=$tmp GOFLAGS=-mod=mod go mod download -json github.com/growthbook/growthbook-golang@<version>
cp $tmp/github.com/growthbook/growthbook-golang@<version>/{cases.json,LICENSE} .
chmod 644 cases.json LICENSE
```
