# Releasing

Wrapt releases are built by `.github/workflows/release.yml` (OS3a, ADR-0116 section 4). **Publishing is off.** A run builds and checks every archive and keeps them as workflow artifacts for 14 days. It attaches nothing to a GitHub Release and pushes no image until a maintainer turns the switches below on. Coding agents never turn them on.

## What a release contains

For each of Linux x86_64 and aarch64 (gnu) and macOS arm64 and x86_64, an archive `<binary>-<version>-<target>.tar.gz` with one top directory of the same name, and a `<archive>.sha256` file (`sha256sum` format). The release adds one `SHA256SUMS` for all of them. They are not signed with a project release key yet.

| Binary | Targets | Extra contents |
|---|---|---|
| `wrapt-server` | all four | `config/`, `dist/` (the web app; `[web] dir = "dist"` is stamped into `config/default.toml`), `compose.selfhost.yaml` (OS3d; `docs/self-hosting.md`) |
| `wrapt-worker` | all four | `config/`, `dist/` |
| `wrapt-collect` | all four | `config/`, `dist/`, `sdks/analytics-web/dist/`, `sdks/flags-web/dist/` |
| `wrapt` | all four | none |
| `wrapt-sandbox`, `wrapt-threadd` | Linux only | none |
| `wrapt-gateway` | all four (the desktop's local Wrapt runs it beside the managed local runner, LC1) | none |

Every archive carries `LICENSE`, `NOTICE` and the binary's own `THIRD_PARTY_NOTICES.md`. The version is stamped into `config/default.toml` (`[release] version`), so the running server reports it. The `wrapt-egress` archive, the `wrapt` shell installer (cargo-dist's `dist-workspace.toml` has no CI wiring and stays as it is) and Windows binaries are not built (see ADR-0116 "OS3a as built").

Image notices: `harness` carries `LICENSE`, `NOTICE`, the root and per-binary `THIRD_PARTY_NOTICES`, `image-inventory.tsv` and `SOURCE-NOTICE.txt` in `/usr/share/doc/workplace/`; `harness-web` carries `LICENSE` and `NOTICE` in `/licenses/`. With images on, the `sources` job collects the Debian source packages of the exact installed versions for each platform from the pushed digest, uploads `wrapt-server-<version>-<arch>-source.tar` to the release, and only then does `images-manifest` create the version tag. A pinned package that has left the Debian archive fails that job; move the pin.

The server image also fetches the country table of the month from DB-IP (`images/harness/country-table.sh`), or the one of the month before while the new one is not out yet. When neither can be fetched the `images` job fails: run it again. Nothing else renews the table of an installation, so a release each month keeps it fresh.

The container images `harness` and `harness-web` (`images/harness/Dockerfile`) are pushed to `ghcr.io/<owner>/wrapt` and `ghcr.io/<owner>/wrapt-web` only when the image switch is on.

## The desktop app and the installers (OV3)

The `desktop` job builds the desktop app (`apps/desktop`) for each platform and names each bundle `wrapt-desktop-<version>-<target>.<ext>` with a `.sha256` file:

| Target | Runner | Bundles |
|---|---|---|
| `aarch64-apple-darwin` | `macos-15` | `.dmg` |
| `x86_64-apple-darwin` | `macos-15-intel` | `.dmg` |
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | `.deb`, AppImage |
| `x86_64-pc-windows-msvc` | `windows-latest` | NSIS installer |

**Every bundle is unsigned.** macOS asks the person to choose "Open Anyway" and Windows SmartScreen warns. Signing, notarization and the updater are not set up yet; until then there is no public Mac app.

- **What a bundle carries.** `cargo xtask desktop-resources --target <triple> --archives <dir> --version <v> --out apps/desktop/src-tauri/resources` assembles the macOS and Linux resources from the archives of the same run (`server/`: `wrapt`, `wrapt-server`, `wrapt-sandbox`, `wrapt-threadd`, `wrapt-gateway`, `config/`, `dist/` and the `toolchain`; `runner/`: the Linux `wrapt-sandbox` and the OV4b installer; and every archive's notices), and `cargo xtask desktop-resources --check <dir> --target <triple>` verifies them before bundling. The app bundler copies a symbolic link as a plain file and drops an empty directory, so the assembled resources hold neither:
  - a link to a file in its own directory becomes a copy (the git hooks' links to `dispatch`);
  - any other link becomes a small `sh` script that runs its target (Node's `bin/npm`, `npx` and `corepack`);
  - an empty directory gets a `.keep` file (`skills/claude` while there are no company skills).

  `--check` refuses either one anywhere.

  The Windows bundle carries the shell alone (no local Wrapt).
- **The cask.** `cargo xtask cask --version <v> --sums SHA256SUMS --out dist/wrapt.rb` renders the Homebrew cask from the final `SHA256SUMS`; the `cask` job attaches it to the release. It declares `postgresql@17`, `git`, `tmux` and `lima`. It is not published to a tap yet.
- **The installers.** `packaging/install/install.sh` (macOS and Linux) and `install.ps1` (Windows) are attached to the release and listed in `SHA256SUMS`. Each downloads the bundle for the computer and `SHA256SUMS` from the release (default `https://github.com/wrapt-sh/wrapt/releases/latest/download`, `WRAPT_INSTALL_BASE_URL` overrides it), checks the checksum (a mismatch installs nothing) and installs. On a Mac with Homebrew it installs the cask (which brings PostgreSQL 17, `git`, `tmux` and `lima`); on Debian and Ubuntu it installs the `.deb` and `postgresql-17`, `git` and `tmux` with apt; on a Mac without Homebrew it copies the app from the `.dmg` and prints what to install; on other Linux it installs the AppImage and prints what to install.
- **`WRAPT_DESKTOP_THREAD_IMAGE`** is a repository variable holding a full `image@sha256:<digest>` reference, stamped into the app at build time for the runner mode. It is empty until the thread image is published (OS1c-4); with no value the runner card says "Not available in this build".
- **What a maintainer turns on.** The same switch as below (`RELEASE_PUBLISH_ENABLED`), the tap, and the variable above once the thread image exists.
- **What waits for signing.** Notarized macOS bundles, a signed Windows installer, the updater, and any public announcement of the Mac app.

## The switches

| Switch | Tag push | Manual dispatch | Effect |
|---|---|---|---|
| Publish | repository variable `RELEASE_PUBLISH_ENABLED` = `true` | input `publish` | Creates the GitHub Release for the tag and attaches the archives and checksums |
| Images | repository variable `RELEASE_IMAGES_ENABLED` = `true` | input `images` | Also pushes the images to GHCR; needs publish |

Both are unset or false by default. Publication needs a tag `v<version>`: the `release-gate` step (`cargo xtask release-gate`) refuses to publish from a branch, refuses a version that differs from the tag, and the release is created with `--verify-tag`, so assets are never attached to another commit. Archives and images are built from the same commit. Versions with build metadata (`+`) are refused, because image tags cannot carry them.

## Before anyone turns a switch on

1. The licence checks are green on the release commit (`licences.yml`: Rust, npm, Go and Python packages, REUSE, notices).
2. For images: the `selfhost-boot` run of the release commit is green, including its `notices` job. The thread image is not part of a release yet.
3. The versions in `Cargo.toml` match the release: the archive and the image stamp cover the config, not the binary's own `--version`.
4. After the first image push, the packages on GHCR start private. A maintainer makes `wrapt`, `wrapt-web` and `wrapt-dbt` public in the package settings and confirms an anonymous `docker pull`.

Then a maintainer sets the variable (or runs the workflow by hand from the tag with the input) and pushes the tag. Coding agents never create tags.

## Checking the pipeline without publishing

- `release-dry-run.yml` runs on pull requests that touch the release files. It builds `wrapt` for the runner, runs `cargo xtask dist` and `cargo xtask dist-check`, and lints the workflows. It uploads nothing.
- It also runs the installers' offline tests, renders the cask from fixture checksums and bundles the shell as a `.deb` and an NSIS installer.
- Locally: `cargo xtask dist wrapt --bin-path target/release/wrapt --target <triple> --version 0.0.0-test --out /tmp/release-out`, then `cargo xtask dist-check /tmp/release-out/wrapt-0.0.0-test-<triple>.tar.gz --kind wrapt`.

The `selfhost-boot` workflow (OS3d-2) builds the `harness` and `harness-web` images from the pull request without publishing them and boots `compose.selfhost.yaml` from them; it logs in to ghcr.io with the workflow's `GITHUB_TOKEN` only to read the Docker layer cache (and, on `main`, to write it); it publishes no image and uses no other secret. The third released image, `wrapt-dbt`, is built and tested by `revenue-dbt.yml`.
