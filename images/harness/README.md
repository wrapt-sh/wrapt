# harness and harness-web images

Production images built from `images/harness/Dockerfile` (ADR-0093). Two targets from one Dockerfile.

| Target        | Contents                                                                                                                                                   |
| ------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `harness`     | `wrapt-server`, `wrapt-worker`, `wrapt-sandbox` (and their `harness-*` symlinks), the `wrapt` program, `config/*.toml`, `ffmpeg`, `pg_dump`/`pg_restore` |
| `harness-web` | `FROM scratch`: the built SPA (`apps/web/dist-core/`) only                                                                                                 |

Both are Wrapt itself: threads, loops and what they need, without any plugin (ADR-0135). The programs are built with `--no-default-features` and the web app with `pnpm --filter web build:core`. `cargo xtask image-check` lists what an image contains and fails when a part of a plugin is in it; `selfhost-boot.yml` and `release.yml` run it.

## Licences and notices

A release publishes `harness` as `ghcr.io/wrapt-sh/wrapt` and `harness-web` as `ghcr.io/wrapt-sh/wrapt-web` (`docs/releasing.md`). The notice files, the package inventory and the corresponding-source bundle are in place (`docs/releasing.md`).

**Base and distribution.** `harness` runs on `debian:trixie-slim` (Debian 13, pinned by digest). Build stages are `rust:1.99-slim-trixie` and `node:24.22.2-trixie-slim` (Debian); they ship nothing but their output. `harness-web` has no base and no packages.

**GPL and LGPL components actually installed in `harness`.** The Debian base utilities (bash, coreutils, glibc, util-linux and the like) and two packages added by the Dockerfile besides `ca-certificates`: `postgresql-client-17=17.12-0+deb13u1` (PostgreSQL licence; pulls libpq5, postgresql-client-common, readline, netbase and sensible-utils; `pg_dump` and `pg_restore` for the move, ADR-0125 §5) and `ffmpeg=7:7.1.6-0+deb13u1`, built by Debian with libx264, so the binary is GPL-2+ (with LGPL libraries such as libavcodec). It is the unmodified Debian package. The same package and pin are in `images/media`. The `harness` image downloads no Playwright browser.

**Where notices live.**

- Rust binaries: `crates/apps/server/`, `crates/apps/worker/`, `crates/apps/cli/` and `crates/sandbox/sandbox/` each have a `THIRD_PARTY_NOTICES.md`.
- Web app: `apps/web/THIRD_PARTY_NOTICES.md`; the build writes `dist/THIRD_PARTY_NOTICES.txt` into the SPA, so `harness-web` carries it.
- Debian packages: `/usr/share/doc/<package>/copyright` inside the `harness` image.

Inside `harness`, `/usr/share/doc/workplace/` holds `LICENSE`, `NOTICE`, the root `THIRD_PARTY_NOTICES.md`, `notices/<binary>.md` for each binary and the web app, `image-inventory.tsv` (every installed package with its source package, version and licences, written at build time) and `SOURCE-NOTICE.txt`. `harness-web` holds `LICENSE` and `NOTICE` in `/licenses/`. The corresponding source of the Debian packages is the release's `wrapt-server-<version>-<arch>-source.tar`; CI (the `notices` job of `selfhost-boot`) checks the files and the inventory against the reviewed allowlist in `dev/licences/images.json`.
