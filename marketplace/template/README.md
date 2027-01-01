# Marketplace template

A Wrapt marketplace is a git repository with a `wrapt-marketplace.json` at its root. This directory is a complete, valid example: copy it, change the names, and publish it. Everything here uses fictional data and `.example` domains.

```
wrapt-marketplace.json   the index (schema: sdks/plugin-sdk/schema/wrapt-marketplace.schema.json)
plugins/sample-pack/         a sample content plugin (wrapt-plugin.json, skills/)
scripts/sign.sh              signs the index (ssh-keygen -Y sign)
scripts/pin.sh               prints the commit and sha256 for a version entry
```

The files are Apache-2.0 (see `LICENSE`).

## Publish walkthrough

1. **Make a signing key** (once). Keep the private key offline or in your CI secret store.

   ```sh
   ssh-keygen -t ed25519 -N '' -C 'my marketplace' -f marketplace-key
   ```

   Put the public key line (`marketplace-key.pub`, without the comment if you like) into `marketplace.keys` of the index. The key list is only a proposal: an admin approves each key by its `SHA256:` fingerprint when adding the marketplace, and Wrapt verifies with the keys the admin approved, never with keys read from the index it is verifying. When an admin later approves new keys without one of the old ones, Wrapt forgets the number of the index it had. An index without keys is added as unsigned.

2. **Write the plugin** in its own repository (or a directory of a monorepo): a `wrapt-plugin.json` valid for the SDK schema (see `plugins/sample-pack/`). Check it with `cargo xtask marketplace-check <marketplace-dir>`; entries whose `subdir` exists next to the index have their manifest checked too.

3. **Tag a release.** Tags are annotated and, for a signed marketplace, SSH-signed; the tag is `v<version>`.

   ```sh
   git config gpg.format ssh
   git config user.signingkey marketplace-key.pub
   git tag -s v0.1.0 -m 'v0.1.0'
   git push origin v0.1.0
   ```

   A monorepo entry may omit `tag` and pin by `commit` only; such an entry is installable from an unsigned marketplace only.

4. **Pin the version.** From a Wrapt checkout:

   ```sh
   scripts/pin.sh /path/to/plugin-repo --tag v0.1.0 --subdir plugins/sample-pack
   ```

   (`WRAPT_DIR` points at the checkout; the script runs `cargo xtask marketplace-pin`.) Copy the printed `commit` and `sha256` into a new entry of `versions`. Add `compat` (`wrapt` range and `plugin_api`, which is `1`). Never change a published version's pin; yank it with `"yanked": true` and publish a new one. A version with a suffix, such as `1.1.0-rc.1`, is a test version: Wrapt installs it only for somebody who names it.

5. **Raise the number.** `serial` at the top of the index goes up with every change, by one or more. Wrapt refuses an index with a lower number than the one it has, and another index with the same number: so nobody can show your users an old list again, for example one with a version that you withdrew. A signed index must have a number. In an unsigned one it means nothing.

6. **Sign the index** after every change, and commit the signature next to it:

   ```sh
   scripts/sign.sh marketplace-key
   git add wrapt-marketplace.json wrapt-marketplace.json.sig
   ```

   The signature is detached, in the namespace `wrapt-marketplace`.

7. **Add it to Wrapt.** As an admin:

   ```sh
   wrapt marketplace add https://git.example/wrapt-plugins/marketplace.git
   ```

   The command first shows the proposed keys with their fingerprints and refuses until you repeat each reviewed fingerprint (`--approve-key SHA256:...`; `--accept-unsigned` for an index without keys). Then `wrapt plugin plan <id> --marketplace <marketplace-id>` shows the permission review and its digest, and `wrapt plugin install <id> --marketplace <marketplace-id> --approve <digest>` installs exactly what was reviewed. Local paths and `file://` URLs are refused unless the instance setting `plugins.allow_local_sources` is on (for trying a template on your own machine).
