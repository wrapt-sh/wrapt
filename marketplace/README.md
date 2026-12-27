# Wrapt official marketplace

`wrapt-marketplace.json` is the index of the first-party plugins (id `wrapt-official`, ADR-0115). It lists one entry per plugin in `plugins.lock`, with `subdir` set to the plugin's manifest directory in this repository and each version pinned to a commit and the SHA-256 of `git archive` of that directory.

- **Not installed from here.** The first-party plugins are linked into the build; the server refuses to install or upgrade them from this marketplace (`first_party_managed`). The index exists so the catalog, the pins and the compatibility ranges are published in the same format as any other marketplace.
- **Tagless entries.** The plugins share one repository, so the entries have no `tag`; they are pinned by commit and fetched by commit.
- **No keys yet.** `marketplace.keys` is empty until the official signing keys exist; until then the index is unsigned and is added as `unverified`.

## Checking and re-pinning

```sh
cargo xtask marketplace-check marketplace marketplace/template          # schema, rules, local manifests
cargo xtask marketplace-check marketplace --verify --repo .             # recompute every pin (needs history)
cargo xtask marketplace-pin --repo . --commit <sha> --subdir crates/modules/notes
```

`marketplace-pin` prints the full commit and the `sha256` to copy into the version entry. When a plugin's directory changes, or a release is cut, add a new version entry (never edit a published one: a recorded version is bound to its hash, `version_republished`).

`template/` is a starting point for a marketplace of your own; its README walks through publishing.
