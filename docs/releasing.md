# Releasing

Wrapt releases are built by `.github/workflows/release.yml` (OS3a, ADR-0116 section 4). **Publishing is off.** A run builds and checks every archive and keeps them as workflow artifacts for 14 days. It attaches nothing to a GitHub Release and pushes no image until a maintainer turns the switches below on. Coding agents never turn them on, never create tags and never publish a release.

## When there is a release

- **Versions** follow [semver](https://semver.org). As long as they start with `0.`, a new minor version (`0.2` to `0.3`) may change something in a way that breaks what people have. Its notes then say what, and what to do. A patch version (`0.2.1`) never does.
- **`main` is always releasable.** What is not finished stays on its branch or behind a setting.
- **A release is made when something useful has been merged**, when the maintainers say so. There is no fixed date.
- **A security fix is released alone**, as a patch of the newest version, and at once.
- **Wrapt only.** A release contains no plugin (ADR-0135). Each plugin has its own releases and versions, and names the versions of Wrapt it works with (`compat.wrapt` in its manifest). The server compares that with the version of its release; a test version such as `0.2.0-rc.1` counts as `0.2.0`, unless the range names a test version of `0.2.0` itself (`>=0.2.0-rc.2`).

## Making a release: the checklist

One time, before the first release:

1. **Settings of the organization**, Packages: allow members to create public packages. Without it neither the thread image nor step 6 below has "Public" to choose.
2. **The thread image comes first.** Do steps 2 to 4 of "The thread image" below: publish it, make its package public, and merge its line in `config/default.toml`. A release without that line starts, but nobody can set up a machine for the agents with it, so nothing is tagged before.
3. **Settings of the repository**, Secrets and variables, Actions, Variables: set `RELEASE_PUBLISH_ENABLED` = `true` and `RELEASE_IMAGES_ENABLED` = `true`. Leave `RELEASE_DESKTOP_ENABLED` unset: the desktop apps are not signed.

For every release (here `v0.2.0`; try a new pipeline with `v0.2.0-rc.1` first, which is marked as a test version and never becomes "latest"):

1. Choose a commit on `main` whose `CI` and `licences` runs are green, and `selfhost-boot` with its jobs `notices` and `upgrade`. (`upgrade` takes a server of the newest release to this commit. Until the first release it passes and says that there is nothing to upgrade from.) Move "Unreleased" in `CHANGELOG.md` under the version.
   From `v0.2.0` on, the file `crates/services/plugins/impl/official-marketplace.json` has the two public keys of our marketplace (`ssh-ed25519`), the one that signs and the spare. They become a part of this version, and nobody can add them to it later: without them it could never install a plugin from us. The run refuses such a release. For `v0.1.x`, which installs no plugins from our marketplace yet, and for every test version it only warns.
   A release that takes a key away, because it was lost or stolen, also names the last good index of the marketplace: `"checkpoint": {"serial": …, "sha256": "…"}`, the number in `wrapt-marketplace.json` and the SHA-256 of that file. Then no older index, and nothing that was signed with the stolen key, counts any more.
2. Tag that commit and push the tag: `git tag -a v0.2.0 -m "Wrapt 0.2.0" <commit> && git push origin v0.2.0`.
3. Wait for the `release` run, up to three hours. If a job fails, run the failed jobs again: the Debian packages come from other people's servers. When `images-check` or "Check the archives" fails with "parts that are not Wrapt itself", do not run it again. Something of a plugin got into the build, and the message names it.
4. Open the **draft** release. It has **55 files**: 24 archives (6 for each of 4 targets), 2 `…-source.tar` files, a `.sha256` for each of these 26, `SHA256SUMS`, `install.sh` and `install.ps1`. There is **nothing named `wrapt-collect-…`, `wrapt-dbt-…`, `wrapt-desktop-…` or `toolchain-…` and no `wrapt.rb`**. Count them with `gh release view v0.2.0 --json assets --jq '.assets | length'`. In the run, the jobs `desktop` and `cask` are skipped and every other job is green.
5. Rewrite the generated notes for people who run a server. Name anything they have to do, and a "migration barrier" if there is one.
6. After the first release that pushes images: the packages `wrapt` and `wrapt-web` start **private**. Make both public (its page on GitHub, Package settings, Change visibility).
7. Check the images without being signed in: `docker logout ghcr.io`, then `docker buildx imagetools inspect ghcr.io/wrapt-sh/wrapt:0.2.0`, and the same for `wrapt-web`. Each names `linux/amd64` and `linux/arm64`.
8. Publish: `gh release edit v0.2.0 --draft=false`. From this moment the installers' "latest" address leads to it (not for a test version).
9. On a clean machine, follow "Install and start" of `docs/self-hosting.md` word for word, and upgrade a server of the version before.

### The first test release: `v0.1.0-rc.1`

The same steps, with these differences. Nobody gets it by accident: it is marked as a test version, and "latest" does not lead to it.

1. Do everything under "One time" first, in that order: the thread image is published and public, and its line is in `config/default.toml` of the commit you tag.
2. Leave "Unreleased" in `CHANGELOG.md` as it is. It becomes `0.1.0` with the real release.
3. `git tag -a v0.1.0-rc.1 -m "Wrapt 0.1.0-rc.1" <commit> && git push origin v0.1.0-rc.1`.
4. Wait for the run and count the 55 files. The draft has the label "Pre-release".
5. Make the packages `wrapt` and `wrapt-web` public, and check both images signed out (steps 6 and 7 above, with `0.1.0-rc.1`).
6. `gh release edit v0.1.0-rc.1 --draft=false`.
7. On a clean Linux machine (Ubuntu 24.04 with Docker), and on a Mac, install it by its own address, because "latest" finds nothing yet:

   ```sh
   export WRAPT_INSTALL_BASE_URL=https://github.com/wrapt-sh/wrapt/releases/download/v0.1.0-rc.1
   curl -fsSL "$WRAPT_INSTALL_BASE_URL/install.sh" | sh -s -- --cli
   export PATH="$HOME/.local/bin:$PATH"
   wrapt --version      # wrapt 0.1.0-rc.1
   wrapt server up
   ```

8. Create the first administrator, connect an AI account and a runner, run a thread and a loop, and look at Admin, Plugins: no plugin is installed.
9. When something is wrong, fix it on `main` and make `v0.1.0-rc.2`. Upgrade the same machine to it, which is the first real upgrade. A server is upgraded to the version of the `wrapt` that runs the command, so the command line comes first, from the address of the new version:

   ```sh
   export WRAPT_INSTALL_BASE_URL=https://github.com/wrapt-sh/wrapt/releases/download/v0.1.0-rc.2
   curl -fsSL "$WRAPT_INSTALL_BASE_URL/install.sh" | sh -s -- --cli
   wrapt --version      # wrapt 0.1.0-rc.2
   wrapt server upgrade
   ```

10. When it is right, make `v0.1.0` from the same commit, or from one after it.

**Taking a bad release back.** What people already installed stays, and a database never goes back to an older version, so the usual way is forward: fix it and release the next patch version. Until that is out:

- `gh release edit v0.2.0 --prerelease` takes "latest" back to the release before, so nobody new gets the bad one. If it was the first release, the install command then finds nothing and says "download failed". (`--draft` hides a release completely, also from people who follow a link to it.)
- Say in its notes what is wrong and what somebody who has it should do. The steps back to the version before are those that `wrapt server upgrade` prints, with the dump it made.
- Leave the images on GHCR: a server that runs them needs them for its next restart. Delete a version there only when it must not run at all, for example because it contains a secret.
- Never move the tag to another commit and never fill the same version again. Computers that have an image with that tag keep the old one.

## What a release contains

For each of Linux x86_64 and aarch64 (gnu) and macOS arm64 and x86_64, an archive `<binary>-<version>-<target>.tar.gz` with one top directory of the same name, and a `<archive>.sha256` file (`sha256sum` format). The release adds one `SHA256SUMS` for all of them. They are not signed with a project release key yet.

| Binary | Targets | Extra contents |
|---|---|---|
| `wrapt-server` | all four | `wrapt-gateway` with its notices (the server starts it for the terminal of threads), `config/`, `dist/` (the web app; `[web] dir = "dist"` is stamped into `config/default.toml`), `compose.selfhost.yaml` (OS3d; `docs/self-hosting.md`) |
| `wrapt-worker` | all four | `config/`, `dist/` |
| `wrapt` | all four | none |
| `wrapt-sandbox`, `wrapt-threadd` | all four | none |
| `wrapt-gateway` | all four (the desktop's local Wrapt runs it beside the managed local runner, LC1) | none |
| `toolchain` | all four, **only with the desktop switch** | no binary of ours: Node, the agent driver and the other tools the local runner starts, in `toolchain/`. It contains Anthropic's Agent SDK, whose terms do not let us pass it on |

**No plugin is inside.** The programs are built without the Cargo feature `bundled-plugins` (`--no-default-features`), and the web app is `pnpm --filter web build:core`. `cargo xtask dist-check` (archives) and `cargo xtask image-check` (images) list what the finished files contain and fail when something of a plugin is there: its code in a program, its screens in the web app, or a file that does not belong. Both read the plugins from their manifests (`"core": false` in `wrapt-plugin.json`), so a new plugin is covered without a change here. The collector for visits (`wrapt-collect`), its browser scripts, the country table and the image `wrapt-dbt` belong to the analytics and revenue plugins and will be released with them.

Every archive carries `LICENSE`, `NOTICE` and the binary's own `THIRD_PARTY_NOTICES.md`. The version is stamped into `config/default.toml` (`[release] version`), so the running server reports it, and into the `wrapt` program (`WRAPT_RELEASE` when it is built), because `wrapt server up` starts the images of its own version. The `wrapt-egress` archive, a second installer of `wrapt` alone (cargo-dist's `dist-workspace.toml` has no CI wiring and stays as it is) and Windows binaries are not built (see ADR-0116 "OS3a as built").

**Who builds them.** Each target has its own computer at GitHub, except the Mac's two: the Arm Mac builds for Intel as well, because GitHub's Intel Mac takes about three times as long. With the desktop switch on, the Intel Mac builds its own, since npm installs the local runner's tools for the computer it runs on. Count on more than two hours for it then.

**Which Linux they start on.** The archives are built on Ubuntu 24.04 and need its C library (glibc 2.39) or a newer one: Ubuntu 24.04, Debian 13, Fedora 40. Checked with `wrapt`: it does not start on Debian 12 or Ubuntu 22.04, and `install.sh` then installs nothing and says so. The images bring their own system and run wherever Docker does.

**The images.** `images/harness/Dockerfile` builds two, and they are pushed only when the image switch is on. Each has the tag `<version>`, without a `v`, for `linux/amd64` and `linux/arm64`. There is no `latest` tag.

| Dockerfile target | Published as | What it is |
|---|---|---|
| `harness` | `ghcr.io/wrapt-sh/wrapt` | The server, with the worker, the sandbox program and the `wrapt` command line |
| `harness-web` | `ghcr.io/wrapt-sh/wrapt-web` | The web app, only files |

`compose.selfhost.yaml` names the same two. A fork's workflow pushes to its own owner's packages, and `WRAPT_IMAGE` and `WRAPT_WEB_IMAGE` point a server at them.

Image notices: the server image carries `LICENSE`, `NOTICE`, the root and per-binary `THIRD_PARTY_NOTICES`, `image-inventory.tsv` and `SOURCE-NOTICE.txt` in `/usr/share/doc/workplace/`; the web image carries `LICENSE` and `NOTICE` in `/licenses/`. With images on, both are pushed by digest first, without a tag. The `images-check` job looks into them for parts of plugins. The `sources` job collects the Debian source packages of the exact installed versions of `wrapt` for each platform and uploads `wrapt-server-<version>-<arch>-source.tar` to the draft release. Only then does `images-manifest` create the version tags. A pinned package that has left the Debian archive fails that job; move the pin.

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
| Thread image | none: it is not part of a release | repository variable `RELEASE_THREAD_IMAGE_ENABLED` = `true`, then start `thread-image.yml` on `main` | Publishes the thread image and its source to GHCR. Without it the run does the same work and pushes nothing |

All are unset or false by default. Publication needs a tag `v<version>`: the `release-gate` step (`cargo xtask release-gate`) refuses to publish from a branch, refuses a version that differs from the tag, and the release is created with `--verify-tag`, so assets are never attached to another commit. Archives and images are built from the same commit. Versions with build metadata (`+`) are refused, because image tags cannot carry them. A version with a suffix (`0.2.0-rc.1`) is marked as a test version (prerelease).

**Why a draft.** The archives are ready up to two hours before the images, and the first images are private. A release that is public earlier sends people to a `wrapt` whose server cannot start.

**The version in `Cargo.toml`** does not have to match. `wrapt` and the server report the version of the release, and a plugin's range is compared with it. Only a build without a version, from source, uses the one in `Cargo.toml`.

The thread image is not part of a release. It has its own workflow, see below.

## The thread image

`.github/workflows/thread-image.yml` publishes the image that threads run in, as `ghcr.io/wrapt-sh/wrapt-thread:<day>.<number of the run>`. It is started by hand, because the image changes less often than Wrapt. **Publishing is off:** without the repository variable `RELEASE_THREAD_IMAGE_ENABLED` = `true`, and on any branch but `main`, a run does the same work and pushes nothing. Coding agents never turn it on.

What is published is the plain base: nothing proprietary and no browser (`images/thread/README.md`). The download is about 1.0 GB (measured on Arm; the run shows both). The computer that runs the threads adds Claude Code, OpenCode, Bun and `cargo-binstall` itself, from their makers; they take about 0.7 GB more on its disk.

The run builds the image for both processors, each into a file. On exactly these images it runs the contract tests, with and without the added agents, checks that every licence was reviewed and that no part of a plugin is inside, lists the contents (SBOM), and stops at a critical vulnerability that has a fix, or at a high one in an Ubuntu package, Node or Go. Then it collects the source of the copyleft packages, and of such parts inside other programs. Nothing has left the runner until here, except the files that GitHub keeps for a day.

The last job, `publish`, is the only one that can write to the registry (`images/thread/publish.sh`). It refuses a file that is not the image that was tested, and a version that exists. Then it pushes the source as `<version>-source`, the two images without a tag, and last the version tag. `image-sources.mjs check-config` keeps it that way.

1. Run it once with publishing off: `gh workflow run thread-image.yml`. Every job but `publish` is green, `publish` is skipped.
2. Set `RELEASE_THREAD_IMAGE_ENABLED` = `true` (Settings, Secrets and variables, Actions, Variables), and run it on `main`.
3. After the first time: the package `wrapt-thread` starts **private**. Make it public, as in step 6 of the checklist.
4. The summary of the run has the two lines for `config/default.toml`: the section `[threads.pairing]` and its `thread_image = "…"`. They go into a pull request of their own, and the next release uses the image. The file has no such section yet; the next time, change the line in it. The command for a Linux machine, the servers at a cloud provider and Kubernetes read it there. Do not put the line under `[runners.lima]`, which has a key with the same name: the VM that Wrapt sets up on a Mac takes that image as it is and does not add Claude Code, OpenCode, Bun and `cargo-binstall`, so those agents would not start there.

**When to publish it again:** before a release that changes `images/thread` or one of the two programs of this repository that the image contains, `wrapt-threadd` and `wrapt`. Without a new image, threads miss that change.

When it stops at a vulnerability, move the pin in `images/thread/versions.toml` and run it again. When a source package cannot be found, run it again; Ubuntu's snapshot server is slow at times. When only `publish` fails, start that job again on the same day.

## Checking the pipeline without publishing

- `release-dry-run.yml` runs on pull requests that touch the release files. It builds `wrapt` for the runner, runs `cargo xtask dist` and `cargo xtask dist-check`, and lints the workflows. It uploads nothing.
- It also runs the installers' offline tests, renders the cask from fixture checksums and bundles the shell as a `.deb` and an NSIS installer.
- `dev/release-rehearsal.sh` installs and upgrades a server the way a stranger does, on a machine that knows only a local copy of the release (see its header).
- `dev/threads-rehearsal.sh` does the same for the agents: Wrapt, then a runner with the command that Wrapt shows, then a thread and a loop with Claude Code and with Codex. It runs in virtual machines, on one computer or on two, with a stand-in for the AI vendors (see its header). So far it has run on Arm only. Run it before a release that changes the runner, its installer or the thread image.
- `dev/image-check.sh wrapt <image>` looks for parts of plugins in an image (also `wrapt-web` and `wrapt-thread`); `PULL=0` takes one you built.
- Locally: `cargo xtask dist wrapt --bin-path target/release/wrapt --target <triple> --version 0.0.0-test --out /tmp/release-out`, then `cargo xtask dist-check /tmp/release-out/wrapt-0.0.0-test-<triple>.tar.gz --kind wrapt`.

The `selfhost-boot` workflow (OS3d-2) builds the server image and the web image (targets `harness` and `harness-web`) from the pull request without publishing them and boots `compose.selfhost.yaml` from them; it logs in to ghcr.io with the workflow's `GITHUB_TOKEN` only to read the Docker layer cache (and, on `main`, to write it); it publishes no image and uses no other secret. Its job `upgrade` installs the newest published release and upgrades it to the pull request's build (`dev/upgrade-check.sh`). It runs for a change of a migration, of the server or of packaging. The image `wrapt-dbt` of the Revenue plugin is built and tested by `revenue-dbt.yml`.
