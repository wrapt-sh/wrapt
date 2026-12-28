# Third-party notices

Each artifact we distribute has its own notices file, generated from its real dependency data by
`node dev/licences/notices.mjs generate`. CI fails when a committed file is stale. This index is generated too.

## Artifacts

| Artifact | Kind | Notices file |
|---|---|---|
| desktop | rust | [apps/desktop/THIRD_PARTY_NOTICES.md](apps/desktop/THIRD_PARTY_NOTICES.md) |
| web | js | [apps/web/THIRD_PARTY_NOTICES.md](apps/web/THIRD_PARTY_NOTICES.md) |
| wrapt | rust | [crates/apps/cli/THIRD_PARTY_NOTICES.md](crates/apps/cli/THIRD_PARTY_NOTICES.md) |
| wrapt-collect | rust | [crates/apps/collect/THIRD_PARTY_NOTICES.md](crates/apps/collect/THIRD_PARTY_NOTICES.md) |
| wrapt-server | rust | [crates/apps/server/THIRD_PARTY_NOTICES.md](crates/apps/server/THIRD_PARTY_NOTICES.md) |
| wrapt-worker | rust | [crates/apps/worker/THIRD_PARTY_NOTICES.md](crates/apps/worker/THIRD_PARTY_NOTICES.md) |
| wrapt-gateway | rust | [crates/sandbox/gateway/THIRD_PARTY_NOTICES.md](crates/sandbox/gateway/THIRD_PARTY_NOTICES.md) |
| wrapt-sandbox | rust | [crates/sandbox/sandbox/THIRD_PARTY_NOTICES.md](crates/sandbox/sandbox/THIRD_PARTY_NOTICES.md) |
| wrapt-threadd | rust | [crates/sandbox/threadd/THIRD_PARTY_NOTICES.md](crates/sandbox/threadd/THIRD_PARTY_NOTICES.md) |
| toolchain | npm | [packaging/toolchain/THIRD_PARTY_NOTICES.md](packaging/toolchain/THIRD_PARTY_NOTICES.md) |
| analytics-go | go | [sdks/analytics-go/THIRD_PARTY_NOTICES.md](sdks/analytics-go/THIRD_PARTY_NOTICES.md) |
| analytics-node | js | [sdks/analytics-node/THIRD_PARTY_NOTICES.md](sdks/analytics-node/THIRD_PARTY_NOTICES.md) |
| analytics-web | js | [sdks/analytics-web/THIRD_PARTY_NOTICES.md](sdks/analytics-web/THIRD_PARTY_NOTICES.md) |
| flags-go | go | [sdks/flags-go/THIRD_PARTY_NOTICES.md](sdks/flags-go/THIRD_PARTY_NOTICES.md) |
| flags-node | js | [sdks/flags-node/THIRD_PARTY_NOTICES.md](sdks/flags-node/THIRD_PARTY_NOTICES.md) |
| flags-web | js | [sdks/flags-web/THIRD_PARTY_NOTICES.md](sdks/flags-web/THIRD_PARTY_NOTICES.md) |

## Vendored material

| Item | Version | Licence | Holder | Source | Path |
|---|---|---|---|---|---|
| GrowthBook Go SDK (growthbook-golang) | v0.6.0 | MIT | Copyright (c) 2022 GrowthBook | https://github.com/growthbook/growthbook-golang | `sdks/flags-go/internal/growthbook` |
| GrowthBook JS core (@growthbook/growthbook) | 1.8.0 | MIT | Copyright (c) 2025 GrowthBook, Inc. | https://github.com/growthbook/growthbook | `sdks/flags-core/vendor/growthbook` |
| GrowthBook SDK conformance vectors | specVersion 0.9.0 (growthbook-golang v0.6.0) | MIT | Copyright (c) 2022 GrowthBook | https://github.com/growthbook/growthbook-golang | `sdks/conformance/vectors/flags/growthbook` |
| Lobe Icons: the Claude and Codex logos (path data) | @lobehub/icons-static-svg 1.107.0 (commit 5034719d101444e1e5931831bdc1a858c9111f8a) | MIT | Copyright (c) 2023 LobeHub | https://github.com/lobehub/lobe-icons | `packages/ui/src/glyphs/agent-logos` |
| isbot patterns.json | 5.2.2 (commit 3f9c982acd95b1be033fa3c14b2a7ece565ba10a) | Unlicense | Public domain dedication by the isbot authors | https://github.com/omrilotan/isbot | `crates/apps/collect/data/isbot/patterns.json` |
| uap-core regexes.yaml | 0.18.0 (via ua-parser 0.2.2) | Apache-2.0 | Copyright 2009 Google Inc. and the uap-core contributors | https://github.com/ua-parser/uap-core | `crates/apps/collect/data/uap-core/regexes.yaml` |

## Fonts

| Font | Package | Licence | Source | Licence text |
|---|---|---|---|---|
| Inter | @fontsource-variable/inter 5.3.0 | OFL-1.1 | https://github.com/rsms/inter | [third_party/fonts/inter/OFL.txt](third_party/fonts/inter/OFL.txt) |
| JetBrains Mono | @fontsource-variable/jetbrains-mono 5.3.0 | OFL-1.1 | https://github.com/JetBrains/JetBrainsMono | [third_party/fonts/jetbrains-mono/OFL.txt](third_party/fonts/jetbrains-mono/OFL.txt) |

## Data in our images

| Data | Licence | Source | Attribution | Image | Path |
|---|---|---|---|---|---|
| IP to Country Lite by DB-IP (the month of the build) | [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/) | https://db-ip.com/db/download/ip-to-country-lite | IP Geolocation by DB-IP (https://db-ip.com) | harness | `/app/geo/country.mmdb` |
