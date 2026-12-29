# Releasing

Wrapt releases are built by `.github/workflows/release.yml` (OS3a, ADR-0116 section 4). **Publishing is off.** A run builds and checks every archive and keeps them as workflow artifacts for 14 days. It attaches nothing to a GitHub Release and pushes no image until a maintainer turns the switches below on. Coding agents never turn them on, never create tags and never publish a release.

## Making a release: the checklist

One time, before the first release:

1. **Settings of the repository**, Secrets and variables, Actions, Variables: set `RELEASE_PUBLISH_ENABLED` = `true` and `RELEASE_IMAGES_ENABLED` = `true`. Leave `RELEASE_DESKTOP_ENABLED` unset: the desktop apps are not signed.
2. **Settings of the organization**, Packages: allow members to create public packages. Without it step 6 below has no "Public" to choose.

For every release (here `v0.2.0`; try a new pipeline with `v0.2.0-rc.1` first, which is marked as a test version and never becomes "latest"):

1. Choose a commit on `main` whose `licences`, `selfhost-boot` (with its `notices` job) and `revenue-dbt` runs are green. Move "Unreleased" in `CHANGELOG.md` under the version.
2. Tag that commit and push the tag: `git tag -a v0.2.0 -m "Wrapt 0.2.0" <commit> && git push origin v0.2.0`.
3. Wait for the `release` run, up to three hours. If a job fails, run the failed jobs again. The country table and the Debian packages come from other people's servers.
4. Open the **draft** release. It has **67 files**: 28 archives (7 for each of 4 targets), 4 `…-source.tar` files, a `.sha256` for each of these 32, `SHA256SUMS`, `install.sh` and `install.ps1`. There is **nothing named `wrapt-desktop-…` or `toolchain-…` and no `wrapt.rb`**. Count them with `gh release view v0.2.0 --json assets --jq '.assets | length'`. In the run, the jobs `desktop` and `cask` are skipped and every other job is green.
5. Rewrite the generated notes for people who run a server. Name anything they have to do, and a "migration barrier" if there is one.
6. After the first release that pushes images: the packages `wrapt`, `wrapt-web` and `wrapt-dbt` start **private**. Make each of them public (its page on GitHub, Package settings, Change visibility).
7. Check the images without being signed in: `docker logout ghcr.io`, then `docker buildx imagetools inspect ghcr.io/wrapt-sh/wrapt:0.2.0`, and the same for `wrapt-web` and `wrapt-dbt`. Each names `linux/amd64` and `linux/arm64`.
8. Publish: `gh release edit v0.2.0 --draft=false`. From this moment the installers' "latest" address leads to it (not for a test version).
9. On a clean machine, follow "Install and start" of `docs/self-hosting.md` word for word, and upgrade a server of the version before.

**Taking a bad release back.** What people already installed stays, and a database never goes back to an older version, so the usual way is forward: fix it and release the next patch version. Until that is out:

- `gh release edit v0.2.0 --prerelease` takes "latest" back to the release before, so nobody new gets the bad one. If it was the first release, the install command then finds nothing and says "download failed". (`--draft` hides a release completely, also from people who follow a link to it.)
- Say in its notes what is wrong and what somebody who has it should do. The steps back to the version before are those that `wrapt server upgrade` prints, with the dump it made.
- Leave the images on GHCR: a server that runs them needs them for its next restart. Delete a version there only when it must not run at all, for example because it contains a secret.
- Never move the tag to another commit and never fill the same version again. Computers that have an image with that tag keep the old one.

## What a release contains

For each of Linux x86_64 and aarch64 (gnu) and macOS arm64 and x86_64, an archive `<binary>-<version>-<target>.tar.gz` with one top directory of the same name, and a `<archive>.sha256` file (`sha256sum` format). The release adds one `SHA256SUMS` for all of them. They are not signed with a project release key yet.

| Binary | Targets | Extra contents |
|---|---|---|
| `wrapt-server` | all four | `config/`, `dist/` (the web app; `[web] dir = "dist"` is stamped into `config/default.toml`), `compose.selfhost.yaml` (OS3d; `docs/self-hosting.md`) |
| `wrapt-worker` | all four | `config/`, `dist/` |
| `wrapt-collect` | all four | `config/`, `dist/`, `sdks/analytics-web/dist/`, `sdks/flags-web/dist/` |
| `wrapt` | all four | none |
| `wrapt-sandbox`, `wrapt-threadd` | all four | none |
| `wrapt-gateway` | all four (the desktop's local Wrapt runs it beside the managed local runner, LC1) | none |
| `toolchain` | all four, **only with the desktop switch** | no binary of ours: Node, the agent driver and the other tools the local runner starts, in `toolchain/`. It contains Anthropic's Agent SDK, whose terms do not let us pass it on |

Every archive carries `LICENSE`, `NOTICE` and the binary's own `THIRD_PARTY_NOTICES.md`. The version is stamped into `config/default.toml` (`[release] version`), so the running server reports it, and into the `wrapt` program (`WRAPT_RELEASE` when it is built), because `wrapt server up` starts the images of its own version. The `wrapt-egress` archive, a second installer of `wrapt` alone (cargo-dist's `dist-workspace.toml` has no CI wiring and stays as it is) and Windows binaries are not built (see ADR-0116 "OS3a as built").

**Who builds them.** Each target has its own computer at GitHub, except the Mac's two: the Arm Mac builds for Intel as well, because GitHub's Intel Mac takes about three times as long. With the desktop switch on, the Intel Mac builds its own, since npm installs the local runner's tools for the computer it runs on. Count on more than two hours for it then.

**Which Linux they start on.** The archives are built on Ubuntu 24.04 and need its C library (glibc 2.39) or a newer one: Ubuntu 24.04, Debian 13, Fedora 40. Checked with `wrapt`: it does not start on Debian 12 or Ubuntu 22.04, and `install.sh` then installs nothing and says so. The images bring their own system and run wherever Docker does.

**The images.** `images/harness/Dockerfile` and `images/dbt/Dockerfile` build three, and they are pushed only when the image switch is on. Each has the tag `<version>`, without a `v`, for `linux/amd64` and `linux/arm64`. There is no `latest` tag.

| Dockerfile target | Published as | What it is |
|---|---|---|
| `harness` | `ghcr.io/wrapt-sh/wrapt` | The server, with the worker and the collector |
| `harness-web` | `ghcr.io/wrapt-sh/wrapt-web` | The web app, only files |
| `image` (`images/dbt`) | `ghcr.io/wrapt-sh/wrapt-dbt` | Calculates revenue (`wrapt server up --with-analytics`) |

`compose.selfhost.yaml` names the same three. A fork's workflow pushes to its own owner's packages, and `WRAPT_IMAGE`, `WRAPT_WEB_IMAGE` and `WRAPT_DBT_IMAGE` point a server at them.

Image notices: the server image carries `LICENSE`, `NOTICE`, the root and per-binary `THIRD_PARTY_NOTICES`, `image-inventory.tsv` and `SOURCE-NOTICE.txt` in `/usr/share/doc/workplace/`; the web image carries `LICENSE` and `NOTICE` in `/licenses/`, and `wrapt-dbt` has its own in `/usr/share/doc/wrapt/`. With images on, the `sources` job collects the Debian source packages of the exact installed versions of `wrapt` and `wrapt-dbt` for each platform from the pushed digests, uploads `wrapt-server-<version>-<arch>-source.tar` and `wrapt-dbt-<version>-<arch>-source.tar` to the draft release, and only then does `images-manifest` create the version tags. A pinned package that has left the Debian archive fails that job; move the pin.

The server image also fetches the country table of the month from DB-IP (`images/harness/country-table.sh`), or the one of the month before while the new one is not out yet. When neither can be fetched the `images` job fails: run it again. Nothing else renews the table of an installation, so a release each month keeps it fresh.

## The desktop app and the installers (OV3)

**A release has no desktop app yet.** The `desktop` job runs only with the desktop switch (`RELEASE_DESKTOP_ENABLED`, or the input `desktop_apps`). It builds the desktop app (`apps/desktop`) for each platform and names each bundle `wrapt-desktop-<version>-<target>.<ext>` with a `.sha256` file:

| Target | Runner | Bundles |
|---|---|---|
| `aarch64-apple-darwin` | `macos-15` | `.dmg` |
| `x86_64-apple-darwin` | `macos-15-intel` | `.dmg` |
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | `.deb`, AppImage |
| `x86_64-pc-windows-msvc` | `windows-latest` | NSIS installer |

**Every bundle is unsigned.** macOS asks the person to choose "Open Anyway" and Windows SmartScreen warns. Signing, notarization and the updater are not set up yet, and the signing keys come before the first public desktop release. That includes the artifacts of a run: on a public repository everybody who is signed in to GitHub can download them, whether or not the run published anything. So the switch stays off, for all platforms alike, until the bundles are signed. With the switch off the jobs `desktop` and `cask` are skipped, and the jobs behind them run without them.

- **What a bundle carries.** `cargo xtask desktop-resources --target <triple> --archives <dir> --version <v> --out apps/desktop/src-tauri/resources` assembles the macOS and Linux resources from the archives of the same run (`server/`: `wrapt`, `wrapt-server`, `wrapt-sandbox`, `wrapt-threadd`, `wrapt-gateway`, `config/`, `dist/` and the `toolchain`; `runner/`: the Linux `wrapt-sandbox` and the OV4b installer; and every archive's notices), and `cargo xtask desktop-resources --check <dir> --target <triple>` verifies them before bundling. The app bundler copies a symbolic link as a plain file and drops an empty directory, so the assembled resources hold neither:
  - a link to a file in its own directory becomes a copy (the git hooks' links to `dispatch`);
  - any other link becomes a small `sh` script that runs its target (Node's `bin/npm`, `npx` and `corepack`);
  - an empty directory gets a `.keep` file (`skills/claude` while there are no company skills).

  `--check` refuses either one anywhere.

  The Windows bundle carries the shell alone (no local Wrapt).
- **The cask.** `cargo xtask cask --version <v> --sums SHA256SUMS --out dist/wrapt.rb` renders the Homebrew cask from the final `SHA256SUMS`; with the desktop switch, the `cask` job makes it and the release carries it. It declares `postgresql@17`, `git`, `tmux` and `lima`. It is not published to a tap yet.
- **The installers.** `packaging/install/install.sh` (macOS and Linux) and `install.ps1` (Windows) are attached to the release and listed in `SHA256SUMS`. `install.sh --cli` installs the `wrapt` command line only, into `~/.local/bin`; this is what `docs/self-hosting.md` tells people to run. Without the option the scripts are for the desktop app. As long as a release has none, `install.sh` says so and installs the command line, and `install.ps1` says so, installs nothing and names the way through WSL 2. `install.sh` also installs the command line when a release has desktop apps but none for the computer (Linux on Arm). With a desktop app, each downloads its file and `SHA256SUMS` from the release (default `https://github.com/wrapt-sh/wrapt/releases/latest/download`, `WRAPT_INSTALL_BASE_URL` overrides it), checks the checksum (a mismatch installs nothing) and installs. On a Mac with Homebrew it installs the cask (which brings PostgreSQL 17, `git`, `tmux` and `lima`); on Debian and Ubuntu it installs the `.deb` and `postgresql-17`, `git` and `tmux` with apt; on a Mac without Homebrew it copies the app from the `.dmg` and prints what to install; on other Linux it installs the AppImage and prints what to install.
- **`WRAPT_DESKTOP_THREAD_IMAGE`** is a repository variable holding a full `image@sha256:<digest>` reference, stamped into the app at build time for the runner mode. It is empty until the thread image is published (OS1c-4); with no value the runner card says "Not available in this build".
- **Before the desktop switch is turned on for a public release,** the Agent SDK has to leave the `toolchain` archive and the bundles, and be installed on the person's own computer at first use, like the agents' command lines.
- **What waits for signing.** The desktop apps for Mac, Linux and Windows and the cask (`RELEASE_DESKTOP_ENABLED`, then a tap for the cask), and the updater. The variable above waits for the thread image.

## The switches

| Switch | Tag push | Manual dispatch | Effect |
|---|---|---|---|
| Publish | repository variable `RELEASE_PUBLISH_ENABLED` = `true` | input `publish` | Creates the GitHub Release for the tag, **as a draft**, and attaches the archives and checksums |
| Images | repository variable `RELEASE_IMAGES_ENABLED` = `true` | input `images` | Also pushes the images to GHCR; needs publish |
| Desktop apps | repository variable `RELEASE_DESKTOP_ENABLED` = `true` | input `desktop_apps` | Also builds the desktop apps for Mac, Linux and Windows and the cask, publishing or not. Off until they are signed |

All are unset or false by default. Publication needs a tag `v<version>`: the `release-gate` step (`cargo xtask release-gate`) refuses to publish from a branch, refuses a version that differs from the tag, and the release is created with `--verify-tag`, so assets are never attached to another commit. Archives and images are built from the same commit. Versions with build metadata (`+`) are refused, because image tags cannot carry them. A version with a suffix (`0.2.0-rc.1`) is marked as a test version (prerelease).

**Why a draft.** The archives are ready up to two hours before the images, and the first images are private. A release that is public earlier sends people to a `wrapt` whose server cannot start.

**The version in `Cargo.toml`** does not have to match. `wrapt` and the server report the version of the release. Only the check whether a plugin fits this version of Wrapt still reads `Cargo.toml`, so raise it when a plugin has to tell versions apart.

The thread image is not part of a release yet.

## Checking the pipeline without publishing

- `release-dry-run.yml` runs on pull requests that touch the release files. It builds `wrapt` for the runner, runs `cargo xtask dist` and `cargo xtask dist-check`, and lints the workflows. It uploads nothing.
- It also runs the installers' offline tests, renders the cask from fixture checksums and bundles the shell as a `.deb` and an NSIS installer.
- `dev/release-rehearsal.sh` installs and upgrades a server the way a stranger does, on a machine that knows only a local copy of the release (see its header).
- Locally: `cargo xtask dist wrapt --bin-path target/release/wrapt --target <triple> --version 0.0.0-test --out /tmp/release-out`, then `cargo xtask dist-check /tmp/release-out/wrapt-0.0.0-test-<triple>.tar.gz --kind wrapt`.

The `selfhost-boot` workflow (OS3d-2) builds the server image and the web image (targets `harness` and `harness-web`) from the pull request without publishing them and boots `compose.selfhost.yaml` from them; it logs in to ghcr.io with the workflow's `GITHUB_TOKEN` only to read the Docker layer cache (and, on `main`, to write it); it publishes no image and uses no other secret. The third released image, `wrapt-dbt`, is built and tested by `revenue-dbt.yml`.
