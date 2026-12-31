# Layers

A layer is a directory with a manifest `harness.json` (the shape of a plugin manifest: `harness.tools[]` with
`id`, `url`, `sha256`, `version`, `arch`, `command`, `member`) and optionally an executable `post-install.sh`
(the layer hook), `versions.toml` and `components.json`. `provision.d/50-harness-tools.sh` installs the tools of
the manifests named by the Docker build argument `WRAPT_HARNESS_MANIFESTS` (for example
`anthropic/harness.json browsers/harness.json upstream/harness.json`, the default of `build.sh`); the base image is
built with none.

The image we publish is the base. The computer that runs the threads adds `anthropic/` and `upstream/` to it with
`add-layers.sh`, which is in the image (`../README.md`).

A deployment adds its own tools with a layer of its own, for example `acme/harness.json`. The entries of a layer's
`components.json` join `COMPONENTS.md` only when the layer is installed (`96-notices.sh`).

`anthropic/` is the layer for Claude Code and the Claude Agent SDK (OS7d-3b). `browsers/` (OS1c-4) is the layer for browser testing: its `harness.json` lists no tool, and its `post-install.sh` runs `playwright install --with-deps chromium`, so Playwright's Chromium, headless shell and ffmpeg come from Playwright's own servers and are not part of the base image. Its components join `COMPONENTS.md` when its `50-browsers` image fragment exists (`installedFragment`, `versionFrom: base` in `components.json`).

`upstream/` has the open-source programs that the image we publish leaves out, because passing them on would mean passing on the source of the copyleft code inside them: OpenCode, `cargo-binstall` and, through its `post-install.sh`, Bun.
