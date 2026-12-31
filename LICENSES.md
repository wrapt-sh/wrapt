# Licences

Everything we wrote is under the [Apache License 2.0](LICENSE), copyright The Wrapt Authors. `REUSE.toml` (REUSE 3.x, no per-file headers) has the licence of every path.

These parts were written by others and keep their own licence and notice:

| Part | Licence |
|---|---|
| GrowthBook SDK core, its test vectors and its Go copy (`sdks/flags-core/vendor`, `sdks/conformance/vectors/flags/growthbook`, `sdks/flags-go/internal/growthbook`) | MIT |
| Lobe Icons agent logos (`packages/ui/src/glyphs/agent-logos`) | MIT |
| `uap-core` browser patterns (`crates/apps/collect/data/uap-core`) | Apache-2.0 |
| `isbot` bot patterns (`crates/apps/collect/data/isbot`) | Unlicense |
| The Inter and JetBrains Mono fonts (`third_party/fonts`) | OFL-1.1 |
| Licence texts of the programs in the thread image (`images/thread/third-party`) | Kept as published |

The Web Analytics plugin can use a table that is not in this repository and in no release of Wrapt: IP to Country Lite by [DB-IP](https://db-ip.com), under [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). `crates/modules/analytics/country-table.sh` fetches it.

The full texts are in [`LICENSES/`](LICENSES/), under their SPDX names. The packages that are published on their own (`sdks/*`, `packages/api-client`, `packages/config`, `packages/plugin-panel-sdk`, `packages/ui`) also carry a `LICENSE` and a `NOTICE`.

The licence covers the code, not the name Wrapt or its logo.

`cargo xtask licence-map` (run in CI) checks that every crate, package and Go module declares this licence.
