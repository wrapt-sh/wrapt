# harness and harness-web images

Production images built from `images/harness/Dockerfile` (ADR-0093). Two targets from one Dockerfile.

| Target        | Contents                                                                                                                                                                               |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `harness`     | `wrapt-server`, `wrapt-worker`, `wrapt-collect`, `wrapt-sandbox` (and the `harness-*` symlinks), `config/`, `ffmpeg`, `pg_dump`/`pg_restore`, and the SDK `dist/` folders the collector serves |
| `harness-web` | `FROM scratch`: the built SPA (`apps/web/dist/`) only                                                                                                                                  |

## Licences and notices

These images are **not published yet**. The notice files, the package inventory and the corresponding-source bundle are in place (`docs/releasing.md`).

**Base and distribution.** `harness` runs on `debian:trixie-slim` (Debian 13, pinned by digest). Build stages are `rust:1.99-slim-trixie` and `node:24.22.2-trixie-slim` (Debian); they ship nothing but their output. `harness-web` has no base and no packages.

**GPL and LGPL components actually installed in `harness`.** The Debian base utilities (bash, coreutils, glibc, util-linux and the like) and two packages added by the Dockerfile besides `ca-certificates`: `postgresql-client-17=17.12-0+deb13u1` (PostgreSQL licence; pulls libpq5, postgresql-client-common, readline, netbase and sensible-utils; `pg_dump` and `pg_restore` for the move, ADR-0125 §5) and `ffmpeg=7:7.1.6-0+deb13u1`, built by Debian with libx264, so the binary is GPL-2+ (with LGPL libraries such as libavcodec). It is the unmodified Debian package. The same package and pin are in `images/media`. The `harness` image downloads no Playwright browser.

**Where notices live.**

- Rust binaries: `crates/apps/server/`, `crates/apps/worker/`, `crates/apps/collect/` and `crates/sandbox/sandbox/` each have a `THIRD_PARTY_NOTICES.md`. `wrapt-collect licenses` prints the collector's (including uap-core and isbot).
- Web app: `apps/web/THIRD_PARTY_NOTICES.md`; the build writes `dist/THIRD_PARTY_NOTICES.txt` into the SPA, so `harness-web` carries it.
- Browser SDK bundles under `/app/sdks/*/dist/`: a notice banner in every file (and the repository files `sdks/*/THIRD_PARTY_NOTICES.md`).
- Debian packages: `/usr/share/doc/<package>/copyright` inside the `harness` image.

Inside `harness`, `/usr/share/doc/workplace/` holds `LICENSE`, `NOTICE`, the root `THIRD_PARTY_NOTICES.md`, `notices/<binary>.md` for each binary, the web app and the SDKs, `image-inventory.tsv` (every installed package with its source package, version and licences, written at build time) and `SOURCE-NOTICE.txt`. `harness-web` holds `LICENSE` and `NOTICE` in `/licenses/`. The corresponding source of the Debian packages is the release's `wrapt-server-<version>-<arch>-source.tar`; CI (the `notices` job of `selfhost-boot`) checks the files and the inventory against the reviewed allowlist in `dev/licences/images.json`.
